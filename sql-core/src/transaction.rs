use crate::trace;
use crate::{BooleanMode, Dialect, Executor, Result, RowStream, Value};
use std::future::Future;

/// The isolation level of a transaction, set with
/// [`TransactionOptions::isolation_level`].
///
/// SQLite is always serializable, so there the level only chooses how the transaction
/// starts. [`Serializable`](Self::Serializable) sends `BEGIN IMMEDIATE`, which takes
/// the write lock up front; every other level sends a deferred `BEGIN`. A deferred
/// transaction that reads and then writes must upgrade its lock, and that upgrade can
/// fail with `SQLITE_BUSY` when another connection writes first. SQLite returns it at
/// once in that case, without waiting for the busy timeout, because waiting could
/// deadlock. Use `Serializable` on SQLite for any transaction that will write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum IsolationLevel {
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    /// On SQLite, `BEGIN IMMEDIATE` (see the type's documentation).
    Serializable,
    /// Snapshot isolation. SQL Server: `SNAPSHOT` (the database needs
    /// `ALLOW_SNAPSHOT_ISOLATION ON`). PostgreSQL: `REPEATABLE READ`, which already is
    /// snapshot isolation there. SQLite: a plain `BEGIN`, since SQLite is serializable,
    /// which is stronger.
    Snapshot,
}

impl IsolationLevel {
    pub fn as_sql(self) -> &'static str {
        match self {
            IsolationLevel::ReadUncommitted => "READ UNCOMMITTED",
            IsolationLevel::ReadCommitted => "READ COMMITTED",
            IsolationLevel::RepeatableRead => "REPEATABLE READ",
            IsolationLevel::Serializable => "SERIALIZABLE",
            IsolationLevel::Snapshot => "SNAPSHOT",
        }
    }
}

/// Options for [`Executor::begin_with`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TransactionOptions {
    /// Isolation level for a new transaction; `None` keeps the database default.
    pub isolation_level: Option<IsolationLevel>,
}

impl TransactionOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn isolation_level(mut self, level: IsolationLevel) -> Self {
        self.isolation_level = Some(level);
        self
    }
}

/// Transaction bookkeeping a connection keeps between statements. Backends embed one
/// (`TxState::default()`) and hand it out from [`Executor::tx_state`].
#[derive(Debug, Default)]
pub struct TxState {
    /// Open transaction levels: 0 = none, 1 = transaction, 2+ = savepoints.
    depth: usize,
    /// Shallowest level still to be rolled back: its guard was dropped without
    /// commit/rollback, or its `BEGIN` was never confirmed.
    pending_rollback: Option<usize>,
    /// The session isolation level was changed and must be restored afterwards.
    isolation_changed: bool,
    /// When the pool last took the connection back; see `PoolBuilder::check_after_idle`.
    returned_at: Option<std::time::Instant>,
    /// The pool must close the connection instead of reusing it.
    discard: bool,
}

impl TxState {
    /// Records that the pool has just taken the connection back.
    pub(crate) fn mark_returned(&mut self) {
        self.returned_at = Some(std::time::Instant::now());
    }

    /// Makes the pool close the connection when it comes back.
    pub(crate) fn mark_discard(&mut self) {
        self.discard = true;
    }

    pub(crate) fn is_discarded(&self) -> bool {
        self.discard
    }

    /// How long ago the pool took the connection back, if it ever did.
    pub(crate) fn idle_for(&self) -> Option<std::time::Duration> {
        self.returned_at.map(|at| at.elapsed())
    }

    /// Whether the connection has a transaction open (including one awaiting its
    /// deferred rollback).
    pub fn in_transaction(&self) -> bool {
        self.depth > 0
    }

    /// Whether the connection still carries transaction state that must not leak to
    /// another user: an open (or possibly open) transaction, or a changed isolation
    /// level.
    pub fn is_dirty(&self) -> bool {
        self.depth > 0 || self.isolation_changed || self.pending_rollback.is_some()
    }
}

