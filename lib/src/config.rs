use crate::auth::{ClientCertificate, ConnectionTLSConfig, MutualTLS};
use crate::errors::{Error, Result};
#[cfg(feature = "unstable-bolt-protocol-impl-v2")]
use serde::{Deserialize, Deserializer, Serialize};
use std::path::Path;
use std::{ops::Deref, sync::Arc, time::Duration};

const DEFAULT_FETCH_SIZE: usize = 200;
const DEFAULT_MAX_CONNECTIONS: usize = 16;
const DEFAULT_CONNECTION_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_TCP_KEEPALIVE: Option<Duration> = Some(Duration::from_secs(60));
pub(crate) const DEFAULT_LIVENESS_CHECK_TIMEOUT: Option<Duration> = Some(Duration::ZERO);

/// Newtype for the name of the database.
/// Stores the name as an `Arc<str>` to avoid cloning the name around.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Database(Arc<str>);

#[cfg(feature = "unstable-bolt-protocol-impl-v2")]
impl Serialize for Database {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        (*self.0).serialize(serializer)
    }
}

#[cfg(feature = "unstable-bolt-protocol-impl-v2")]
impl<'de> Deserialize<'de> for Database {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        Ok(Database::from(s))
    }
}

impl From<&str> for Database {
    fn from(s: &str) -> Self {
        Database(s.into())
    }
}

impl From<String> for Database {
    fn from(s: String) -> Self {
        Database(s.into())
    }
}

impl AsRef<str> for Database {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Deref for Database {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Newtype for the name of the ipersonated user.
/// Stores the name as an `Arc<str>` to avoid cloning the name around.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImpersonateUser(Arc<str>);

#[cfg(feature = "unstable-bolt-protocol-impl-v2")]
impl Serialize for ImpersonateUser {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        (*self.0).serialize(serializer)
    }
}

#[cfg(feature = "unstable-bolt-protocol-impl-v2")]
impl<'de> Deserialize<'de> for ImpersonateUser {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        Ok(ImpersonateUser::from(s))
    }
}

impl From<&str> for ImpersonateUser {
    fn from(s: &str) -> Self {
        ImpersonateUser(s.into())
    }
}

impl From<String> for ImpersonateUser {
    fn from(s: String) -> Self {
        ImpersonateUser(s.into())
    }
}

impl AsRef<str> for ImpersonateUser {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Deref for ImpersonateUser {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// The configuration that is used once a connection is alive.
#[derive(Debug, Clone)]
pub struct LiveConfig {
    pub(crate) db: Option<Database>,
    pub(crate) fetch_size: usize,
    pub(crate) imp_user: Option<ImpersonateUser>,
}

/// The configuration used to connect to the database, see [`crate::Graph::connect`].
#[derive(Debug, Clone)]
pub struct Config {
    pub(crate) uri: String,
    pub(crate) user: String,
    pub(crate) password: String,
    pub(crate) max_connections: usize,
    pub(crate) db: Option<Database>,
    pub(crate) fetch_size: usize,
    pub(crate) imp_user: Option<ImpersonateUser>,
    pub(crate) tls_config: ConnectionTLSConfig,
    /// Timeout for establishing a new connection: TCP, TLS, the version negotiation and the login.
    pub(crate) connection_timeout: Duration,
    /// Timeout for each send and read of an established connection.
    pub(crate) response_timeout: Option<Duration>,
    /// How long to wait for a pooled connection, a standalone BEGIN or a ROLLBACK.
    pub(crate) acquire_timeout: Option<Duration>,
    /// TCP keepalive interval. If `Some`, TCP keepalive is enabled on the socket.
    pub(crate) tcp_keepalive: Option<Duration>,
    /// Maximum idle time for a connection in the pool before it is discarded.
    pub(crate) idle_timeout: Option<Duration>,
    /// Maximum lifetime of a connection in the pool before it is discarded.
    pub(crate) max_lifetime: Option<Duration>,
    /// How long a clean connection may go unused before it is reset when taken from the pool.
    pub(crate) liveness_check_timeout: Option<Duration>,
}

impl Config {
    pub(crate) fn into_live_config(self) -> LiveConfig {
        LiveConfig {
            db: self.db,
            fetch_size: self.fetch_size,
            imp_user: self.imp_user,
        }
    }
}

/// A builder to override default configurations and build the [`Config`].
pub struct ConfigBuilder {
    uri: Option<String>,
    user: Option<String>,
    password: Option<String>,
    db: Option<Database>,
    fetch_size: usize,
    max_connections: usize,
    imp_user: Option<ImpersonateUser>,
    tls_config: ConnectionTLSConfig,
    connection_timeout: Duration,
    response_timeout: Option<Duration>,
    acquire_timeout: Option<Duration>,
    tcp_keepalive: Option<Duration>,
    idle_timeout: Option<Duration>,
    max_lifetime: Option<Duration>,
    liveness_check_timeout: Option<Duration>,
}

impl ConfigBuilder {
    /// Creates a new `ConfigBuilder` with default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// The uri of the Neo4j server, e.g. "127.0.0.1:7687".
    pub fn uri(mut self, uri: impl Into<String>) -> Self {
        self.uri = Some(uri.into());
        self
    }

