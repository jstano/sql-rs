use crate::statement::{Query, Update};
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
