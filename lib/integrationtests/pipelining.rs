use neo4rs::{query, ConfigBuilder, Graph, Row, Txn};
use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

const RUN: u8 = 0x10;
const BEGIN: u8 = 0x11;
const COMMIT: u8 = 0x12;
const ROLLBACK: u8 = 0x13;
const RESET: u8 = 0x0f;
const DISCARD: u8 = 0x2f;
const PULL: u8 = 0x3f;

const SUCCESS_EMPTY: &[u8] = &[0xb1, 0x70, 0xa0];
const SUCCESS_FIELDS: &[u8] = b"\xb1\x70\xa1\x86fields\x91\x83one";
const SUCCESS_DONE: &[u8] = b"\xb1\x70\xa1\x84type\x81r";
const SUCCESS_BOOKMARK: &[u8] = b"\xb1\x70\xa1\x88bookmark\x82bm";
/// BEGIN's answer naming the database the transaction runs on.
const SUCCESS_DB_HOME: &[u8] = b"\xb1\x70\xa1\x82db\x84home";
const SUCCESS_HAS_MORE: &[u8] = b"\xb1\x70\xa1\x88has_more\xc3";
/// RUN's answer inside a transaction: the fields and the id of the query's result.
const SUCCESS_FIELDS_QID_0: &[u8] = b"\xb1\x70\xa2\x86fields\x91\x83one\x83qid\x00";
const RECORD_ONE: &[u8] = &[0xb1, 0x71, 0x91, 0x01];
/// A RECORD whose single value is a structure with an unknown signature.
const RECORD_UNDECODABLE: &[u8] = &[0xb1, 0x71, 0x91, 0xb0, 0x01];
const IGNORED: &[u8] = &[0xb0, 0x7e];
const FAILURE_SYNTAX: &[u8] =
    b"\xb1\x7f\xa2\x84code\xd0\x25Neo.ClientError.Statement.SyntaxError\x87message\x83bad";

async fn message(socket: &mut TcpStream) -> Vec<u8> {
    let mut body = Vec::new();
    loop {
        let length = socket.read_u16().await.unwrap();
        if length == 0 {
            return body;
        }
        let offset = body.len();
        body.resize(offset + usize::from(length), 0);
        socket.read_exact(&mut body[offset..]).await.unwrap();
    }
}

async fn send(socket: &mut TcpStream, bytes: &[u8]) {
    socket.write_u16(bytes.len() as u16).await.unwrap();
    socket.write_all(bytes).await.unwrap();
    socket.write_u16(0).await.unwrap();
}

async fn hello(socket: &mut TcpStream) {
    let mut handshake = [0; 20];
    socket.read_exact(&mut handshake).await.unwrap();
    socket.write_all(&[0, 0, 4, 4]).await.unwrap();
    assert_eq!(message(socket).await[1], 0x01);
    send(
        socket,
        b"\xb1\x70\xa2\x86server\x89Neo4j/4.4\x8dconnection_id\x84test",
    )
    .await;
}

async fn expect(socket: &mut TcpStream, signature: u8) {
    assert_eq!(message(socket).await[1], signature);
}

/// The server has not answered the previous request, so a client that does not
/// pipeline never sends the next one. Fail fast instead of waiting for the
/// client side timeout.
async fn expect_pipelined(socket: &mut TcpStream, signature: u8, what: &str) {
    let request = tokio::time::timeout(Duration::from_secs(2), message(socket))
        .await
        .unwrap_or_else(|_| panic!("{what} was not pipelined with the previous request"));
    assert_eq!(request[1], signature);
}

async fn run_and_pull(socket: &mut TcpStream) {
    expect(socket, RUN).await;
    expect_pipelined(socket, PULL, "PULL").await;
}

/// BEGIN, RUN and `follow_up` all arrive before the server answers BEGIN.
async fn begin_run_and(socket: &mut TcpStream, follow_up: u8) {
    expect(socket, BEGIN).await;
    expect_pipelined(socket, RUN, "RUN").await;
    expect_pipelined(socket, follow_up, "the request after RUN").await;
}

