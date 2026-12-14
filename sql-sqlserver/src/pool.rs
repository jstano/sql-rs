use crate::SqlServerConnection;
use sql_core::{BooleanMode, ConnectionManager, Error, Executor, Result};
use std::pin::Pin;
use std::sync::Arc;
use tiberius::{AuthMethod, Config};

/// A pool of SQL Server connections. `pool.get().await` yields an
/// [`Executor`](sql_core::Executor).
pub type SqlServerPool = sql_core::Pool<SqlServerManager>;

type TokenFuture = Pin<Box<dyn Future<Output = Result<String>> + Send>>;
type TokenProvider = Arc<dyn Fn() -> TokenFuture + Send + Sync>;

enum Source {
    Ado(String),
    Config(Box<Config>),
}

/// Opens and checks the [`SqlServerConnection`]s of a [`SqlServerPool`]. TLS is set
/// through the connection string (`Encrypt`, `TrustServerCertificate`) or the
/// `Config`.
pub struct SqlServerManager {
    source: Source,
    token_provider: Option<TokenProvider>,
    boolean_mode: BooleanMode,
    unicode_strings: bool,
}

impl SqlServerManager {
    /// `ado_string` is an ADO.NET connection string. It is parsed for every new
    /// connection, so a malformed one fails at connect time.
    pub fn new(ado_string: impl Into<String>) -> Self {
        Self::with_source(Source::Ado(ado_string.into()))
    }

    /// Takes a ready tiberius [`Config`] (named instance, Windows or Azure AD
    /// authentication, TLS settings, ...). Every connection starts from a clone.
    pub fn from_config(config: Config) -> Self {
        Self::with_source(Source::Config(Box::new(config)))
    }

    fn with_source(source: Source) -> Self {
        Self {
            source,
            token_provider: None,
            boolean_mode: BooleanMode::Native,
            unicode_strings: true,
        }
    }

    pub fn with_boolean_mode(mut self, boolean_mode: BooleanMode) -> Self {
        self.boolean_mode = boolean_mode;
        self
    }

    /// See [`SqlServerConnection::with_unicode_strings`]. `false` binds string
    /// parameters as `varchar`.
    pub fn with_unicode_strings(mut self, unicode_strings: bool) -> Self {
        self.unicode_strings = unicode_strings;
        self
    }

    /// Authenticates with an Azure AD (Entra ID) access token. `provider` is
    /// called for every new connection, so a pool always connects with a fresh token
    /// (they last about an hour); it replaces any authentication in the connection
    /// string or `Config`. The caller supplies the token, for example from the Azure
    /// SDK or a managed identity endpoint. An error from it fails that connection.
    pub fn with_aad_token_provider<F, Fut>(mut self, provider: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<String>> + Send + 'static,
    {
        self.token_provider = Some(Arc::new(move || Box::pin(provider())));
        self
    }

    /// The config for one new connection.
    async fn connection_config(&self) -> Result<Config> {
        let mut config = match &self.source {
            Source::Ado(ado) => Config::from_ado_string(ado).map_err(Error::driver)?,
            Source::Config(config) => (**config).clone(),
        };
        if let Some(provider) = &self.token_provider {
            config.authentication(AuthMethod::aad_token(provider().await?));
        }
        Ok(config)
    }
}

impl ConnectionManager for SqlServerManager {
    type Connection = SqlServerConnection;

    async fn connect(&self) -> Result<SqlServerConnection> {
        let config = self.connection_config().await?;
        Ok(SqlServerConnection::connect_with(config)
            .await?
            .with_boolean_mode(self.boolean_mode)
            .with_unicode_strings(self.unicode_strings))
    }

    async fn check(&self, conn: &mut SqlServerConnection) -> Result<()> {
        // tiberius cannot tell whether the socket is still alive, so probe it.
        conn.batch("SELECT 1").await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn from_config_clones_the_config_for_each_connection() {
        let mut config = Config::new();
        config.host("db.example");
        config.port(1500);
        config.authentication(AuthMethod::sql_server("u", "p"));
        let manager = SqlServerManager::from_config(config);
        for _ in 0..2 {
            assert_eq!(
                manager.connection_config().await.unwrap().get_addr(),
                "db.example:1500"
            );
        }
    }

    #[tokio::test]
    async fn ado_string_is_still_supported() {
        let manager = SqlServerManager::new("Server=tcp:h.example,1444;User Id=u;Password=p");
        let config = manager.connection_config().await.unwrap();
        assert_eq!(config.get_addr(), "h.example:1444");
    }

    #[tokio::test]
    async fn token_provider_runs_for_every_connection_config() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let manager =
            SqlServerManager::from_config(Config::new()).with_aad_token_provider(move || {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                async move { Ok(format!("token-{n}")) }
            });
        for _ in 0..3 {
            let config = manager.connection_config().await.unwrap();
            assert!(format!("{config:?}").contains("AADToken"));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn token_provider_error_fails_the_connection() {
        let manager =
            SqlServerManager::from_config(Config::new()).with_aad_token_provider(|| async {
                Err(Error::driver(std::io::Error::other("no token")))
            });
        assert!(manager.connection_config().await.is_err());
        assert!(manager.connect().await.is_err());
    }
}
