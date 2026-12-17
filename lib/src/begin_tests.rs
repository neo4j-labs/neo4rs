//! Against a scripted Bolt peer.

use bytes::{Buf, Bytes};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::timeout,
};

use crate::{
    ConfigBuilder, Graph, Neo4jErrorKind, Version,
    errors::Error,
    types::{BoltMap, BoltString, BoltWireFormat},
};

const HELLO: u8 = 0x01;
const RESET: u8 = 0x0f;
const ROLLBACK: u8 = 0x13;
const RUN: u8 = 0x10;
const BEGIN: u8 = 0x11;
const DISCARD: u8 = 0x2f;
const PULL: u8 = 0x3f;
const FAILURE: &[u8] = b"\x00\x14\xb1\x7f\xa2\x84code\x81A\x87message\x81B\x00\x00";
const IGNORED: &[u8] = b"\x00\x02\xb0\x7e\x00\x00";
const TRANSIENT_FAILURE: &[u8] = b"\x00\x43\xb1\x7f\xa2\x84code\xd0\x2fNeo.TransientError.Transaction.DeadlockDetected\x87message\x81B\x00\x00";
const SUCCESS: &[u8] = &[0x00, 0x03, 0xb1, 0x70, 0xa0, 0x00, 0x00];

fn config(port: u16, connection_timeout: Duration) -> ConfigBuilder {
    ConfigBuilder::default()
        .uri(format!("127.0.0.1:{port}"))
        .user("")
        .password("")
        .max_connections(1)
        .liveness_check_timeout(None)
        .connection_timeout(connection_timeout)
}

fn graph(port: u16, connection_timeout: Duration) -> Graph {
    Graph::connect(config(port, connection_timeout).build().unwrap()).unwrap()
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
    assert_eq!(next_message(&mut socket).await, Some(HELLO));
    socket
        .write_all(b"\x00$\xb1p\xa2\x86server\x89Neo4j/4.4\x8dconnection_id\x81t\x00\x00")
        .await
        .unwrap();
    socket
}

/// The next message, `None` once the client closed.
async fn read_message(socket: &mut TcpStream) -> Option<Vec<u8>> {
    let mut message = Vec::new();
    loop {
        let size = usize::from(socket.read_u16().await.ok()?);
        if size == 0 {
            return Some(message);
        }
        let start = message.len();
        message.resize(start + size, 0);
        socket.read_exact(&mut message[start..]).await.ok()?;
    }
}

/// The signature of the next message, `None` once the client closed.
async fn next_message(socket: &mut TcpStream) -> Option<u8> {
    read_message(socket).await.map(|message| message[1])
}

/// The query and parameters of the next message, which must be a RUN.
async fn next_run(socket: &mut TcpStream) -> (BoltString, BoltMap) {
    let mut run = Bytes::from(read_message(socket).await.unwrap());
    assert_eq!(run.get_u16(), 0xb310, "not a RUN");
    let query = BoltString::parse(Version::V4_4, &mut run).unwrap();
    (query, BoltMap::parse(Version::V4_4, &mut run).unwrap())
}