impl Dialect {
    fn begin_sql(self, isolation: Option<crate::IsolationLevel>) -> String {
        match (self, isolation) {
            (Dialect::Postgres, None) => "BEGIN".into(),
            (Dialect::Postgres, Some(crate::IsolationLevel::Snapshot)) => {
                "BEGIN ISOLATION LEVEL REPEATABLE READ".into()
            }
            (Dialect::Postgres, Some(l)) => format!("BEGIN ISOLATION LEVEL {}", l.as_sql()),
            // SQLite is always serializable. Asking for it takes the write lock up
            // front, so the transaction cannot fail when it first writes.
            (Dialect::Sqlite, Some(crate::IsolationLevel::Serializable)) => {
                "BEGIN IMMEDIATE".into()
            }
            (Dialect::Sqlite, _) => "BEGIN".into(),
            (Dialect::SqlServer, None) => "BEGIN TRANSACTION".into(),
            (Dialect::SqlServer, Some(l)) => {
                // The session's current level is saved first, so that it can be put back
                // when the outermost transaction ends (see `restore_isolation_sql`).
                format!(
                    "DECLARE @sql_rs_level int = (SELECT transaction_isolation_level \
                     FROM sys.dm_exec_sessions WHERE session_id = @@SPID); \
                     EXEC sp_set_session_context N'sql_rs_isolation', @sql_rs_level; \
                     SET TRANSACTION ISOLATION LEVEL {}; BEGIN TRANSACTION",
                    l.as_sql()
                )
            }
        }
    }

    fn commit_sql(self) -> &'static str {
        match self {
            Dialect::Postgres | Dialect::Sqlite => "COMMIT",
            Dialect::SqlServer => "COMMIT TRANSACTION",
        }
    }

    fn rollback_sql(self) -> &'static str {
        match self {
            Dialect::Postgres | Dialect::Sqlite => "ROLLBACK",
            Dialect::SqlServer => "IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION",
        }
    }

    fn savepoint_sql(self, level: usize) -> String {
        match self {
            Dialect::Postgres | Dialect::Sqlite => format!("SAVEPOINT sql_rs_sp_{level}"),
            Dialect::SqlServer => format!("SAVE TRANSACTION sql_rs_sp_{level}"),
        }
    }

    fn release_sql(self, level: usize) -> Option<String> {
        match self {
            Dialect::Postgres | Dialect::Sqlite => {
                Some(format!("RELEASE SAVEPOINT sql_rs_sp_{level}"))
            }
            Dialect::SqlServer => None, // SQL Server has no explicit release
        }
    }

    fn rollback_to_sql(self, level: usize) -> String {
        match self {
            Dialect::Postgres | Dialect::Sqlite => {
                format!("ROLLBACK TO SAVEPOINT sql_rs_sp_{level}")
            }
            Dialect::SqlServer => format!("ROLLBACK TRANSACTION sql_rs_sp_{level}"),
        }
    }

    /// SQL Server keeps the isolation level on the session, so the level saved by
    /// `begin_sql` is put back afterwards. `transaction_isolation_level` is 0 when the
    /// session never set one, which means READ COMMITTED.
    fn restore_isolation_sql(self) -> Option<&'static str> {
        match self {
            Dialect::Postgres | Dialect::Sqlite => None,
            Dialect::SqlServer => Some(
                "DECLARE @sql_rs_level int = CONVERT(int, SESSION_CONTEXT(N'sql_rs_isolation')); \
                 IF @sql_rs_level = 1 SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED \
                 ELSE IF @sql_rs_level = 3 SET TRANSACTION ISOLATION LEVEL REPEATABLE READ \
                 ELSE IF @sql_rs_level = 4 SET TRANSACTION ISOLATION LEVEL SERIALIZABLE \
                 ELSE IF @sql_rs_level = 5 SET TRANSACTION ISOLATION LEVEL SNAPSHOT \
                 ELSE SET TRANSACTION ISOLATION LEVEL READ COMMITTED",
            ),
        }
    }
}

