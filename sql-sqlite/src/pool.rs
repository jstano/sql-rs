use crate::SqliteConnection;
use sql_core::{BooleanMode, ConnectionManager, Executor, Result};
use std::path::PathBuf;

/// A pool of SQLite connections. `pool.get().await` yields an
/// [`Executor`](sql_core::Executor).
///
/// Use a database file: every connection to `":memory:"` gets a separate, empty
/// database.
pub type SqlitePool = sql_core::Pool<SqliteManager>;

/// Opens and checks the [`SqliteConnection`]s of a [`SqlitePool`].
pub struct SqliteManager {
    path: PathBuf,
    boolean_mode: BooleanMode,
}

impl SqliteManager {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            boolean_mode: BooleanMode::Native,
        }
    }

    pub fn with_boolean_mode(mut self, boolean_mode: BooleanMode) -> Self {
        self.boolean_mode = boolean_mode;
        self
    }
}

impl ConnectionManager for SqliteManager {
    type Connection = SqliteConnection;

    async fn connect(&self) -> Result<SqliteConnection> {
        Ok(SqliteConnection::connect(&self.path)
            .await?
            .with_boolean_mode(self.boolean_mode))
    }

    async fn check(&self, conn: &mut SqliteConnection) -> Result<()> {
        conn.batch("SELECT 1").await
    }

    fn is_closed(&self, conn: &mut SqliteConnection) -> bool {
        conn.is_closed()
    }
}