#[tokio::test]
async fn a_begin_that_is_given_up_closes_its_connection() {
    let (listener, port) = listen().await;
    let (begun, has_begun) = oneshot::channel();
    let peer = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        expect(&mut socket, &[BEGIN]).await;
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
    let (listener, port) = listen().await;
    let peer = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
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

async fn expect(socket: &mut TcpStream, messages: &[u8]) {
    for &tag in messages {
        assert_eq!(next_message(socket).await, Some(tag));
    }
}

#[tokio::test]
async fn begin_and_the_first_query_arrive_before_any_reply() {
    let (listener, port) = listen().await;
    let peer = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        for follow_up in [PULL, DISCARD] {
            expect(&mut socket, &[BEGIN, RUN, follow_up]).await;
            socket.write_all(&SUCCESS.repeat(3)).await.unwrap();
            expect(&mut socket, &[RUN, DISCARD]).await;
            socket.write_all(&SUCCESS.repeat(2)).await.unwrap();
            expect(&mut socket, &[ROLLBACK]).await;
            socket.write_all(SUCCESS).await.unwrap();
        }
    });
    let graph = graph(port, Duration::from_secs(5));
    let start = || graph.start_txn_pipelined(|_, _, _| None);
    // Reuse the same socket without even a RESET for unused transactions.
    start().await.unwrap().commit().await.unwrap();
    start().await.unwrap().rollback().await.unwrap();
    drop(start().await.unwrap());
    for follow_up in [PULL, DISCARD] {
        let mut tx = start().await.unwrap();
        assert!(tx.started_at().is_none());
        if follow_up == PULL {
            let mut rows = tx.execute("RETURN 1").await.unwrap();
            assert!(rows.next(tx.handle()).await.unwrap().is_none());
        } else {
            tx.run("RETURN 1").await.unwrap();
        }
        assert!(tx.started_at().is_some());
        tx.run("RETURN 2").await.unwrap();
        tx.rollback().await.unwrap();
    }
    peer.await.unwrap();
}

#[tokio::test]
async fn acquisition_and_begin_share_retries_but_run_is_never_retried() {
    use std::{sync::OnceLock, time::Instant};
    static FIRST_QUERY: OnceLock<Instant> = OnceLock::new();

    let (listener, port) = listen().await;
    let peer = tokio::spawn(async move {
        // Lose the first connection during negotiation.
        let (mut first, _) = listener.accept().await.unwrap();
        first.read_exact(&mut [0; 20]).await.unwrap();
        drop(first);
        let mut socket = accept(&listener).await;
        expect(&mut socket, &[BEGIN]).await;
        let first = next_run(&mut socket).await;
        expect(&mut socket, &[PULL]).await;
        socket
            .write_all(&[FAILURE, IGNORED, IGNORED].concat())
            .await
            .unwrap();
        expect(&mut socket, &[RESET]).await;
        socket.write_all(SUCCESS).await.unwrap();
        expect(&mut socket, &[BEGIN]).await;
        let second = next_run(&mut socket).await;
        expect(&mut socket, &[PULL]).await;
        // A transient failure would be retried by `Graph::run`, but BEGIN has succeeded.
        socket
            .write_all(&[SUCCESS, TRANSIENT_FAILURE, IGNORED].concat())
            .await
            .unwrap();
        expect(&mut socket, &[ROLLBACK]).await;
        socket.write_all(SUCCESS).await.unwrap();
        (first, second)
    });
    let graph = graph(port, Duration::from_secs(5));
    let mut tx = graph
        .start_txn_pipelined(|err, attempt, elapsed| {
            match attempt {
                1 => assert!(matches!(err, Error::IOError { .. })),
                2 => {
                    assert!(matches!(err, Error::Neo4j(_)));
                    assert!(elapsed <= FIRST_QUERY.get().unwrap().elapsed());
                }
                _ => panic!("unexpected retry for {err}"),
            }
            Some(Duration::ZERO)
        })
        .await
        .unwrap();
    // Time holding a reserved connection does not consume the BEGIN retry window.
    FIRST_QUERY.set(Instant::now()).unwrap();
    let query = crate::query("RETURN $value").param("value", 42);
    assert!(matches!(
        tx.execute(query).await,
        Err(Error::Neo4j(e)) if e.kind() == Neo4jErrorKind::Transient
    ));
    assert!(tx.started_at().is_some());
    tx.rollback().await.unwrap();
    let (first, second) = peer.await.unwrap();
    assert_eq!(first.0.value, "RETURN $value");
    assert_eq!(first.1.get::<i64>("value").unwrap(), 42);
    assert_eq!(second, first, "the retry sent a different RUN");
}

