#[cfg(not(feature = "unstable-bolt-protocol-impl-v2"))]
use crate::messages::{BoltRequest, BoltResponse};
#[cfg(feature = "unstable-bolt-protocol-impl-v2")]
use {
    crate::bolt::{Begin, Commit, ExpectedResponse, Message, Summary},
    crate::bookmarks::Bookmark,
    log::debug,
};

use crate::config::ImpersonateUser;
#[cfg(not(feature = "unstable-bolt-protocol-impl-v2"))]
use crate::{BoltMap, BoltType};
use crate::{
    Operation, RunResult,
    config::{Database, LiveConfig},
    errors::{Error, Result},
    graph::ConnectionPoolManager,
    pool::{ConnectionManager, DiscardOnAbandon, ManagedConnection},
    query::{DISCARD_FETCH_SIZE, FollowUp, Query},
    retry::Retry,
    stream::RowStream,
};
use bytes::Bytes;
use std::time::{Duration, Instant};

/// Options sent to Neo4j when an explicit transaction is started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransactionConfig {
    tx_timeout: Option<Duration>,
    tx_metadata: Option<Vec<(String, String)>>,
}

impl TransactionConfig {
    /// Sets the server-side transaction timeout.
    ///
    /// A timeout of zero disables the transaction timeout.
    /// Positive sub-millisecond timeouts are rounded up to one millisecond.
    /// Timeouts larger than the Bolt protocol supports return an error when the transaction starts.
    pub fn with_tx_timeout(mut self, tx_timeout: Duration) -> Self {
        self.tx_timeout = Some(tx_timeout);
        self
    }

    /// Sets metadata attached to the transaction as string key/value pairs.
    pub fn with_tx_metadata(mut self, tx_metadata: Vec<(String, String)>) -> Self {
        self.tx_metadata = Some(tx_metadata);
        self
    }

    fn tx_timeout_millis(timeout: Duration) -> Result<i64> {
        let millis = timeout.as_millis();
        let millis = millis + u128::from(timeout.subsec_nanos() % 1_000_000 != 0);
        i64::try_from(millis).map_err(|error| Error::IntegerOverflow("tx_timeout", error))
    }

    #[cfg(not(feature = "unstable-bolt-protocol-impl-v2"))]
    fn into_bolt_map(self) -> Result<BoltMap> {
        let mut extra = BoltMap::new();
        if let Some(timeout) = self.tx_timeout {
            extra.put(
                "tx_timeout".into(),
                Self::tx_timeout_millis(timeout)?.into(),
            );
        }
        if let Some(tx_metadata) = self.tx_metadata {
            let metadata = tx_metadata
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect();
            extra.put("tx_metadata".into(), BoltType::Map(metadata));
        }
        Ok(extra)
    }
}

type Guard = DiscardOnAbandon<ConnectionManager>;

enum State {
    Reserved {
        connection: ManagedConnection,
        retry: BeginRetry,
    },
    Open {
        connection: Guard,
        started: Instant,
    },
    // A failed or cancelled BEGIN must never allow a later RUN in autocommit mode.
    Failed,
}

struct BeginRetry {
    pool: ConnectionPoolManager,
    delay: fn(&Error, u32, Duration) -> Option<Duration>,
    attempt: u32,
}

impl BeginRetry {
    async fn wait(&mut self, error: Error, first: Instant) -> Result<()> {
        let Some(delay) = (self.delay)(&error, self.attempt, first.elapsed()) else {
            return Err(error);
        };
        tokio::time::sleep(delay).await;
        self.attempt += 1;
        Ok(())
    }

    async fn acquire(
        &mut self,
        db: &Option<Database>,
        user: &Option<ImpersonateUser>,
        first: Instant,
    ) -> Result<ManagedConnection> {
        loop {
            match self
                .pool
                .get(Some(Operation::Write), db.clone(), user.clone(), &[])
                .await
            {
                Ok(connection) => return Ok(connection),
                Err(error) => self.wait(error, first).await?,
            }
        }
    }
}

/// A transaction created by [`crate::Graph::start_txn`] or [`crate::Graph::start_txn_pipelined`].
///
/// When a transaction is started, a dedicated connection is reserved and moved into the handle.
/// Dropping a handle with an outstanding BEGIN or an open transaction discards its connection
/// so the server can roll back. Completed and unused transactions return their connections to
/// the pool.
pub struct Txn {
    db: Option<Database>,
    fetch_size: usize,
    state: State,
    operation: Operation,
    imp_user: Option<ImpersonateUser>,
    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    bookmark: Option<String>,
}