/// An open transaction (or savepoint). Run statements through it exactly as you would
/// through the connection it came from; end it with [`commit`](Self::commit) or
/// [`rollback`](Self::rollback). Dropping it without either rolls back.
#[must_use = "a transaction that is dropped without commit() is rolled back"]
pub struct Transaction<'c, E: Executor> {
    exec: &'c mut E,
    level: usize,
    finished: bool,
}

pub(crate) async fn begin<E: Executor>(
    exec: &mut E,
    options: TransactionOptions,
) -> Result<Transaction<'_, E>> {
    flush(exec).await?;
    let dialect = exec.dialect();
    let depth = exec.tx_state().depth;
    if depth == 0 {
        // This future can be dropped after `BEGIN` is sent but before the reply, so
        // the rollback is owed until the reply arrives. Rolling back is harmless if
        // the server never started the transaction. On SQL Server it fails instead,
        // because the transaction's id was in the lost reply, which keeps the
        // connection dirty until it is closed.
        let state = exec.tx_state();
        state.pending_rollback = Some(1);
        state.isolation_changed = options.isolation_level.is_some();
        let sql = dialect.begin_sql(options.isolation_level);
        trace::traced("begin", &sql, Box::pin(exec.batch(&sql))).await?;
        exec.tx_state().pending_rollback = None;
    } else {
        // A savepoint left behind by a dropped future holds no work and ends with
        // the outer transaction.
        let sql = dialect.savepoint_sql(depth + 1);
        trace::traced("savepoint", &sql, Box::pin(exec.batch(&sql))).await?;
    }
    exec.tx_state().depth = depth + 1;
    Ok(Transaction {
        exec,
        level: depth + 1,
        finished: false,
    })
}

/// Applies a rollback deferred by a dropped [`Transaction`]. Called before every
/// statement.
pub(crate) async fn flush<E: Executor>(exec: &mut E) -> Result<()> {
    let Some(level) = exec.tx_state().pending_rollback else {
        return Ok(());
    };
    // Boxed: every statement awaits `flush`, but a rollback is rarely pending. Inline,
    // its rollback and isolation-restore futures would be part of every statement's
    // future, which overflowed a 2 MiB test thread's stack on SQL Server in debug builds.
    Box::pin(flush_pending(exec, level)).await
}

async fn flush_pending<E: Executor>(exec: &mut E, level: usize) -> Result<()> {
    let dialect = exec.dialect();
    if level <= 1 {
        let sql = dialect.rollback_sql();
        trace::traced("rollback", sql, Box::pin(exec.batch(sql))).await?;
        end_outermost(exec).await?;
    } else {
        let sql = dialect.rollback_to_sql(level);
        trace::traced("rollback", &sql, Box::pin(exec.batch(&sql))).await?;
        exec.tx_state().depth = level - 1;
    }
    exec.tx_state().pending_rollback = None;
    Ok(())
}

async fn end_outermost<E: Executor>(exec: &mut E) -> Result<()> {
    let dialect = exec.dialect();
    exec.tx_state().depth = 0;
    if exec.tx_state().isolation_changed {
        if let Some(sql) = dialect.restore_isolation_sql() {
            trace::traced("restore isolation", sql, Box::pin(exec.batch(sql))).await?;
        }
        // Cleared only once restored, so a failure leaves the connection marked dirty.
        exec.tx_state().isolation_changed = false;
    }
    Ok(())
}

/// Rolls back any transaction left open on `exec`. Pool managers call this when a
/// connection is returned.
pub async fn reset_transaction<E: Executor>(exec: &mut E) -> Result<()> {
    if exec.tx_state().depth > 0 {
        exec.tx_state().pending_rollback = Some(1);
    }
    flush(exec).await
}

