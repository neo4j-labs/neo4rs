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
async fn a_query_waits_for_a_server_that_refuses_connections_for_a_moment() {
    let (listener, port) = listen().await;
    drop(listener);
    let peer = tokio::spawn(async move {
        sleep(Duration::from_millis(300)).await;
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let mut socket = accept(&listener).await;
        while next_message(&mut socket).await.is_some() {
            socket.write_all(SUCCESS).await.unwrap();
        }
    });
    let graph = graph(port, Duration::from_secs(5));
    let ran = timeout(Duration::from_secs(10), graph.run("RETURN 1")).await;
    assert!(matches!(ran, Ok(Ok(_))));
    drop(graph);
    peer.abort();
}

#[tokio::test]
async fn a_query_is_retried_while_the_login_is_refused() {
    const REFUSED: &[u8] = &[
        0x00, 0x14, 0xb1, 0x7f, 0xa2, 0x84, b'c', b'o', b'd', b'e', 0x81, b'A', 0x87, b'm', b'e',
        b's', b's', b'a', b'g', b'e', 0x81, b'B', 0x00, 0x00,
    ];
    let (listener, port) = listen().await;
    let peer = tokio::spawn(async move {
        // The first connection's login is refused.
        let mut refused = accept(&listener).await;
        assert_eq!(next_message(&mut refused).await, Some(HELLO));
        refused.write_all(REFUSED).await.unwrap();
        let mut socket = accept(&listener).await;
        while next_message(&mut socket).await.is_some() {
            socket.write_all(SUCCESS).await.unwrap();
        }
    });
    let graph = graph(port, Duration::from_millis(300));
    let ran = timeout(Duration::from_secs(10), graph.run("RETURN 1")).await;
    assert!(matches!(ran, Ok(Ok(_))));
    drop(graph);
    peer.abort();
}

#[test]
fn only_a_failure_to_connect_stops_being_retried_after_a_while() {
    use crate::retry::Retry;

    for (retry, early, late) in [
        (Retry::Yes(()), true, true),
        (Retry::Connect(()), true, false),
        (Retry::No(()), false, false),
    ] {
        assert_eq!(retry.is_retried(false), early);
        assert_eq!(retry.is_retried(true), late);
    }
}

#[tokio::test]
async fn execute_waits_for_a_server_that_refuses_connections_for_a_moment() {
    let (listener, port) = listen().await;
    drop(listener);
    let peer = tokio::spawn(async move {
        sleep(Duration::from_millis(300)).await;
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let mut socket = accept(&listener).await;
        while next_message(&mut socket).await.is_some() {
            socket.write_all(SUCCESS).await.unwrap();
        }
    });
    let graph = graph(port, Duration::from_secs(5));
    let read = timeout(Duration::from_secs(10), async {
        let mut rows = graph.execute("RETURN 1").await?;
        while rows.next().await?.is_some() {}
        Ok::<_, Error>(())
    })
    .await;
    assert!(matches!(read, Ok(Ok(()))));
    peer.abort();
}
