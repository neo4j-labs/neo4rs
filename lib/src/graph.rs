#[cfg(feature = "unstable-bolt-protocol-impl-v2")]
use {
    crate::connection::{ConnectionInfo, Routing},
    crate::routing::{ClusterRoutingTableProvider, RoutedConnectionManager},
    crate::summary::ResultSummary,
    log::debug,
    std::sync::Arc,
};

use crate::RunResult;
use crate::config::ImpersonateUser;
use crate::pool::ManagedConnection;
use crate::query::RetryableQuery;
use crate::retry::Retry;
#[cfg(feature = "unstable-bolt-protocol-impl-v2")]
use crate::{
    Error,
    session::{Session, SessionConfig},
};
use crate::{
    Operation,
    config::{Config, ConfigBuilder, Database, LiveConfig},
    errors::Result,
    pool::{ConnectionPool, RETRY_FOR, create_pool},
    query::Query,
    stream::DetachedRowStream,
    txn::{TransactionConfig, Txn},
};
use backon::{ExponentialBuilder, RetryableWithContext};
use std::time::{Duration, Instant};

#[derive(Clone)]
pub(crate) enum ConnectionPoolManager {
    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    Routed(RoutedConnectionManager),
    Direct(ConnectionPool),
}

impl ConnectionPoolManager {
    #[allow(unused_variables)]
    pub(crate) async fn get(
        &self,
        operation: Option<Operation>,
        db: Option<Database>,
        imp_user: Option<ImpersonateUser>,
        bookmarks: &[String],
    ) -> Result<ManagedConnection> {
        match self {
            #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
            ConnectionPoolManager::Routed(manager) => {
                manager.get(operation, db, imp_user, bookmarks).await
            }
            ConnectionPoolManager::Direct(pool) => pool.get().await.map_err(crate::Error::from),
        }
    }

    fn backoff(&self) -> ExponentialBuilder {
        match self {
            #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
            ConnectionPoolManager::Routed(manager) => manager.backoff(),
            ConnectionPoolManager::Direct(pool) => pool.manager().backoff(),
        }
    }
}

/// A neo4j database abstraction.
/// This type can be cloned and shared across threads, internal resources
/// are reference-counted.
#[derive(Clone)]
pub struct Graph {
    config: LiveConfig,
    pool: ConnectionPoolManager,
}

/// Returns a [`Query`] which provides methods like [`Query::param`] to add parameters to the query
pub fn query(q: &str) -> Query {
    Query::new(q.to_owned())
}

impl Graph {
    /// Connects to the database with configurations provided.
    ///
    /// You can build a config using [`ConfigBuilder::default()`].
    pub fn connect(config: Config) -> Result<Self> {
        #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
        {
            let info = ConnectionInfo::new(
                &config.uri,
                &config.user,
                &config.password,
                &config.tls_config,
                config.connection_timeout,
                config.response_timeout.unwrap_or(config.connection_timeout),
                config.tcp_keepalive,
            )?;
            if matches!(info.init.routing, Routing::Yes(_)) {
                debug!("Routing enabled, creating a routed connection manager");
                let pool = ConnectionPoolManager::Routed(RoutedConnectionManager::new(
                    &config,
                    Arc::new(ClusterRoutingTableProvider::new(config.clone())),
                )?);
                Ok(Graph {
                    config: config.into_live_config(),
                    pool,
                })
            } else {
                let pool = ConnectionPoolManager::Direct(create_pool(&config)?);
                Ok(Graph {
                    config: config.into_live_config(),
                    pool,
                })
            }
        }
        #[cfg(not(feature = "unstable-bolt-protocol-impl-v2"))]
        {
            let pool = ConnectionPoolManager::Direct(create_pool(&config)?);
            Ok(Graph {
                config: config.into_live_config(),
                pool,
            })
        }
    }

    /// Connects to the database with default configurations
    pub fn new(
        uri: impl Into<String>,
        user: impl Into<String>,
        password: impl Into<String>,
    ) -> Result<Self> {
        let config = ConfigBuilder::default()
            .uri(uri)
            .user(user)
            .password(password)
            .build()?;
        Self::connect(config)
    }

    /// Starts a new transaction on the configured database.
    /// All queries that needs to be run/executed within the transaction
    /// should be executed using either [`Txn::run`] or [`Txn::execute`]
    ///
    /// Transactions will not be automatically retried on any failure.
    pub async fn start_txn(&self) -> Result<Txn> {
        self.start_txn_with_config(TransactionConfig::default())
            .await
    }

