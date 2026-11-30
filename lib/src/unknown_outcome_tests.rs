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
async fn a_query_whose_answer_is_lost_is_not_sent_again() {
    let (listener, port) = listen().await;
    let (runs, discards) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (seen, discarded) = (runs.clone(), discards.clone());
    let peer = tokio::spawn(async move {
        loop {
            let mut socket = accept(&listener).await;
            while let Some(message) = next_message(&mut socket).await {
                if message == DISCARD {
                    // RUN was answered; the answer to the pipelined DISCARD is lost.
                    discarded.fetch_add(1, Ordering::SeqCst);
                    break;
                }
                if message == RUN {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
                socket.write_all(SUCCESS).await.unwrap();
            }
        }
    });
    let graph = graph(port, Duration::from_secs(5));
    let ran = timeout(Duration::from_secs(5), graph.run("CREATE (:Once)")).await;
    assert!(matches!(ran, Ok(Err(Error::IOError { .. }))));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(discards.load(Ordering::SeqCst), 1);
    peer.abort();
}