    /// The username for authenticating with the Neo4j server.
    pub fn user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }

    /// The password for authenticating with the Neo4j server.
    pub fn password(mut self, password: impl Into<String>) -> Self {
        self.password = Some(password.into());
        self
    }

    /// The name of the database to connect to.
    ///
    /// Defaults to the server configured default database if not set.
    /// The database can also be specified on a per-query level, which will
    /// override this value.
    pub fn db(mut self, db: impl Into<Database>) -> Self {
        self.db = Some(db.into());
        self
    }

    /// `fetch_size` indicates the number of rows to fetch from server in one request.
    /// It is recommended to use a large `fetch_size` if you are working with large data sets.
    ///
    /// Defaults to 200 if not set.
    pub fn fetch_size(mut self, fetch_size: usize) -> Self {
        self.fetch_size = fetch_size;
        self
    }

    /// The maximum number of connections in the connection pool.
    ///
    /// Defaults to 16 if not set.
    pub fn max_connections(mut self, max_connections: usize) -> Self {
        self.max_connections = max_connections;
        self
    }

    /// A CA certificate to use to validate the server's certificate.
    ///
    /// This is required if the server's certificate is not signed by a known CA.
    pub fn with_client_certificate(mut self, client_cert: impl AsRef<Path>) -> Self {
        self.tls_config =
            ConnectionTLSConfig::ClientCACertificate(ClientCertificate::new(client_cert));
        self
    }

    //Used for bidirectional authentication
    pub fn with_mutual_tls_validation(
        mut self,
        client_cert: Option<impl AsRef<Path>>,
        ssl_cert: impl AsRef<Path>,
        ssl_key: impl AsRef<Path>,
    ) -> Self {
        self.tls_config =
            ConnectionTLSConfig::MutualTLS(MutualTLS::new(client_cert, ssl_cert, ssl_key));
        self
    }

    /// Skip SSL validation. This is not recommended for production use.
    /// This is true by default when connecting to the server using `neo4j+ssc` or 'bolt+ssc' schemes.
    pub fn skip_ssl_validation(mut self) -> Self {
        self.tls_config = ConnectionTLSConfig::NoSSLValidation;
        self
    }

    /// Set a user to impersonate when executing queries
    pub fn with_impersonate_user(mut self, imp_user: impl Into<ImpersonateUser>) -> Self {
        self.imp_user = Some(imp_user.into());
        self
    }

    /// The timeout for establishing a new connection: TCP, TLS, the version negotiation and the login.
    ///
    /// Defaults to 30 seconds if not set.
    pub fn connection_timeout(mut self, timeout: Duration) -> Self {
        self.connection_timeout = timeout;
        self
    }

    /// The timeout for each send and read of an established connection, including a BEGIN
    /// pipelined with RUN. Set it above the server's limit on a query.
    ///
    /// Defaults to the connection timeout if not set.
    pub fn response_timeout(mut self, timeout: Duration) -> Self {
        self.response_timeout = Some(timeout);
        self
    }

    /// How long one wait for a connection lasts when every one of the pool is in use, and how long a
    /// standalone BEGIN and ROLLBACK may take. A timeout is an error, which `Graph::run` and `Graph::execute`
    /// retry like any failure to connect.
    ///
    /// If unset, pool waits have no limit and standalone BEGIN and ROLLBACK use the connection timeout.
    pub fn acquire_timeout(mut self, timeout: Duration) -> Self {
        self.acquire_timeout = Some(timeout);
        self
    }