impl<E: Executor> Transaction<'_, E> {
    pub async fn commit(mut self) -> Result<()> {
        flush(self.exec).await?;
        let dialect = self.exec.dialect();
        if self.level == 1 {
            let sql = dialect.commit_sql();
            trace::traced("commit", sql, Box::pin(self.exec.batch(sql))).await?;
            end_outermost(self.exec).await?;
        } else {
            if let Some(sql) = dialect.release_sql(self.level) {
                trace::traced("release", &sql, Box::pin(self.exec.batch(&sql))).await?;
            }
            self.exec.tx_state().depth = self.level - 1;
        }
        self.finished = true;
        Ok(())
    }

    pub async fn rollback(mut self) -> Result<()> {
        self.exec.tx_state().pending_rollback = Some(
            self.exec
                .tx_state()
                .pending_rollback
                .map_or(self.level, |l| l.min(self.level)),
        );
        flush(self.exec).await?;
        self.finished = true;
        Ok(())
    }
}

impl<E: Executor> Drop for Transaction<'_, E> {
    fn drop(&mut self) {
        if !self.finished {
            let level = self.level;
            let state = self.exec.tx_state();
            state.pending_rollback = Some(state.pending_rollback.map_or(level, |l| l.min(level)));
        }
    }
}

impl<E: Executor> Executor for Transaction<'_, E> {
    fn dialect(&self) -> Dialect {
        self.exec.dialect()
    }

    fn boolean_mode(&self) -> BooleanMode {
        self.exec.boolean_mode()
    }

    fn tx_state(&mut self) -> &mut TxState {
        self.exec.tx_state()
    }

    fn stream_rows(&mut self, sql: String, params: Vec<Value>) -> RowStream<'_> {
        self.exec.stream_rows(sql, params)
    }

    fn run(&mut self, sql: String, params: Vec<Value>) -> impl Future<Output = Result<u64>> + Send {
        self.exec.run(sql, params)
    }

    fn batch(&mut self, sql: &str) -> impl Future<Output = Result<()>> + Send {
        self.exec.batch(sql)
    }

    fn script_batch(&mut self, sql: &str) -> impl Future<Output = Result<()>> + Send {
        self.exec.script_batch(sql)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_maps_per_dialect() {
        let snapshot = Some(IsolationLevel::Snapshot);
        assert_eq!(
            Dialect::Postgres.begin_sql(snapshot),
            "BEGIN ISOLATION LEVEL REPEATABLE READ"
        );
        assert_eq!(Dialect::Sqlite.begin_sql(snapshot), "BEGIN");
        assert!(
            Dialect::SqlServer
                .begin_sql(snapshot)
                .ends_with("SET TRANSACTION ISOLATION LEVEL SNAPSHOT; BEGIN TRANSACTION")
        );
    }

    #[test]
    fn begin_sql_other_levels() {
        let ser = Some(IsolationLevel::Serializable);
        assert_eq!(Dialect::Postgres.begin_sql(None), "BEGIN");
        assert_eq!(
            Dialect::Postgres.begin_sql(ser),
            "BEGIN ISOLATION LEVEL SERIALIZABLE"
        );
        assert_eq!(Dialect::Sqlite.begin_sql(ser), "BEGIN IMMEDIATE");
        assert_eq!(Dialect::SqlServer.begin_sql(None), "BEGIN TRANSACTION");
    }

    #[test]
    fn sql_server_saves_and_restores_the_session_level() {
        let begin = Dialect::SqlServer.begin_sql(Some(IsolationLevel::ReadCommitted));
        assert!(begin.contains("sp_set_session_context N'sql_rs_isolation'"));
        let restore = Dialect::SqlServer.restore_isolation_sql().unwrap();
        assert!(restore.contains("SESSION_CONTEXT(N'sql_rs_isolation')"));
        assert!(Dialect::Postgres.restore_isolation_sql().is_none());
    }
}