impl Txn {
    pub(crate) async fn pipelined(
        config: &LiveConfig,
        pool: ConnectionPoolManager,
        delay: fn(&Error, u32, Duration) -> Option<Duration>,
    ) -> Result<Self> {
        let mut retry = BeginRetry {
            pool,
            delay,
            attempt: 1,
        };
        let connection = retry
            .acquire(&config.db, &config.imp_user, Instant::now())
            .await?;
        Ok(Self {
            db: config.db.clone(),
            fetch_size: config.fetch_size,
            state: State::Reserved { connection, retry },
            operation: Operation::Write,
            imp_user: config.imp_user.clone(),
            #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
            bookmark: None,
        })
    }

    pub(crate) async fn new(
        db: Option<Database>,
        fetch_size: usize,
        connection: ManagedConnection,
        operation: Operation,
        imp_user: Option<ImpersonateUser>,
        bookmarks: &[String],
        config: TransactionConfig,
    ) -> Result<Self> {
        let begin = Self::begin_message(&connection, db.as_deref(), bookmarks, config)?;
        let mut connection = Guard::new(connection);
        let started = Instant::now();
        let database = tokio::time::timeout(
            connection.control_timeout(),
            Self::begin(&mut connection, [begin]),
        )
        .await
        .map_err(|_| Error::ConnectionTimedOut)??;
        Ok(Self {
            db: database.or(db),
            fetch_size,
            state: State::Open {
                connection,
                started,
            },
            operation,
            imp_user,
            #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
            bookmark: None,
        })
    }

    #[cfg(not(feature = "unstable-bolt-protocol-impl-v2"))]
    fn begin_message(
        connection: &ManagedConnection,
        db: Option<&str>,
        _bookmarks: &[String],
        config: TransactionConfig,
    ) -> Result<Bytes> {
        BoltRequest::begin(db, config.into_bolt_map()?).into_bytes(connection.version())
    }

    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    fn begin_message(
        connection: &ManagedConnection,
        db: Option<&str>,
        bookmarks: &[String],
        config: TransactionConfig,
    ) -> Result<Bytes> {
        debug!("Starting transaction with bookmarks: {:?}", bookmarks);
        let mut builder = Begin::builder(db).with_bookmarks(bookmarks);
        if let Some(timeout) = config.tx_timeout {
            builder = builder.with_tx_timeout(TransactionConfig::tx_timeout_millis(timeout)?);
        }
        if let Some(tx_metadata) = config.tx_metadata {
            builder = builder.with_tx_metadata(tx_metadata);
        }
        Ok(builder.build(connection.version()).to_bytes()?)
    }

    // Guard before sending: the server may open the transaction even if its answer is lost.
    // Only an explicit refusal lets the pool drain any IGNORED replies and reset for reuse.
    async fn begin(
        connection: &mut Guard,
        messages: impl IntoIterator<Item = Bytes>,
    ) -> Result<Option<Database>> {
        connection.send_pipelined(messages).await?;
        #[cfg(not(feature = "unstable-bolt-protocol-impl-v2"))]
        match connection.recv().await? {
            BoltResponse::Success(_) => Ok(None),
            refused @ BoltResponse::Failure(_) => {
                connection.close_transaction();
                Err(refused.into_error("BEGIN"))
            }
            msg => Err(msg.into_error("BEGIN")),
        }
        #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
        match connection
            .recv_as::<<Begin<'_> as ExpectedResponse>::Response>()
            .await?
        {
            Summary::Success(response) => Ok(response.metadata.db),
            Summary::Ignored => Err(Error::Ignored("Failed to start transaction")),
            Summary::Failure(failure) => {
                connection.close_transaction();
                Err(failure.into_error())
            }
        }
    }

    /// When the successful BEGIN was sent, or `None` if the transaction hasn't started.
    pub fn started_at(&self) -> Option<Instant> {
        match self.state {
            State::Open { started, .. } => Some(started),
            _ => None,
        }
    }

    fn active_connection(&mut self) -> Result<&mut Guard> {
        match &mut self.state {
            State::Open { connection, .. } => Ok(connection),
            _ => Err(Error::IncompleteBoltExchange),
        }
    }

    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    /// Runs multiple queries one after the other in the same connection,
    /// merging all counters from each result summary.
    pub async fn run_queries<Q: Into<Query>>(
        &mut self,
        queries: impl IntoIterator<Item = Q>,
    ) -> Result<crate::summary::Counters> {
        let mut counters = crate::summary::Counters::default();
        for query in queries {
            let q = query.into().imp_user(self.imp_user.clone());
            let summary = self.run(q).await?;
            counters += summary.stats();
            self.save_bookmark_state(&summary);
        }
        Ok(counters)
    }