async fn reset(socket: &mut TcpStream) {
    expect(socket, RESET).await;
    send(socket, SUCCESS_EMPTY).await;
}

async fn one_row(socket: &mut TcpStream) {
    send(socket, SUCCESS_FIELDS).await;
    send(socket, RECORD_ONE).await;
    send(socket, SUCCESS_DONE).await;
}

/// Starts a stub server that accepts exactly one connection and drives it with `serve`.
async fn stub<F, Fut>(serve: F) -> (Graph, JoinHandle<()>)
where
    F: FnOnce(TcpStream) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send,
{
    stub_with(|config| config, serve).await
}

/// [`stub`] with the driver configuration changed by `configure`.
async fn stub_with<F, Fut>(
    configure: impl FnOnce(ConfigBuilder) -> ConfigBuilder,
    serve: F,
) -> (Graph, JoinHandle<()>)
where
    F: FnOnce(TcpStream) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        hello(&mut socket).await;
        serve(socket).await;
    });
    let config = ConfigBuilder::default()
        .uri(format!("bolt://{address}"))
        .user("test")
        .password("test")
        .max_connections(1)
        .fetch_size(10)
        .connection_timeout(Duration::from_secs(5));
    let config = configure(config).build().unwrap();
    (Graph::connect(config).unwrap(), server)
}

async fn with_watchdog(test: impl Future<Output = ()>) {
    tokio::time::timeout(Duration::from_secs(30), test)
        .await
        .unwrap();
}

fn assert_one(row: Option<Row>) {
    assert_eq!(row.unwrap().get::<i64>("one").unwrap(), 1);
}

async fn assert_one_row(graph: &Graph) {
    let mut stream = graph.execute(query("RETURN 1 AS one")).await.unwrap();
    let row = stream.next().await.unwrap().unwrap();
    assert_eq!(row.get::<i64>("one").unwrap(), 1);
    assert!(stream.next().await.unwrap().is_none());
    stream.finish().await.unwrap();
}

