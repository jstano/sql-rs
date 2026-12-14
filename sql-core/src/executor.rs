use crate::bulk::BulkInsert;
use crate::statement::{Query, Update};
use crate::trace;
use crate::transaction::{self, Transaction, TransactionOptions, TxState};
use crate::{BooleanMode, FromRow, Result, Row, Value};
use futures_util::stream::BoxStream;
use std::future::Future;

/// SQL flavour of a backend; controls placeholder syntax and transaction statements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Dialect {
    Postgres,
    SqlServer,
    Sqlite,
}

impl Dialect {
    /// The positional placeholder for the 1-based parameter `n`.
    pub fn placeholder(self, n: usize) -> String {
        match self {
            Dialect::Postgres => format!("${n}"),
            Dialect::SqlServer => format!("@P{n}"),
            Dialect::Sqlite => format!("?{n}"),
        }
    }

    /// The most parameters one statement can bind, counting every placeholder (each
    /// element of an expanded list is one).
    ///
    /// * PostgreSQL: 65,535 (the protocol counts them in 16 bits).
    /// * SQL Server: `sp_executesql` takes at most 2,100 parameters in total, and tiberius
    ///   passes the statement text and the parameter declarations as two of them, which
    ///   leaves 2,098 for the statement itself.
    /// * SQLite: the bundled library's `SQLITE_MAX_VARIABLE_NUMBER`, 32,766 since 3.32.
    pub fn max_parameters(self) -> usize {
        match self {
            Dialect::Postgres => 65_535,
            Dialect::SqlServer => 2_098,
            Dialect::Sqlite => 32_766,
        }
    }

    /// `insert` extended to return the key it generates, for
    /// [`Update::execute_returning_key`].
    pub(crate) fn returning_key_sql(self, insert: &str, column: &str) -> String {
        let insert = insert.trim_end().trim_end_matches(';');
        // The newline ends a trailing `--` comment.
        match self {
            Dialect::Postgres | Dialect::Sqlite => format!("{insert}\nreturning {column}"),
            // The row count comes along because SCOPE_IDENTITY() alone cannot tell
            // whether exactly one row was inserted.
            Dialect::SqlServer => format!("{insert}\n;select @@ROWCOUNT, SCOPE_IDENTITY()"),
        }
    }
}

/// A stream of result rows, borrowed from the executor that produced it.
pub type RowStream<'a> = BoxStream<'a, Result<Row>>;

/// Something that can run statements: a connection, a
/// [`PooledConnection`](crate::PooledConnection), or a [`Transaction`]. Every statement API hangs off this trait, so code written against
/// `impl Executor` works unchanged inside and outside a transaction.
///
/// Backends implement the required methods; everything else is provided.
pub trait Executor: Send {
    fn dialect(&self) -> Dialect;

    fn boolean_mode(&self) -> BooleanMode {
        BooleanMode::Native
    }

    /// Transaction bookkeeping owned by the underlying connection.
    #[doc(hidden)]
    fn tx_state(&mut self) -> &mut TxState;

    /// Runs a query with positional placeholders already substituted.
    #[doc(hidden)]
    fn stream_rows(&mut self, sql: String, params: Vec<Value>) -> RowStream<'_>;

    /// Runs a statement with positional placeholders, returning rows affected.
    #[doc(hidden)]
    fn run(&mut self, sql: String, params: Vec<Value>) -> impl Future<Output = Result<u64>> + Send;

    /// Runs one or more parameterless statements.
    #[doc(hidden)]
    fn batch(&mut self, sql: &str) -> impl Future<Output = Result<()>> + Send;

    /// Runs a script for [`Executor::execute_script`]. Defaults to [`Executor::batch`];
    /// SQL Server adds the guard against a transaction the server has rolled back.
    /// Wrappers must forward it.
    #[doc(hidden)]
    fn script_batch(&mut self, sql: &str) -> impl Future<Output = Result<()>> + Send {
        self.batch(sql)
    }