    /// Reserves a connection but sends BEGIN with the first RUN and its PULL or DISCARD.
    /// Use [`Graph::start_txn`] instead when the server must acknowledge BEGIN immediately.
    /// An unused transaction returns its connection without sending any transaction messages.
    /// All pipelined replies use the response timeout.
    ///
    /// Acquisition errors surface here, BEGIN errors at the first query. For either, `retry`
    /// receives the error, the attempt number (from one, shared by both) and the elapsed time,
    /// so it needs no state of its own and is a plain `fn`. Return a delay to retry or `None`
    /// to return the error; for no retries pass `|_, _, _| None`. For errors here the elapsed
    /// time counts from this call. For errors at the first query it counts from when BEGIN was
    /// first sent, so time holding the reserved connection does not count.
    ///
    /// Once BEGIN's success is received, the statement is never sent again. Before that, an
    /// I/O error or timeout can come after the server ran the statement inside a transaction
    /// that it then rolled back. Retrying runs it again, so retry such errors only for
    /// statements without effects outside the database. Two failures are always safe to retry:
    /// a refused BEGIN, an [`Error::Neo4j`](crate::Error::Neo4j), as the server ignored the
    /// statement, and any error returned here, as no statement was sent. The same I/O or
    /// timeout error can come from either step.
    ///
    /// If the first query fails before BEGIN succeeds, the transaction cannot continue: later
    /// queries and [`Txn::commit`] return an error, and [`Txn::rollback`] returns `Ok`, as no
    /// transaction was left open.
    pub async fn start_txn_pipelined(
        &self,
        retry: fn(&crate::Error, u32, Duration) -> Option<Duration>,
    ) -> Result<Txn> {
        Txn::pipelined(&self.config, self.pool.clone(), retry).await
    }

    /// Starts a new transaction on the configured database with the provided options.
    ///
    /// Transactions will not be automatically retried on any failure.
    pub async fn start_txn_with_config(&self, config: TransactionConfig) -> Result<Txn> {
        self.impl_start_txn_on(
            self.config.db.clone(),
            Operation::Write,
            self.config.imp_user.clone(),
            &[],
            Some(self.config.fetch_size),
            config,
        )
        .await
    }

    /// Starts a new transaction on the configured database specifying the desired operation.
    /// All queries that needs to be run/executed within the transaction
    /// should be executed using either [`Txn::run`] or [`Txn::execute`]
    ///
    /// Transactions will not be automatically retried on any failure.
    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    pub async fn start_txn_as(
        &self,
        operation: Operation,
        bookmarks: Option<Vec<String>>,
    ) -> Result<Txn> {
        self.start_txn_as_with_config(operation, bookmarks, TransactionConfig::default())
            .await
    }

    /// Starts a new transaction on the configured database with the desired operation,
    /// bookmarks, and transaction options.
    ///
    /// Transactions will not be automatically retried on any failure.
    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    pub async fn start_txn_as_with_config(
        &self,
        operation: Operation,
        bookmarks: Option<Vec<String>>,
        config: TransactionConfig,
    ) -> Result<Txn> {
        self.impl_start_txn_on(
            self.config.db.clone(),
            operation,
            self.config.imp_user.clone(),
            bookmarks.as_deref().unwrap_or_default(),
            Some(self.config.fetch_size),
            config,
        )
        .await
    }

    /// Starts a new transaction on the provided database.
    /// All queries that needs to be run/executed within the transaction
    /// should be executed using either [`Txn::run`] or [`Txn::execute`]
    ///
    /// Transactions will not be automatically retried on any failure.
    pub async fn start_txn_on(&self, db: impl Into<Database>) -> Result<Txn> {
        self.start_txn_on_with_config(db, TransactionConfig::default())
            .await
    }

    /// Starts a new transaction on the provided database with the provided options.
    ///
    /// Transactions will not be automatically retried on any failure.
    pub async fn start_txn_on_with_config(
        &self,
        db: impl Into<Database>,
        config: TransactionConfig,
    ) -> Result<Txn> {
        self.impl_start_txn_on(
            Some(db.into()),
            Operation::Write,
            self.config.imp_user.clone(),
            &[],
            Some(self.config.fetch_size),
            config,
        )
        .await
    }

    pub(crate) async fn impl_start_txn_on(
        &self,
        db: Option<Database>,
        operation: Operation,
        imp_user: Option<ImpersonateUser>,
        bookmarks: &[String],
        fetch_size: Option<usize>,
        config: TransactionConfig,
    ) -> Result<Txn> {
        let connection = self
            .pool
            .get(Some(operation), db.clone(), imp_user.clone(), bookmarks)
            .await?;
        Txn::new(
            db,
            fetch_size.unwrap_or(self.config.fetch_size),
            connection,
            operation,
            imp_user,
            bookmarks,
            config,
        )
        .await
    }