#[tokio::test]
async fn a_connection_lost_after_begin_succeeds_is_not_retried() {
    use std::sync::atomic::{AtomicU32, Ordering};
    static RETRIES: AtomicU32 = AtomicU32::new(0);

    let (listener, port) = listen().await;
    let peer = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        expect(&mut socket, &[BEGIN, RUN, DISCARD]).await;
        // BEGIN succeeds, then the connection is lost before RUN's reply.
        socket.write_all(SUCCESS).await.unwrap();
        drop(socket);
        listener
    });
    let graph = graph(port, Duration::from_secs(1));
    let mut tx = graph
        .start_txn_pipelined(|_, _, _| {
            RETRIES.fetch_add(1, Ordering::Relaxed);
            Some(Duration::ZERO)
        })
        .await
        .unwrap();
    let first = timeout(Duration::from_secs(5), tx.run("RETURN 1")).await;
    assert!(matches!(first, Ok(Err(Error::IOError { .. }))), "{first:?}");
    assert_eq!(
        RETRIES.load(Ordering::Relaxed),
        0,
        "the lost RUN was retried"
    );
    assert!(tx.started_at().is_some());
    drop(tx);
    // RUN arrived once: no other connection came to send it again.
    let listener = timeout(Duration::from_secs(5), peer)
        .await
        .unwrap()
        .unwrap();
    let again = timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(again.is_err(), "the statement was sent again");
}

#[tokio::test]
async fn a_first_query_given_up_before_begin_is_answered_closes_its_connection() {
    let (listener, port) = listen().await;
    let (sent, has_sent) = oneshot::channel();
    let peer = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        expect(&mut socket, &[BEGIN, RUN, DISCARD]).await;
        sent.send(()).unwrap();
        next_message(&mut socket).await
    });
    let graph = graph(port, Duration::from_secs(30));
    let mut tx = graph.start_txn_pipelined(|_, _, _| None).await.unwrap();
    tokio::select! {
        _ = tx.run("RETURN 1") => panic!("BEGIN was never answered"),
        sent = has_sent => sent.unwrap(),
    }
    let after = timeout(Duration::from_secs(5), peer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after, None, "the connection stayed open");
    assert!(matches!(
        tx.run("RETURN 2").await,
        Err(Error::IncompleteBoltExchange)
    ));
}

#[tokio::test]
async fn a_pipelined_begin_can_wait_for_run_past_the_control_timeout() {
    let (listener, port) = listen().await;
    let peer = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        expect(&mut socket, &[BEGIN, RUN, DISCARD]).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        socket.write_all(&SUCCESS.repeat(3)).await.unwrap();
        expect(&mut socket, &[ROLLBACK]).await;
        socket.write_all(SUCCESS).await.unwrap();
    });
    let config = config(port, Duration::from_secs(5))
        .acquire_timeout(Duration::from_millis(300))
        .response_timeout(Duration::from_secs(5));
    let graph = Graph::connect(config.build().unwrap()).unwrap();
    let mut tx = graph.start_txn_pipelined(|_, _, _| None).await.unwrap();
    tx.run("RETURN 1").await.unwrap();
    tx.rollback().await.unwrap();
    peer.await.unwrap();
}

#[tokio::test]
async fn a_lost_begin_closes_the_connection_and_cannot_turn_a_query_into_autocommit() {
    let (listener, port) = listen().await;
    let peer = tokio::spawn(async move {
        let mut socket = accept(&listener).await;
        expect(&mut socket, &[BEGIN, RUN, DISCARD]).await;
        assert_eq!(next_message(&mut socket).await, None);
    });
    let config = config(port, Duration::from_secs(5)).response_timeout(Duration::from_millis(300));
    let graph = Graph::connect(config.build().unwrap()).unwrap();
    let mut tx = graph.start_txn_pipelined(|_, _, _| None).await.unwrap();
    let first = timeout(Duration::from_secs(2), tx.run("RETURN 1")).await;
    assert!(matches!(first, Ok(Err(Error::ConnectionTimedOut))));
    assert!(tx.started_at().is_none());
    assert!(matches!(
        tx.run("RETURN 2").await,
        Err(Error::IncompleteBoltExchange)
    ));
    assert!(matches!(
        tx.commit().await,
        Err(Error::IncompleteBoltExchange)
    ));
    timeout(Duration::from_secs(2), peer)
        .await
        .unwrap()
        .unwrap();
}
