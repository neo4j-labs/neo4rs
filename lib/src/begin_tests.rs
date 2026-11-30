//! Against a scripted Bolt peer.

#![allow(dead_code)]

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::{sleep, timeout},
};

use crate::{ConfigBuilder, Graph, errors::Error, query};

const HELLO: u8 = 0x01;
const RESET: u8 = 0x0f;
const ROLLBACK: u8 = 0x13;
const RUN: u8 = 0x10;
const BEGIN: u8 = 0x11;
const DISCARD: u8 = 0x2f;
const SUCCESS: &[u8] = &[0x00, 0x03, 0xb1, 0x70, 0xa0, 0x00, 0x00];

fn config(port: u16, connection_timeout: Duration) -> ConfigBuilder {
    ConfigBuilder::default()
        .uri(format!("127.0.0.1:{port}"))
        .user("")
        .password("")
        .connection_timeout(connection_timeout)
}

fn graph(port: u16, connection_timeout: Duration) -> Graph {
    Graph::connect(config(port, connection_timeout).build().unwrap()).unwrap()
}

/// Serves one connection: HELLO is answered by `hello`, every other message by `answer`, or not if it is `None`.
async fn serve(
    listener: TcpListener,
    hello: &'static [u8],
    answer: impl Fn(u8) -> Option<&'static [u8]>,
) {
    let mut socket = accept(&listener).await;
    while let Some(message) = next_message(&mut socket).await {
        let reply = if message == HELLO {
            Some(hello)
        } else {
            answer(message)
        };
        if let Some(reply) = reply {
            socket.write_all(reply).await.unwrap();
        }
    }
}

async fn listen() -> (TcpListener, u16) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// Accepts one connection and negotiates Bolt 4.4.
async fn accept(listener: &TcpListener) -> TcpStream {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut offer = [0; 20];
    socket.read_exact(&mut offer).await.unwrap();
    socket.write_all(&[0, 0, 4, 4]).await.unwrap();
    socket
}

/// The signature of the next message, `None` once the client closed.
async fn next_message(socket: &mut TcpStream) -> Option<u8> {
    let mut message = Vec::new();
    loop {
        let size = usize::from(socket.read_u16().await.ok()?);
        if size == 0 {
            return Some(message[1]);
        }
        let start = message.len();
        message.resize(start + size, 0);
        socket.read_exact(&mut message[start..]).await.ok()?;
    }
}

#[tokio::test]
async fn a_begin_that_is_given_up_closes_its_connection() {
    let (listener, port) = listen().await;
    let (begun, has_begun) = oneshot::channel();
    let peer = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        assert_eq!(next_message(&mut socket).await, Some(HELLO));
        socket.write_all(SUCCESS).await.unwrap();
        while next_message(&mut socket).await != Some(BEGIN) {
            socket.write_all(SUCCESS).await.unwrap();
        }
        begun.send(()).unwrap();
        next_message(&mut socket).await
    });
    let graph = graph(port, Duration::from_secs(30));
    tokio::select! {
        _ = graph.start_txn() => panic!("BEGIN was never answered"),
        started = has_begun => started.unwrap(),
    }
    let after = timeout(Duration::from_secs(5), peer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after, None, "the connection stayed open");
}

#[tokio::test]
async fn a_refused_begin_keeps_its_connection() {
    const FAILURE: &[u8] = &[
        0x00, 0x14, 0xb1, 0x7f, 0xa2, 0x84, b'c', b'o', b'd', b'e', 0x81, b'A', 0x87, b'm', b'e',
        b's', b's', b'a', b'g', b'e', 0x81, b'B', 0x00, 0x00,
    ];
    let (listener, port) = listen().await;
    let peer = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        assert_eq!(next_message(&mut socket).await, Some(HELLO));
        socket.write_all(SUCCESS).await.unwrap();
        assert_eq!(next_message(&mut socket).await, Some(BEGIN));
        socket.write_all(FAILURE).await.unwrap();
        // The next transaction comes on the same connection, after a RESET.
        assert_eq!(next_message(&mut socket).await, Some(RESET));
        socket.write_all(SUCCESS).await.unwrap();
        assert_eq!(next_message(&mut socket).await, Some(BEGIN));
        socket.write_all(SUCCESS).await.unwrap();
    });
    let graph = graph(port, Duration::from_secs(5));
    assert!(matches!(graph.start_txn().await, Err(Error::Neo4j(_))));
    let next = timeout(Duration::from_secs(5), graph.start_txn()).await;
    assert!(matches!(next, Ok(Ok(_))));
    timeout(Duration::from_secs(5), peer)
        .await
        .unwrap()
        .unwrap();
}