    /// Runs a script of several statements in one round trip, without parameters (no
    /// `:name` rewriting) and without reading any rows. Like every statement it first
    /// applies a rollback deferred by a dropped [`Transaction`], and inside a
    /// transaction it is part of it.
    ///
    /// * PostgreSQL: the simple query protocol, so the statements run in one implicit
    ///   transaction unless the script manages its own. A script that is exactly
    ///   `COMMIT` is sent as `SELECT 1; COMMIT` (see `batch`) so that committing an
    ///   aborted transaction fails.
    /// * SQL Server: `simple_query`, which is a single batch. `GO` is a client tool
    ///   command, not T-SQL, so it is not understood; statements such as
    ///   `CREATE VIEW` must be the only statement in their batch. Inside a transaction
    ///   the script is prefixed with the check that the server has not rolled the
    ///   transaction back (omitted for scripts starting with `CREATE VIEW` and the
    ///   like), so it fails instead of autocommitting.
    /// * SQLite: `execute_batch`; it stops at the first failing statement, whose
    ///   earlier statements stay applied (unless in a transaction that is rolled
    ///   back).
    ///
    /// Do not put `BEGIN` / `COMMIT` / `ROLLBACK` in a script run inside a
    /// [`Transaction`]: the guard's bookkeeping would no longer match the database.
    /// Use [`Executor::begin`] for that.
    fn execute_script(&mut self, sql: &str) -> impl Future<Output = Result<()>> + Send
    where
        Self: Sized,
    {
        async move {
            transaction::flush(self).await?;
            trace::traced("script", sql, Box::pin(self.script_batch(sql))).await
        }
    }

    /// A `select` whose rows are built with [`FromRow`].
    fn query<T>(&mut self, sql: impl Into<String>) -> Query<'_, Self, T>
    where
        Self: Sized,
        T: FromRow + Send + 'static,
    {
        Query::new(
            self,
            sql.into(),
            Box::new(|row, plan| T::from_row_planned(row, plan)),
        )
    }

    /// A `select` whose rows are built by `mapper`.
    fn query_map<T, F>(&mut self, sql: impl Into<String>, mut mapper: F) -> Query<'_, Self, T>
    where
        Self: Sized,
        T: Send + 'static,
        F: FnMut(&mut Row) -> Result<T> + Send + 'static,
    {
        Query::new(self, sql.into(), Box::new(move |row, _| mapper(row)))
    }

    /// A `select` returning the first column of each row as `T`.
    fn query_scalar<T>(&mut self, sql: impl Into<String>) -> Query<'_, Self, T>
    where
        Self: Sized,
        T: TryFrom<Value, Error = crate::Error> + Send + 'static,
    {
        Query::new(self, sql.into(), Box::new(|row, _| row.take::<T>(0)))
    }

    /// An `insert` / `update` / `delete` (or DDL) statement.
    fn update(&mut self, sql: impl Into<String>) -> Update<'_, Self>
    where
        Self: Sized,
    {
        Update::new(self, sql.into())
    }

    /// Starts a transaction, or a savepoint when one is already open.
    ///
    /// Dropping the returned guard without calling [`Transaction::commit`] rolls the
    /// transaction back (lazily, before the next statement on this connection).
    fn begin(&mut self) -> impl Future<Output = Result<Transaction<'_, Self>>> + Send
    where
        Self: Sized,
    {
        transaction::begin(self, TransactionOptions::default())
    }

    /// Like [`Executor::begin`] with options (the isolation level only applies to the
    /// outermost transaction).
    fn begin_with(
        &mut self,
        options: TransactionOptions,
    ) -> impl Future<Output = Result<Transaction<'_, Self>>> + Send
    where
        Self: Sized,
    {
        transaction::begin(self, options)
    }

    /// An `insert` of many rows into `table`, sent as multi-row `values` statements.
    /// See [`BulkInsert`].
    fn bulk_insert(&mut self, table: impl Into<String>) -> BulkInsert<'_, Self>
    where
        Self: Sized,
    {
        BulkInsert::new(self, table.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returning_key_sql() {
        assert_eq!(
            Dialect::Postgres.returning_key_sql("insert into t (a) values ($1) ; \n", "ID"),
            "insert into t (a) values ($1) \nreturning ID"
        );
        assert_eq!(
            Dialect::SqlServer.returning_key_sql("insert into t values (@P1) -- new", "id"),
            "insert into t values (@P1) -- new\n;select @@ROWCOUNT, SCOPE_IDENTITY()"
        );
    }
}
