use crate::{PostgresConnection, open};
use sql_core::{BooleanMode, BoxFuture, ConnectionManager, Error, Result};
use std::io;
use std::sync::Arc;
use tokio_postgres::tls::{MakeTlsConnect, TlsConnect};
use tokio_postgres::{Client, NoTls, Socket};

/// A pool of PostgreSQL connections. `pool.get().await` yields an
/// [`Executor`](sql_core::Executor).
///
/// ```ignore
/// let pool = PostgresPool::builder(PostgresManager::new("host=localhost user=postgres"))
///     .max_size(16)
///     .build()?;
/// let mut conn = pool.get().await?;
/// conn.update("delete from t").execute().await?;
/// ```
pub type PostgresPool = sql_core::Pool<PostgresManager>;

type Connector = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Client>> + Send + Sync>;

/// Erases the TLS implementation so that [`PostgresManager`] stays a concrete type.
fn connector<T>(tls: T) -> Connector
where
    T: MakeTlsConnect<Socket> + Clone + Send + Sync + 'static,
    T::Stream: Send + 'static,
    T::TlsConnect: Send,
    <T::TlsConnect as TlsConnect<Socket>>::Future: Send,
{
    Arc::new(move |config: String| {
        let tls = tls.clone();
        Box::pin(async move { open(&config, tls).await })
    })
}

/// Opens and checks the [`PostgresConnection`]s of a [`PostgresPool`].
pub struct PostgresManager {
    config: String,
    boolean_mode: BooleanMode,
    statement_cache_capacity: usize,
    connector: Connector,
}

impl PostgresManager {
    /// Connects without TLS unless [`with_tls`](Self::with_tls) is used.
    pub fn new(config: impl Into<String>) -> Self {
        Self {
            config: config.into(),
            boolean_mode: BooleanMode::Native,
            statement_cache_capacity: crate::cache::DEFAULT_CAPACITY,
            connector: connector(NoTls),
        }
    }

    /// Uses `tls` for every connection, e.g. a `MakeTlsConnector` from
    /// `postgres-native-tls` or `tokio-postgres-rustls`. Add `sslmode=require` to the
    /// config so a server without TLS is refused.
    pub fn with_tls<T>(mut self, tls: T) -> Self
    where
        T: MakeTlsConnect<Socket> + Clone + Send + Sync + 'static,
        T::Stream: Send + 'static,
        T::TlsConnect: Send,
        <T::TlsConnect as TlsConnect<Socket>>::Future: Send,
    {
        self.connector = connector(tls);
        self
    }

    pub fn with_boolean_mode(mut self, boolean_mode: BooleanMode) -> Self {
        self.boolean_mode = boolean_mode;
        self
    }

    /// Sets the prepared statement cache size of every connection; see
    /// [`PostgresConnection::with_statement_cache_capacity`]. 0 turns it off.
    pub fn with_statement_cache_capacity(mut self, capacity: usize) -> Self {
        self.statement_cache_capacity = capacity;
        self
    }
}

impl ConnectionManager for PostgresManager {
    type Connection = PostgresConnection;

    async fn connect(&self) -> Result<PostgresConnection> {
        let client = (self.connector)(self.config.clone()).await?;
        Ok(PostgresConnection::new(client)
            .with_boolean_mode(self.boolean_mode)
            .with_statement_cache_capacity(self.statement_cache_capacity))
    }

    async fn check(&self, conn: &mut PostgresConnection) -> Result<()> {
        if self.is_closed(conn) {
            return Err(Error::driver(io::Error::from(io::ErrorKind::NotConnected)));
        }
        // The client only notices a dead socket when it reads or writes it.
        conn.client
            .simple_query("")
            .await
            .map(drop)
            .map_err(crate::error::db_error)
    }

    fn is_closed(&self, conn: &mut PostgresConnection) -> bool {
        conn.client.is_closed()
    }
}