#[tokio::test]
async fn execute_pipelines_run_and_pull() {
    with_watchdog(async {
        let (graph, server) = stub(|mut socket| async move {
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
        })
        .await;
        let client = tokio::spawn(async move { assert_one_row(&graph).await });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn run_pipelines_run_and_discard() {
    with_watchdog(async {
        let (graph, server) = stub(|mut socket| async move {
            expect(&mut socket, RUN).await;
            expect_pipelined(&mut socket, DISCARD, "DISCARD").await;
            send(&mut socket, SUCCESS_FIELDS).await;
            send(&mut socket, SUCCESS_DONE).await;
        })
        .await;
        let client = tokio::spawn(async move {
            graph.run(query("CREATE (n)")).await.unwrap();
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn failed_run_consumes_the_ignored_pull_and_keeps_the_connection_reusable() {
    with_watchdog(async {
        let (graph, server) = stub(|mut socket| async move {
            run_and_pull(&mut socket).await;
            send(&mut socket, FAILURE_SYNTAX).await;
            send(&mut socket, IGNORED).await;
            // Same socket: the pooled connection is reused, not replaced.
            reset(&mut socket).await;
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
        })
        .await;
        let client = tokio::spawn(async move {
            let error = graph.execute(query("RETURN")).await.err().unwrap();
            assert!(matches!(error, neo4rs::Error::Neo4j(_)), "{error:?}");
            assert_one_row(&graph).await;
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn undecodable_record_can_be_drained_and_the_connection_reused() {
    with_watchdog(async {
        let (graph, server) = stub(|mut socket| async move {
            run_and_pull(&mut socket).await;
            send(&mut socket, SUCCESS_FIELDS).await;
            send(&mut socket, RECORD_UNDECODABLE).await;
            send(&mut socket, RECORD_ONE).await;
            send(&mut socket, SUCCESS_DONE).await;
            reset(&mut socket).await;
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
        })
        .await;
        let client = tokio::spawn(async move {
            let mut stream = graph.execute(query("RETURN 1 AS one")).await.unwrap();
            assert!(stream.next().await.is_err());
            // The stream is still positioned inside the same PULL and continues.
            let row = stream.next().await.unwrap().unwrap();
            assert_eq!(row.get::<i64>("one").unwrap(), 1);
            assert!(stream.next().await.unwrap().is_none());
            stream.finish().await.unwrap();
            assert_one_row(&graph).await;
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

/// After the first query's RUN and PULL: its result comes in two batches, with another query
/// of the transaction between them, then the transaction commits. Returns the other query's RUN.
async fn two_batches_around_a_query(socket: &mut TcpStream) -> Vec<u8> {
    send(socket, SUCCESS_FIELDS_QID_0).await;
    send(socket, RECORD_ONE).await;
    send(socket, SUCCESS_HAS_MORE).await;
    let run = message(socket).await;
    assert_eq!(run[1], RUN);
    expect_pipelined(socket, DISCARD, "DISCARD").await;
    send(socket, SUCCESS_FIELDS).await;
    send(socket, SUCCESS_DONE).await;
    // The next batch is pulled only once the first one is consumed, after the other
    // query of the transaction, so the PULL names this stream's result.
    let pull = message(socket).await;
    assert_eq!(pull[1], PULL);
    assert!(pull.windows(5).any(|w| w == b"\x83qid\x00"), "{pull:x?}");
    send(socket, RECORD_ONE).await;
    send(socket, SUCCESS_DONE).await;
    expect(socket, COMMIT).await;
    send(socket, SUCCESS_BOOKMARK).await;
    run
}

/// The client of [`two_batches_around_a_query`], up to the commit.
async fn read_two_batches_around_a_query(txn: &mut Txn) {
    let mut stream = txn.execute(query("RETURN 1 AS one")).await.unwrap();
    // `pop` reads only the buffer: `execute` must have received the first batch.
    assert_one(stream.pop());
    txn.run(query("CREATE (n)")).await.unwrap();
    assert_one(stream.next(&mut *txn).await.unwrap());
    assert!(stream.next(&mut *txn).await.unwrap().is_none());
}

#[tokio::test]
async fn transaction_execute_pipelines_pull_and_pulls_later_batches_lazily() {
    with_watchdog(async {
        let (graph, server) = stub(|mut socket| async move {
            expect(&mut socket, BEGIN).await;
            send(&mut socket, SUCCESS_EMPTY).await;
            run_and_pull(&mut socket).await;
            two_batches_around_a_query(&mut socket).await;
        })
        .await;
        let client = tokio::spawn(async move {
            let mut txn = graph.start_txn().await.unwrap();
            read_two_batches_around_a_query(&mut txn).await;
            txn.commit().await.unwrap();
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn transaction_streams_receive_their_first_batch_before_the_next_query() {
    with_watchdog(async {
        let (graph, server) = stub(|mut socket| async move {
            expect(&mut socket, BEGIN).await;
            send(&mut socket, SUCCESS_EMPTY).await;
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
            expect(&mut socket, COMMIT).await;
            send(&mut socket, SUCCESS_BOOKMARK).await;
        })
        .await;
        let client = tokio::spawn(async move {
            let mut txn = graph.start_txn().await.unwrap();
            let mut first = txn.execute(query("RETURN 1 AS one")).await.unwrap();
            let mut second = txn.execute(query("RETURN 1 AS one")).await.unwrap();
            assert_one(second.next(&mut txn).await.unwrap());
            assert!(second.next(&mut txn).await.unwrap().is_none());
            assert_one(first.next(&mut txn).await.unwrap());
            assert!(first.next(&mut txn).await.unwrap().is_none());
            txn.commit().await.unwrap();
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn transaction_execute_returns_a_failed_query_and_the_transaction_rolls_back() {
    // The query fails on RUN, and the pipelined PULL is ignored, or on its first PULL.
    for (run_answer, pull_answer) in [(FAILURE_SYNTAX, IGNORED), (SUCCESS_FIELDS, FAILURE_SYNTAX)] {
        with_watchdog(async {
            let (graph, server) = stub(move |mut socket| async move {
                expect(&mut socket, BEGIN).await;
                send(&mut socket, SUCCESS_EMPTY).await;
                run_and_pull(&mut socket).await;
                send(&mut socket, run_answer).await;
                send(&mut socket, pull_answer).await;
                // After the failure the server ignores every request until it is reset.
                expect(&mut socket, ROLLBACK).await;
                send(&mut socket, IGNORED).await;
                reset(&mut socket).await;
            })
            .await;
            let client = tokio::spawn(async move {
                let mut txn = graph.start_txn().await.unwrap();
                let error = txn.execute(query("RETURN 1 AS one")).await.err().unwrap();
                assert!(matches!(error, neo4rs::Error::Neo4j(_)), "{error:?}");
                txn.rollback().await.unwrap();
            });
            server.await.unwrap();
            client.await.unwrap();
        })
        .await;
    }
}

#[tokio::test]
async fn dropped_stream_is_drained_and_the_connection_reused() {
    with_watchdog(async {
        let (graph, server) = stub(|mut socket| async move {
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
            // Same socket: the pending PULL response is drained, then the
            // connection is reset and reused instead of being replaced.
            reset(&mut socket).await;
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
        })
        .await;
        let client = tokio::spawn(async move {
            let stream = graph.execute(query("RETURN 1 AS one")).await.unwrap();
            drop(stream);
            assert_one_row(&graph).await;
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

/// Hands out a clean connection unchecked if it answered less than a minute ago.
fn skip_clean_resets(config: ConfigBuilder) -> ConfigBuilder {
    config.liveness_check_timeout(Duration::from_secs(60))
}

#[tokio::test]
async fn clean_connection_is_reused_without_reset() {
    with_watchdog(async {
        let (graph, server) = stub_with(skip_clean_resets, |mut socket| async move {
            // Every request below arrives on the same socket with no RESET before it.
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
            expect(&mut socket, RUN).await;
            expect_pipelined(&mut socket, DISCARD, "DISCARD").await;
            send(&mut socket, SUCCESS_FIELDS).await;
            send(&mut socket, SUCCESS_DONE).await;
            expect(&mut socket, BEGIN).await;
            send(&mut socket, SUCCESS_EMPTY).await;
            expect(&mut socket, COMMIT).await;
            send(&mut socket, SUCCESS_BOOKMARK).await;
            expect(&mut socket, BEGIN).await;
            send(&mut socket, SUCCESS_EMPTY).await;
            expect(&mut socket, ROLLBACK).await;
            send(&mut socket, SUCCESS_EMPTY).await;
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
        })
        .await;
        let client = tokio::spawn(async move {
            assert_one_row(&graph).await;
            graph.run(query("CREATE (n)")).await.unwrap();
            graph.start_txn().await.unwrap().commit().await.unwrap();
            graph.start_txn().await.unwrap().rollback().await.unwrap();
            assert_one_row(&graph).await;
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn finished_stream_is_reused_without_reset() {
    with_watchdog(async {
        let (graph, server) = stub_with(skip_clean_resets, |mut socket| async move {
            run_and_pull(&mut socket).await;
            send(&mut socket, SUCCESS_FIELDS).await;
            send(&mut socket, RECORD_ONE).await;
            send(&mut socket, SUCCESS_HAS_MORE).await;
            expect(&mut socket, DISCARD).await;
            send(&mut socket, SUCCESS_DONE).await;
            // `finish` completed the result on the server: no RESET before the next query.
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
        })
        .await;
        let client = tokio::spawn(async move {
            let stream = graph.execute(query("RETURN 1 AS one")).await.unwrap();
            stream.finish().await.unwrap();
            assert_one_row(&graph).await;
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn failed_query_resets_the_connection_before_reuse() {
    with_watchdog(async {
        let (graph, server) = stub_with(skip_clean_resets, |mut socket| async move {
            run_and_pull(&mut socket).await;
            send(&mut socket, FAILURE_SYNTAX).await;
            send(&mut socket, IGNORED).await;
            reset(&mut socket).await;
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
        })
        .await;
        let client = tokio::spawn(async move {
            assert!(graph.execute(query("RETURN")).await.is_err());
            assert_one_row(&graph).await;
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn stream_left_open_resets_the_connection_before_reuse() {
    with_watchdog(async {
        let (graph, server) = stub_with(skip_clean_resets, |mut socket| async move {
            run_and_pull(&mut socket).await;
            send(&mut socket, SUCCESS_FIELDS).await;
            send(&mut socket, RECORD_ONE).await;
            send(&mut socket, SUCCESS_HAS_MORE).await;
            // The server still holds the rest of the result.
            reset(&mut socket).await;
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
        })
        .await;
        let client = tokio::spawn(async move {
            let mut stream = graph.execute(query("RETURN 1 AS one")).await.unwrap();
            stream.next().await.unwrap().unwrap();
            drop(stream);
            assert_one_row(&graph).await;
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn unused_connection_is_reset_after_the_liveness_check_timeout() {
    with_watchdog(async {
        let (graph, server) = stub_with(
            |config| config.liveness_check_timeout(Duration::from_millis(50)),
            |mut socket| async move {
                run_and_pull(&mut socket).await;
                one_row(&mut socket).await;
                reset(&mut socket).await;
                run_and_pull(&mut socket).await;
                one_row(&mut socket).await;
            },
        )
        .await;
        let client = tokio::spawn(async move {
            assert_one_row(&graph).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_one_row(&graph).await;
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn pipelined_begin_is_sent_with_run_and_pull() {
    with_watchdog(async {
        let (graph, server) = stub(|mut socket| async move {
            begin_run_and(&mut socket, PULL).await;
            send(&mut socket, SUCCESS_DB_HOME).await;
            let run = two_batches_around_a_query(&mut socket).await;
            // The v2 protocol sends the later queries to the database BEGIN's answer named;
            // the default one ignores that answer, as it does after a standalone BEGIN.
            let names_home = run.windows(8).any(|w| w == b"\x82db\x84home");
            let v2 = cfg!(feature = "unstable-bolt-protocol-impl-v2");
            assert_eq!(names_home, v2, "{run:x?}");
        })
        .await;
        let client = tokio::spawn(async move {
            let mut txn = graph.start_txn_pipelined(|_, _, _| None).await.unwrap();
            read_two_batches_around_a_query(&mut txn).await;
            #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
            assert_eq!(txn.commit().await.unwrap().as_deref(), Some("bm"));
            #[cfg(not(feature = "unstable-bolt-protocol-impl-v2"))]
            txn.commit().await.unwrap();
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn pipelined_begin_is_sent_with_run_and_discard() {
    with_watchdog(async {
        // A DISCARD keeps no rows, so even the largest fetch size allocates no buffer for them.
        let configure = |config: ConfigBuilder| config.fetch_size(usize::MAX);
        let (graph, server) = stub_with(configure, |mut socket| async move {
            begin_run_and(&mut socket, DISCARD).await;
            send(&mut socket, SUCCESS_EMPTY).await;
            send(&mut socket, SUCCESS_FIELDS).await;
            send(&mut socket, SUCCESS_DONE).await;
            expect(&mut socket, COMMIT).await;
            send(&mut socket, SUCCESS_BOOKMARK).await;
        })
        .await;
        let client = tokio::spawn(async move {
            let mut txn = graph.start_txn_pipelined(|_, _, _| None).await.unwrap();
            txn.run(query("CREATE (n)")).await.unwrap();
            txn.commit().await.unwrap();
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn failed_pipelined_begin_fails_the_first_query_and_resets_the_connection() {
    with_watchdog(async {
        let (graph, server) = stub_with(skip_clean_resets, |mut socket| async move {
            begin_run_and(&mut socket, PULL).await;
            // BEGIN is refused, so the server ignores RUN and PULL.
            send(&mut socket, FAILURE_SYNTAX).await;
            send(&mut socket, IGNORED).await;
            send(&mut socket, IGNORED).await;
            // Same socket: the ignored replies are drained and the connection is reset.
            reset(&mut socket).await;
            run_and_pull(&mut socket).await;
            one_row(&mut socket).await;
        })
        .await;
        let client = tokio::spawn(async move {
            let mut txn = graph.start_txn_pipelined(|_, _, _| None).await.unwrap();
            let error = txn.execute(query("RETURN 1 AS one")).await.err().unwrap();
            assert!(matches!(error, neo4rs::Error::Neo4j(_)), "{error:?}");
            assert_one_row(&graph).await;
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn pipelined_begin_retry_clock_starts_when_begin_is_first_sent() {
    static RETRIES: Mutex<Vec<(u32, Duration)>> = Mutex::new(Vec::new());
    with_watchdog(async {
        let (graph, server) = stub(|mut socket| async move {
            for _ in 0..2 {
                begin_run_and(&mut socket, DISCARD).await;
                send(&mut socket, FAILURE_SYNTAX).await;
                send(&mut socket, IGNORED).await;
                send(&mut socket, IGNORED).await;
                reset(&mut socket).await;
            }
            begin_run_and(&mut socket, DISCARD).await;
            send(&mut socket, SUCCESS_EMPTY).await;
            send(&mut socket, SUCCESS_FIELDS).await;
            send(&mut socket, SUCCESS_DONE).await;
            expect(&mut socket, COMMIT).await;
            send(&mut socket, SUCCESS_BOOKMARK).await;
        })
        .await;
        let client = tokio::spawn(async move {
            let mut txn = graph
                .start_txn_pipelined(|_, attempt, elapsed| {
                    RETRIES.lock().unwrap().push((attempt, elapsed));
                    Some(Duration::from_millis(100))
                })
                .await
                .unwrap();
            // Holding the reserved connection does not count against the retries.
            tokio::time::sleep(Duration::from_millis(500)).await;
            txn.run(query("CREATE (n)")).await.unwrap();
            txn.commit().await.unwrap();
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
    let retries = RETRIES.lock().unwrap();
    assert_eq!(retries.iter().map(|r| r.0).collect::<Vec<_>>(), [1, 2]);
    assert!(retries[0].1 < Duration::from_millis(500), "{retries:?}");
    // The clock keeps running from the first BEGIN, across the first delay.
    assert!(retries[1].1 >= Duration::from_millis(100), "{retries:?}");
}

#[tokio::test]
async fn pipelined_begin_waits_for_its_reply_under_the_response_timeout() {
    with_watchdog(async {
        let (graph, server) = stub_with(
            // The acquire timeout bounds a standalone BEGIN, not one sent with RUN.
            |config| {
                config
                    .acquire_timeout(Duration::from_millis(200))
                    .response_timeout(Duration::from_secs(1))
            },
            |mut socket| async move {
                begin_run_and(&mut socket, DISCARD).await;
                tokio::time::sleep(Duration::from_millis(500)).await;
                send(&mut socket, SUCCESS_EMPTY).await;
                send(&mut socket, SUCCESS_FIELDS).await;
                send(&mut socket, SUCCESS_DONE).await;
                expect(&mut socket, COMMIT).await;
                send(&mut socket, SUCCESS_BOOKMARK).await;
                reset(&mut socket).await;
                // Never answered: the client gives up and closes the connection.
                begin_run_and(&mut socket, DISCARD).await;
                assert_eq!(socket.read(&mut [0]).await.unwrap(), 0);
            },
        )
        .await;
        let client = tokio::spawn(async move {
            let mut txn = graph.start_txn_pipelined(|_, _, _| None).await.unwrap();
            txn.run(query("CREATE (n)")).await.unwrap();
            txn.commit().await.unwrap();
            let mut txn = graph.start_txn_pipelined(|_, _, _| None).await.unwrap();
            let sent = Instant::now();
            let error = txn.run(query("CREATE (n)")).await.err().unwrap();
            assert!(
                matches!(error, neo4rs::Error::ConnectionTimedOut),
                "{error:?}"
            );
            assert!(sent.elapsed() >= Duration::from_secs(1));
        });
        server.await.unwrap();
        client.await.unwrap();
    })
    .await;
}