    /// The TCP keepalive interval. Set to `Some(duration)` to enable TCP keepalive
    /// on the underlying socket, or `None` to disable it.
    ///
    /// Defaults to `Some(60 seconds)` if not set.
    pub fn tcp_keepalive(mut self, interval: impl Into<Option<Duration>>) -> Self {
        self.tcp_keepalive = interval.into();
        self
    }

    /// The maximum idle time for a connection in the pool before it is discarded.
    ///
    /// Defaults to `None` (no idle timeout) if not set.
    pub fn idle_timeout(mut self, timeout: impl Into<Option<Duration>>) -> Self {
        self.idle_timeout = timeout.into();
        self
    }

    /// The maximum lifetime of a connection in the pool before it is discarded.
    ///
    /// Defaults to `None` (no maximum lifetime) if not set.
    pub fn max_lifetime(mut self, lifetime: impl Into<Option<Duration>>) -> Self {
        self.max_lifetime = lifetime.into();
        self
    }

    /// How long after a pooled connection last received an answer it is checked again
    /// before it is handed out.
    ///
    /// A connection taken from the pool is reset or replaced first when the server may not
    /// be ready for a new request: its last request failed or was ignored, it was returned
    /// with replies still in flight, or it was returned while the server still held part of
    /// a result. Replies still in flight are received before the reset, and a connection
    /// whose replies cannot be received is replaced. A connection is also reset or replaced
    /// when the last answer on it was received at least this long ago: the reset checks that
    /// the connection is still live, and a connection that fails the check is replaced.
    /// Other connections are handed out without this round trip. With `None`, a connection
    /// is never reset just because it was unused.
    ///
    /// A connection handed out unchecked may have been closed by the server or the network
    /// since its last answer. The next query on it then fails with a connection error, and
    /// is not sent again on another connection.
    ///
    /// Defaults to `Some(Duration::ZERO)` if not set: every pooled connection is reset or
    /// replaced before it is reused, as before.
    pub fn liveness_check_timeout(mut self, timeout: impl Into<Option<Duration>>) -> Self {
        self.liveness_check_timeout = timeout.into();
        self
    }