    /// Runs a query on the configured database using a connection from the connection pool,
    /// It doesn't return any [`DetachedRowStream`] as the `run` abstraction discards any stream.
    ///
    /// This operation retires the query on certain failures.
    /// All errors with the `Transient` error class as well as a few other error classes are considered retryable.
    /// This includes errors during a leader election or when the transaction resources on the server (memory, handles, ...) are exhausted.
    /// So is any failure to get a connection, because nothing was sent yet.
    /// Retries happen with an exponential backoff for up to 60s, after which the query fails with the last error as it would without any retry.
    ///
    /// Use [`Graph::run`] for cases where you just want a write operation
    ///
    /// use [`Graph::execute`] when you are interested in the result stream
    pub async fn run(&self, q: impl Into<Query>) -> Result<RunResult> {
        self.impl_run_on(
            self.config.db.clone(),
            self.config.imp_user.clone(),
            &[],
            Some(self.config.fetch_size),
            q.into(),
        )
        .await
    }

    /// Runs a query on the provided database using a connection from the connection pool.
    /// It doesn't return any [`DetachedRowStream`] as the `run` abstraction discards any stream.
    ///
    /// This operation retires the query on certain failures.
    /// All errors with the `Transient` error class as well as a few other error classes are considered retryable.
    /// This includes errors during a leader election or when the transaction resources on the server (memory, handles, ...) are exhausted.
    /// So is any failure to get a connection, because nothing was sent yet.
    /// Retries happen with an exponential backoff for up to 60s, after which the query fails with the last error as it would without any retry.
    ///
    /// Use [`Graph::run`] for cases where you just want a write operation
    ///
    /// use [`Graph::execute`] when you are interested in the result stream
    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    pub async fn run_on(
        &self,
        db: impl Into<Database>,
        q: impl Into<Query>,
    ) -> Result<ResultSummary> {
        self.impl_run_on(
            Some(db.into()),
            self.config.imp_user.clone(),
            &[],
            Some(self.config.fetch_size),
            q.into(),
        )
        .await
    }

    #[cfg(not(feature = "unstable-bolt-protocol-impl-v2"))]
    pub async fn run_on(&self, db: impl Into<Database>, q: impl Into<Query>) -> Result<()> {
        self.impl_run_on(
            Some(db.into()),
            self.config.imp_user.clone(),
            &[],
            Some(self.config.fetch_size),
            q.into(),
        )
        .await
    }

    #[allow(unused_variables)]
    pub(crate) async fn impl_run_on(
        &self,
        db: Option<Database>,
        imp_user: Option<ImpersonateUser>,
        bookmarks: &[String],
        fetch_size: Option<usize>,
        query: Query,
    ) -> Result<RunResult> {
        let query = query.into_retryable(
            db,
            imp_user,
            Operation::Write,
            &self.pool,
            fetch_size.or(Some(self.config.fetch_size)),
            bookmarks,
        );

        let started = Instant::now();
        let (query, result) = RetryableQuery::retry_run
            .retry(self.pool.backoff())
            .sleep(tokio::time::sleep)
            .context(query)
            .when(|e| e.is_retried(started.elapsed() >= RETRY_FOR))
            .notify(Self::log_retry)
            .await;

        match result {
            Ok(result) => Ok(result),
            Err(e) => Err(e.into_inner()),
        }
    }

    /// Executes a READ|WRITE query on the configured database and returns a [`DetachedRowStream`]
    ///
    /// This operation retires the query on certain failures.
    /// All errors with the `Transient` error class as well as a few other error classes are considered retryable.
    /// This includes errors during a leader election or when the transaction resources on the server (memory, handles, ...) are exhausted.
    /// So is any failure to get a connection, because nothing was sent yet.
    /// Retries happen with an exponential backoff for up to 60s, after which the query fails with the last error as it would without any retry.
    pub async fn execute(&self, q: impl Into<Query>) -> Result<DetachedRowStream> {
        self.impl_execute_on(
            Operation::Write,
            self.config.db.clone(),
            self.config.imp_user.clone(),
            &[],
            Some(self.config.fetch_size),
            q.into(),
        )
        .await
    }

