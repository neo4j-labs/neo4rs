//! Against a scripted Bolt peer.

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
    time::{sleep, timeout},
};

use crate::{ConfigBuilder, Graph, errors::Error, query};

const HELLO: u8 = 0x01;
const ROLLBACK: u8 = 0x13;
const RUN: u8 = 0x10;
const BEGIN: u8 = 0x11;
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
async fn a_server_that_stops_reading_times_out() {
    let (listener, port) = listen().await;
    let peer = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        assert_eq!(next_message(&mut socket).await, Some(HELLO));
        socket.write_all(SUCCESS).await.unwrap();
        assert_eq!(next_message(&mut socket).await, Some(BEGIN));
        socket.write_all(SUCCESS).await.unwrap();
        sleep(Duration::from_secs(60)).await;
    });
    let graph = graph(port, Duration::from_millis(500));
    let mut transaction = graph.start_txn().await.unwrap();
    let statement = query("RETURN $text").param("text", "x".repeat(64 << 20));
    let ran = timeout(Duration::from_secs(20), transaction.run(statement)).await;
    assert!(matches!(
        ran.expect("the send has no timeout"),
        Err(Error::ConnectionTimedOut)
    ));
    peer.abort();
}

#[tokio::test]
async fn a_reply_may_take_longer_than_connecting() {
    let (listener, port) = listen().await;
    let peer = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        while let Some(message) = next_message(&mut socket).await {
            if message == RUN {
                sleep(Duration::from_millis(700)).await;
            }
            socket.write_all(SUCCESS).await.unwrap();
        }
    });
    let config = ConfigBuilder::default()
        .uri(format!("127.0.0.1:{port}"))
        .user("")
        .password("")
        .connection_timeout(Duration::from_millis(200))
        .response_timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let ran = Graph::connect(config).unwrap().run("RETURN 1").await;
    assert!(ran.is_ok());
    peer.abort();
}

#[tokio::test]
async fn a_server_that_never_answers_the_login_times_out() {
    let (listener, port) = listen().await;
    let peer = tokio::spawn(async move {
        let _socket = accept(&listener).await;
        sleep(Duration::from_secs(60)).await;
    });
    let config = config(port, Duration::from_millis(200)).response_timeout(Duration::from_secs(60));
    let graph = Graph::connect(config.build().unwrap()).unwrap();
    let started = timeout(Duration::from_secs(5), graph.start_txn()).await;
    assert!(matches!(started, Ok(Err(Error::ConnectionTimedOut))));
    peer.abort();
}

#[tokio::test]
async fn a_login_may_take_longer_than_a_reply() {
    let (listener, port) = listen().await;
    let peer = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        while let Some(message) = next_message(&mut socket).await {
            if message == HELLO {
                sleep(Duration::from_millis(700)).await;
            }
            socket.write_all(SUCCESS).await.unwrap();
        }
    });
    let config = config(port, Duration::from_secs(5)).response_timeout(Duration::from_millis(200));
    let graph = Graph::connect(config.build().unwrap()).unwrap();
    // A failure to connect is retried, so an outer limit keeps a failure short.
    let ran = timeout(Duration::from_secs(5), graph.run("RETURN 1")).await;
    assert!(matches!(ran, Ok(Ok(()))));
    peer.abort();
}

#[tokio::test]
async fn a_server_that_never_answers_begin_or_rollback_times_out() {
    for silent in [BEGIN, ROLLBACK] {
        let (listener, port) = listen().await;
        let peer = tokio::spawn(serve(listener, SUCCESS, move |message| {
            (message != silent).then_some(SUCCESS)
        }));
        let config = config(port, Duration::from_secs(60))
            .response_timeout(Duration::from_secs(60))
            .acquire_timeout(Duration::from_millis(300));
        let graph = Graph::connect(config.build().unwrap()).unwrap();
        let ended = timeout(Duration::from_secs(5), async {
            let mut transaction = graph.start_txn().await?;
            transaction.run(query("CREATE (:Once)")).await?;
            transaction.rollback().await
        })
        .await;
        assert!(matches!(ended, Ok(Err(Error::ConnectionTimedOut))));
        peer.abort();
    }
}

#[tokio::test]
async fn a_connection_past_its_lifetime_is_replaced() {
    let (listener, port) = listen().await;
    let accepted = Arc::new(AtomicUsize::new(0));
    let seen = accepted.clone();
    let peer = tokio::spawn(async move {
        loop {
            let mut socket = accept(&listener).await;
            seen.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                while next_message(&mut socket).await.is_some() {
                    socket.write_all(SUCCESS).await.unwrap();
                }
            });
        }
    });
    let config = config(port, Duration::from_secs(5)).max_lifetime(Duration::from_millis(400));
    let graph = Graph::connect(config.build().unwrap()).unwrap();
    for (pause, connections) in [(0, 1), (0, 1), (600, 2), (0, 2)] {
        sleep(Duration::from_millis(pause)).await;
        let transaction = graph.start_txn().await.unwrap();
        transaction.rollback().await.unwrap();
        assert_eq!(accepted.load(Ordering::SeqCst), connections);
    }
    peer.abort();
}

#[tokio::test]
async fn a_caller_waits_for_the_pool_for_no_longer_than_the_acquire_timeout() {
    let (listener, port) = listen().await;
    let peer = tokio::spawn(serve(listener, SUCCESS, |_| Some(SUCCESS)));
    let config = config(port, Duration::from_secs(5))
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(300));
    let graph = Graph::connect(config.build().unwrap()).unwrap();
    let mut held = graph.start_txn().await.unwrap();
    let waited = timeout(Duration::from_secs(5), graph.start_txn()).await;
    assert!(matches!(waited, Ok(Err(Error::ConnectionError))));
    // The connection that is in use is not touched.
    held.run(query("RETURN 1")).await.unwrap();
    held.rollback().await.unwrap();
    assert!(graph.start_txn().await.is_ok());
    peer.abort();
}