    pub fn build(self) -> Result<Config> {
        if let (Some(uri), Some(user), Some(password)) = (self.uri, self.user, self.password) {
            Ok(Config {
                uri,
                user,
                password,
                fetch_size: self.fetch_size,
                max_connections: self.max_connections,
                db: self.db,
                imp_user: self.imp_user,
                tls_config: self.tls_config,
                connection_timeout: self.connection_timeout,
                response_timeout: self.response_timeout,
                acquire_timeout: self.acquire_timeout,
                tcp_keepalive: self.tcp_keepalive,
                idle_timeout: self.idle_timeout,
                max_lifetime: self.max_lifetime,
                liveness_check_timeout: self.liveness_check_timeout,
            })
        } else {
            Err(Error::InvalidConfig)
        }
    }
}

impl Default for ConfigBuilder {
    fn default() -> Self {
        ConfigBuilder {
            uri: None,
            user: None,
            password: None,
            db: None,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            imp_user: None,
            fetch_size: DEFAULT_FETCH_SIZE,
            tls_config: ConnectionTLSConfig::None,
            connection_timeout: DEFAULT_CONNECTION_TIMEOUT,
            response_timeout: None,
            acquire_timeout: None,
            tcp_keepalive: DEFAULT_TCP_KEEPALIVE,
            idle_timeout: None,
            max_lifetime: None,
            liveness_check_timeout: DEFAULT_LIVENESS_CHECK_TIMEOUT,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_build_config() {
        let config = ConfigBuilder::default()
            .uri("127.0.0.1:7687")
            .user("some_user")
            .password("some_password")
            .db("some_db")
            .fetch_size(10)
            .max_connections(5)
            .build()
            .unwrap();
        assert_eq!(config.uri, "127.0.0.1:7687");
        assert_eq!(config.user, "some_user");
        assert_eq!(config.password, "some_password");
        assert_eq!(config.db.as_deref(), Some("some_db"));
        assert_eq!(config.fetch_size, 10);
        assert_eq!(config.max_connections, 5);
        assert_eq!(config.tls_config, ConnectionTLSConfig::None);
    }

    #[test]
    fn should_build_with_defaults() {
        let config = ConfigBuilder::default()
            .uri("127.0.0.1:7687")
            .user("some_user")
            .password("some_password")
            .build()
            .unwrap();
        assert_eq!(config.uri, "127.0.0.1:7687");
        assert_eq!(config.user, "some_user");
        assert_eq!(config.password, "some_password");
        assert_eq!(config.db, None);
        assert_eq!(config.fetch_size, 200);
        assert_eq!(config.max_connections, 16);
        assert_eq!(config.tls_config, ConnectionTLSConfig::None);
    }

    #[test]
    fn should_build_with_tls_config() {
        let config = ConfigBuilder::default()
            .uri("127.0.0.1:7687")
            .user("some_user")
            .password("some_password")
            .skip_ssl_validation()
            .build()
            .unwrap();
        assert_eq!(config.uri, "127.0.0.1:7687");
        assert_eq!(config.user, "some_user");
        assert_eq!(config.password, "some_password");
        assert_eq!(config.db, None);
        assert_eq!(config.fetch_size, 200);
        assert_eq!(config.max_connections, 16);
        assert_eq!(config.tls_config, ConnectionTLSConfig::NoSSLValidation);
    }

    #[test]
    fn should_build_with_timeout_defaults() {
        let config = ConfigBuilder::default()
            .uri("127.0.0.1:7687")
            .user("some_user")
            .password("some_password")
            .build()
            .unwrap();
        assert_eq!(config.connection_timeout, Duration::from_secs(30));
        assert_eq!(config.tcp_keepalive, Some(Duration::from_secs(60)));
        assert_eq!(config.idle_timeout, None);
        assert_eq!(config.max_lifetime, None);
        assert_eq!(config.liveness_check_timeout, Some(Duration::ZERO));
    }

    #[test]
    fn should_build_with_custom_timeouts() {
        let config = ConfigBuilder::default()
            .uri("127.0.0.1:7687")
            .user("some_user")
            .password("some_password")
            .connection_timeout(Duration::from_secs(10))
            .tcp_keepalive(Some(Duration::from_secs(120)))
            .idle_timeout(Some(Duration::from_secs(300)))
            .max_lifetime(Some(Duration::from_secs(3600)))
            .liveness_check_timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        assert_eq!(config.connection_timeout, Duration::from_secs(10));
        assert_eq!(config.tcp_keepalive, Some(Duration::from_secs(120)));
        assert_eq!(config.idle_timeout, Some(Duration::from_secs(300)));
        assert_eq!(config.max_lifetime, Some(Duration::from_secs(3600)));
        assert_eq!(config.liveness_check_timeout, Some(Duration::from_secs(10)));
    }

    #[test]
    fn should_disable_tcp_keepalive() {
        let config = ConfigBuilder::default()
            .uri("127.0.0.1:7687")
            .user("some_user")
            .password("some_password")
            .tcp_keepalive(None)
            .build()
            .unwrap();
        assert_eq!(config.tcp_keepalive, None);
    }

    #[test]
    fn should_set_idle_and_max_lifetime() {
        let config = ConfigBuilder::default()
            .uri("127.0.0.1:7687")
            .user("some_user")
            .password("some_password")
            .idle_timeout(Some(Duration::from_secs(600)))
            .max_lifetime(Some(Duration::from_secs(1800)))
            .build()
            .unwrap();
        assert_eq!(config.idle_timeout, Some(Duration::from_secs(600)));
        assert_eq!(config.max_lifetime, Some(Duration::from_secs(1800)));
    }

    #[test]
    fn should_reject_invalid_config() {
        assert!(
            ConfigBuilder::default()
                .user("some_user")
                .password("some_password")
                .build()
                .is_err()
        );

        assert!(
            ConfigBuilder::default()
                .uri("127.0.0.1:7687")
                .password("some_password")
                .build()
                .is_err()
        );

        assert!(
            ConfigBuilder::default()
                .uri("127.0.0.1:7687")
                .user("some_user")
                .build()
                .is_err()
        );
    }
}
