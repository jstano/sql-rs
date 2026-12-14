use crate::SqlServerConnection;
use sql_core::{BooleanMode, ConnectionManager, Executor, Result};

/// A pool of SQL Server connections. `pool.get().await` yields an
/// [`Executor`](sql_core::Executor).
pub type SqlServerPool = sql_core::Pool<SqlServerManager>;

/// Opens and checks the [`SqlServerConnection`]s of a [`SqlServerPool`]. TLS is set
/// through the connection string (`Encrypt`, `TrustServerCertificate`).
pub struct SqlServerManager {
    ado_string: String,
    boolean_mode: BooleanMode,
    unicode_strings: bool,
}

impl SqlServerManager {
    /// `ado_string` is an ADO.NET connection string.
    pub fn new(ado_string: impl Into<String>) -> Self {
        Self {
            ado_string: ado_string.into(),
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
}

impl ConnectionManager for SqlServerManager {
    type Connection = SqlServerConnection;

    async fn connect(&self) -> Result<SqlServerConnection> {
        Ok(SqlServerConnection::connect(&self.ado_string)
            .await?
            .with_boolean_mode(self.boolean_mode)
            .with_unicode_strings(self.unicode_strings))
    }

    async fn check(&self, conn: &mut SqlServerConnection) -> Result<()> {
        // tiberius cannot tell whether the socket is still alive, so probe it.
        conn.batch("SELECT 1").await
    }
}