    #[cfg(not(feature = "unstable-bolt-protocol-impl-v2"))]
    /// Runs multiple queries one after the other in the same connection
    pub async fn run_queries<Q: Into<Query>>(
        &mut self,
        queries: impl IntoIterator<Item = Q>,
    ) -> Result<()> {
        for query in queries {
            let q = query.into().imp_user(self.imp_user.clone());
            self.run(q).await?;
        }
        Ok(())
    }

    /// Runs a single query and discards the stream.
    pub async fn run(&mut self, q: impl Into<Query>) -> Result<RunResult> {
        let query = self.with_extras(q.into());
        let result = match &mut self.state {
            State::Open { connection, .. } => query.run(connection).await,
            _ => {
                let stream = self
                    .send_with_begin(query, DISCARD_FETCH_SIZE, FollowUp::Discard)
                    .await?;
                stream.finish(self.handle()).await
            }
        };
        #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
        if let Ok(summary) = &result {
            self.save_bookmark_state(summary);
        }
        result
    }

    /// Executes a query and returns a [`RowStream`].
    ///
    /// The query runs on the server right away. The request for the first batch of records,
    /// up to the fetch size, is pipelined with it, and that batch is received before the
    /// stream is returned, so no response is left in flight for the other streams of the
    /// transaction. An error in that batch is returned here. If receiving that batch is
    /// cancelled, or meets a record that cannot be decoded, the transaction cannot continue
    /// and must be dropped. The stream pulls the batches after it as it is consumed. To run
    /// a query without reading its records, use [`Txn::run`].
    pub async fn execute(&mut self, q: impl Into<Query>) -> Result<RowStream> {
        let query = self.with_extras(q.into());
        match &mut self.state {
            State::Open { connection, .. } => query.execute_mut(self.fetch_size, connection).await,
            _ => {
                let mut stream = self
                    .send_with_begin(query, self.fetch_size, FollowUp::Pull)
                    .await?;
                stream.receive(self.active_connection()?).await?;
                Ok(stream)
            }
        }
    }

    fn with_extras(&self, mut query: Query) -> Query {
        if let Some(db) = self.db.as_deref() {
            query = query.extra("db", db);
        }
        query.extra("mode", if self.operation.is_read() { "r" } else { "w" })
    }

    /// Sends BEGIN with the first query of a reserved transaction and receives RUN's reply.
    /// The query keeps its parameters until BEGIN succeeds, so a retry sends it again.
    async fn send_with_begin(
        &mut self,
        mut query: Query,
        fetch_size: usize,
        follow_up: FollowUp,
    ) -> Result<RowStream> {
        let State::Reserved {
            mut connection,
            mut retry,
        } = std::mem::replace(&mut self.state, State::Failed)
        else {
            return Err(Error::IncompleteBoltExchange);
        };
        let mut first_begin = None;
        loop {
            let begin = Self::begin_message(
                &connection,
                self.db.as_deref(),
                &[],
                TransactionConfig::default(),
            )?;
            let run = query.run_bytes(&connection)?;
            let next = follow_up.request(fetch_size, &connection)?;
            let mut guarded = Guard::new(connection);
            let started = Instant::now();
            // The server can hold BEGIN's reply until RUN finishes. Both replies
            // use the connection's response timeout for this pipeline.
            match Self::begin(&mut guarded, [begin, run, next]).await {
                Ok(db) => {
                    if db.is_some() {
                        self.db = db;
                    }
                    self.state = State::Open {
                        connection: guarded,
                        started,
                    };
                    break;
                }
                Err(error) => {
                    drop(guarded);
                    let first = *first_begin.get_or_insert(started);
                    retry.wait(error, first).await?;
                    // Boxed: inline, the large acquisition future would grow every query's future.
                    connection = Box::pin(retry.acquire(&self.db, &self.imp_user, first)).await?;
                }
            }
        }
        // The statement is never sent again, so its parameters need not wait for RUN's reply.
        drop(query);
        // From here even a lost response belongs to RUN. Never replay it as a failed BEGIN.
        Query::receive_run(fetch_size, follow_up, self.active_connection()?)
            .await
            .map_err(Retry::into_inner)
    }