    /// Executes a query READ on the configured database and returns a [`DetachedRowStream`]
    ///
    /// This operation retires the query on certain failures.
    /// All errors with the `Transient` error class as well as a few other error classes are considered retryable.
    /// This includes errors during a leader election or when the transaction resources on the server (memory, handles, ...) are exhausted.
    /// So is any failure to get a connection, because nothing was sent yet.
    /// Retries happen with an exponential backoff for up to 60s, after which the query fails with the last error as it would without any retry.
    pub async fn execute_read(&self, q: impl Into<Query>) -> Result<DetachedRowStream> {
        self.impl_execute_on(
            Operation::Read,
            self.config.db.clone(),
            self.config.imp_user.clone(),
            &[],
            Some(self.config.fetch_size),
            q.into(),
        )
        .await
    }

    /// Executes a query on the provided database and returns a [`DetachedRowStream`]
    ///
    /// This operation retires the query on certain failures.
    /// All errors with the `Transient` error class as well as a few other error classes are considered retryable.
    /// This includes errors during a leader election or when the transaction resources on the server (memory, handles, ...) are exhausted.
    /// So is any failure to get a connection, because nothing was sent yet.
    /// Retries happen with an exponential backoff for up to 60s, after which the query fails with the last error as it would without any retry.
    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    pub async fn execute_on(
        &self,
        operation: Operation,
        db: impl Into<Database>,
        q: impl Into<Query>,
    ) -> Result<DetachedRowStream> {
        self.impl_execute_on(
            operation,
            Some(db.into()),
            self.config.imp_user.clone(),
            &[],
            Some(self.config.fetch_size),
            q.into(),
        )
        .await
    }

    /// Executes a query on the provided database and returns a [`DetachedRowStream`]
    ///
    /// This operation retires the query on certain failures.
    /// All errors with the `Transient` error class as well as a few other error classes are considered retryable.
    /// This includes errors during a leader election or when the transaction resources on the server (memory, handles, ...) are exhausted.
    #[cfg(not(feature = "unstable-bolt-protocol-impl-v2"))]
    pub async fn execute_on(
        &self,
        db: impl Into<Database>,
        q: impl Into<Query>,
    ) -> Result<DetachedRowStream> {
        self.impl_execute_on(
            Operation::Write,
            Some(db.into()),
            self.config.imp_user.clone(),
            &[],
            Some(self.config.fetch_size),
            q.into(),
        )
        .await
    }

    #[allow(unused_variables)]
    pub(crate) async fn impl_execute_on(
        &self,
        operation: Operation,
        db: Option<Database>,
        imp_user: Option<ImpersonateUser>,
        bookmarks: &[String],
        fetch_size: Option<usize>,
        query: Query,
    ) -> Result<DetachedRowStream> {
        let query = query.into_retryable(
            db,
            imp_user,
            operation,
            &self.pool,
            fetch_size.or(Some(self.config.fetch_size)),
            bookmarks,
        );

        let started = Instant::now();
        let (query, result) = RetryableQuery::retry_execute
            .retry(self.pool.backoff())
            .sleep(tokio::time::sleep)
            .context(query)
            .when(|e| e.is_retried(started.elapsed() >= RETRY_FOR))
            .notify(Self::log_retry)
            .await;

        result.map_err(Retry::into_inner)
    }

    fn log_retry(e: &Retry<crate::Error>, delay: Duration) {
        let level = match delay.as_millis() {
            0..=499 => log::Level::Debug,
            500..=4999 => log::Level::Info,
            _ => log::Level::Warn,
        };
        log::log!(level, "Retrying query in {delay:?} due to error: {e}");
    }

    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    /// Creates a new session with the given configuration.
    /// A session is a wrapper around the graph instance. It will keep references
    /// to the impersonated user, to the default database and to the bookmarks.
    pub fn with_session(&self, config: Option<SessionConfig>) -> Session {
        Session::new(config.unwrap_or_default(), Arc::new(self.clone()))
    }

    #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
    /// Returns the default database for the given user (if present).
    /// The database will be cached by the session.
    pub async fn get_default_db(
        &self,
        imp_user: Option<ImpersonateUser>,
        bookmarks: &[String],
    ) -> Result<Option<Database>, Error> {
        match &self.pool {
            #[cfg(feature = "unstable-bolt-protocol-impl-v2")]
            ConnectionPoolManager::Routed(routed) => {
                routed.get_default_db(imp_user.clone(), bookmarks).await
            }
            ConnectionPoolManager::Direct(_) => self
                .config
                .db
                .clone()
                .map_or(Ok(Some("".into())), |db| Ok(Some(db))),
        }
    }
}

const _: () = {
    const fn assert_send_sync<T: ?Sized + Send + Sync>() {}
    assert_send_sync::<Graph>();
};