    /// Commits the transaction in progress
    #[cfg(not(feature = "unstable-bolt-protocol-impl-v2"))]
    pub async fn commit(mut self) -> Result<()> {
        if matches!(self.state, State::Reserved { .. }) {
            return Ok(());
        }
        let connection = self.active_connection()?;
        match connection.send_recv(BoltRequest::commit()).await? {
            BoltResponse::Success(_) => {
                connection.close_transaction();
                Ok(())
            }
            msg => Err(msg.into_error("COMMIT")),
        }
    }

    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    pub async fn commit(mut self) -> Result<Option<String>> {
        if matches!(self.state, State::Reserved { .. }) {
            return Ok(None);
        }
        let connection = self.active_connection()?;
        match connection.send_recv_as(Commit).await? {
            Summary::Success(resp) => {
                connection.close_transaction();
                self.save_bookmark_state(&resp.metadata);
                Ok(self.bookmark)
            }
            msg => Err(msg.into_error("COMMIT")),
        }
    }

    /// Rolls back the current transaction.
    ///
    /// If the server ignores the rollback because the transaction is in a failed state,
    /// the connection is reset before it can be reused.
    pub async fn rollback(mut self) -> Result<()> {
        if let State::Open { connection, .. } = &mut self.state {
            connection.rollback_transaction().await?;
            connection.close_transaction();
        }
        Ok(())
    }

    pub fn handle(&mut self) -> &mut impl TransactionHandle {
        self
    }

    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    pub fn last_bookmark(&self) -> Option<&str> {
        self.bookmark.as_deref()
    }

    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    fn save_bookmark_state(&mut self, summary: &impl Bookmark) {
        if let Some(bookmark) = summary.get_bookmark() {
            self.bookmark = Some(bookmark.to_string());
        } else {
            self.bookmark = None;
        }
    }
}

const _: () = {
    const fn assert_send_sync<T: ?Sized + Send + Sync>() {}
    assert_send_sync::<Txn>();
};

pub trait TransactionHandle: private::Handle {}

impl TransactionHandle for Txn {}
impl TransactionHandle for ManagedConnection {}
impl<T: TransactionHandle> TransactionHandle for &mut T {}

pub(crate) mod private {
    use crate::{Result, Txn, pool::ManagedConnection};

    pub trait Handle {
        fn connection(&mut self) -> Result<&mut ManagedConnection>;
    }

    impl Handle for Txn {
        fn connection(&mut self) -> Result<&mut ManagedConnection> {
            Ok(self.active_connection()?)
        }
    }

    impl Handle for ManagedConnection {
        fn connection(&mut self) -> Result<&mut ManagedConnection> {
            Ok(self)
        }
    }

    impl<T: Handle> Handle for &mut T {
        fn connection(&mut self) -> Result<&mut ManagedConnection> {
            (**self).connection()
        }
    }
}

#[cfg(test)]
mod transaction_config_tests {
    use super::TransactionConfig;
    use crate::errors::Error;
    use std::time::Duration;

    #[test]
    fn options_are_optional_and_preserve_values() {
        let default = TransactionConfig::default();
        assert_eq!(default.tx_timeout, None);
        assert_eq!(default.tx_metadata, None);

        let configured = TransactionConfig::default()
            .with_tx_timeout(Duration::from_secs(15))
            .with_tx_metadata(vec![
                ("operation".into(), "probe".into()),
                ("request_id".into(), "request-1".into()),
            ]);
        assert_eq!(configured.tx_timeout, Some(Duration::from_secs(15)));
        assert_eq!(
            configured.tx_metadata,
            Some(vec![
                ("operation".into(), "probe".into()),
                ("request_id".into(), "request-1".into()),
            ])
        );
    }

    #[test]
    fn timeout_is_rounded_up_to_milliseconds() {
        assert_eq!(
            TransactionConfig::tx_timeout_millis(Duration::ZERO).unwrap(),
            0
        );
        assert_eq!(
            TransactionConfig::tx_timeout_millis(Duration::from_nanos(1)).unwrap(),
            1
        );
        assert_eq!(
            TransactionConfig::tx_timeout_millis(Duration::from_micros(1_500)).unwrap(),
            2
        );
        assert_eq!(
            TransactionConfig::tx_timeout_millis(Duration::from_millis(15_000)).unwrap(),
            15_000
        );
    }

    #[test]
    fn timeout_outside_bolt_integer_range_returns_an_error() {
        let timeout = Duration::from_millis(i64::MAX as u64)
            .checked_add(Duration::from_millis(1))
            .unwrap();
        assert!(matches!(
            TransactionConfig::tx_timeout_millis(timeout),
            Err(Error::IntegerOverflow("tx_timeout", _))
        ));
    }
}
