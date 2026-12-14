//! SQLite backend for sql-rs, built on `rusqlite` with a bundled SQLite.
//!
//! `rusqlite` is blocking, so each connection runs on a thread of its own and the async
//! side talks to it over channels.

mod convert;
mod error;
mod pool;
mod worker;

use rusqlite::types::Value as SqliteValue;
use sql_core::{BooleanMode, Dialect, Error, Executor, Result, Row, RowStream, TxState, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;
use worker::Worker;

pub use pool::{SqliteManager, SqlitePool};
pub use rusqlite;

/// Rows buffered between the connection's thread and the reader.
const ROW_BUFFER: usize = 64;

enum Message {
    Row(Row),
    /// Distinguishes the end of the results from a thread that died part way.
    Done,
}

/// A single SQLite connection.
pub struct SqliteConnection {
    worker: Worker,
    boolean_mode: BooleanMode,
    tx: TxState,
}

impl SqliteConnection {
    /// Opens (creating if needed) the database at `path`; `":memory:"` gives a private
    /// in-memory database. A statement that finds the database locked waits up to 5
    /// seconds.
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self> {
        let path: PathBuf = path.as_ref().into();
        Ok(Self {
            worker: Worker::spawn(path).await?,
            boolean_mode: BooleanMode::Native,
            tx: TxState::default(),
        })
    }

    pub fn with_boolean_mode(mut self, boolean_mode: BooleanMode) -> Self {
        self.boolean_mode = boolean_mode;
        self
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.worker.is_closed()
    }
}

/// SQLite rolls a transaction back by itself after some errors (`on conflict rollback`,
/// a full disk). Statements must not then carry on in autocommit mode.
fn ensure_in_transaction(conn: &rusqlite::Connection, expected: bool) -> Result<()> {
    if expected && conn.is_autocommit() {
        return Err(Error::driver(std::io::Error::other(
            "SQLite has already rolled this transaction back",
        )));
    }
    Ok(())
}

fn prepare<'c>(
    conn: &'c rusqlite::Connection,
    sql: &str,
    params: Vec<Value>,
) -> Result<rusqlite::CachedStatement<'c>> {
    // Cached per connection (see `STATEMENT_CACHE` in `worker.rs`); a statement goes
    // back to the cache reset and with its bindings cleared when it is dropped.
    let mut statement = conn.prepare_cached(sql).map_err(error::sqlite_error)?;
    // SQLite would read an unbound parameter (say `@name`) as NULL.
    if statement.parameter_count() != params.len() {
        return Err(Error::driver(rusqlite::Error::InvalidParameterCount(
            params.len(),
            statement.parameter_count(),
        )));
    }
    for (i, param) in params.into_iter().enumerate() {
        let value: SqliteValue = convert::bind(param)?;
        statement
            .raw_bind_parameter(i + 1, value)
            .map_err(error::sqlite_error)?;
    }
    Ok(statement)
}

fn send_rows(
    conn: &rusqlite::Connection,
    sql: &str,
    params: Vec<Value>,
    out: &mpsc::Sender<Result<Message>>,
) -> Result<()> {
    let mut statement = prepare(conn, sql, params)?;
    let mut rows = statement.raw_query();
    let mut columns: Option<Arc<[String]>> = None;
    while let Some(row) = rows.next().map_err(error::sqlite_error)? {
        // Read the names only after the first step: SQLite re-prepares a cached
        // statement there if the schema changed, so `select *` may gain columns.
        let columns = columns
            .get_or_insert_with(|| {
                let statement: &rusqlite::Statement<'_> = row.as_ref();
                statement.column_names().map(String::from).collect()
            })
            .clone();
        let values = (0..columns.len())
            .map(|i| convert::read(row.get_ref(i).map_err(error::sqlite_error)?))
            .collect::<Result<Vec<_>>>()?;
        let message = Message::Row(Row::new(columns, values));
        if out.blocking_send(Ok(message)).is_err() {
            return Ok(()); // the reader stopped early
        }
    }
    let _ = out.blocking_send(Ok(Message::Done));
    Ok(())
}

fn execute(conn: &rusqlite::Connection, sql: &str, params: Vec<Value>) -> Result<u64> {
    let mut statement = prepare(conn, sql, params)?;
    let before = conn.total_changes();
    let mut rows = statement.raw_query();
    while rows.next().map_err(error::sqlite_error)?.is_some() {}
    // `changes` keeps its old value after DDL and selects.
    Ok(if conn.total_changes() == before {
        0
    } else {
        conn.changes()
    })
}

impl Executor for SqliteConnection {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }

    fn boolean_mode(&self) -> BooleanMode {
        self.boolean_mode
    }

    fn tx_state(&mut self) -> &mut TxState {
        &mut self.tx
    }

    fn stream_rows(&mut self, sql: String, params: Vec<Value>) -> RowStream<'_> {
        let in_tx = self.tx.in_transaction();
        let worker = &self.worker;
        Box::pin(async_stream::try_stream! {
            let (out, mut messages) = mpsc::channel(ROW_BUFFER);
            worker.send(move |conn| {
                let result = ensure_in_transaction(conn, in_tx)
                    .and_then(|()| send_rows(conn, &sql, params, &out));
                if let Err(error) = result {
                    let _ = out.blocking_send(Err(error));
                }
            })?;
            while let Message::Row(row) =
                messages.recv().await.unwrap_or_else(|| Err(worker::gone()))?
            {
                yield row;
            }
        })
    }

    async fn run(&mut self, sql: String, params: Vec<Value>) -> Result<u64> {
        let in_tx = self.tx.in_transaction();
        self.worker
            .call(move |conn| {
                ensure_in_transaction(conn, in_tx)?;
                execute(conn, &sql, params)
            })
            .await
    }

    async fn batch(&mut self, sql: &str) -> Result<()> {
        let in_tx = self.tx.in_transaction();
        let sql = sql.to_string();
        self.worker
            .call(move |conn| {
                if sql.starts_with("ROLLBACK") && conn.is_autocommit() {
                    return Ok(()); // nothing left to roll back
                }
                ensure_in_transaction(conn, in_tx)?;
                conn.execute_batch(&sql).map_err(error::sqlite_error)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    #[tokio::test]
    async fn cached_statements_are_reset_between_runs() {
        let mut db = SqliteConnection::connect(":memory:").await.unwrap();
        db.update("create table t (id integer primary key, v text)")
            .execute()
            .await
            .unwrap();
        for i in 0..3_i64 {
            let n = db
                .update("insert into t (id, v) values (:id, :v)")
                .param("id", i)
                .param("v", format!("v{i}"))
                .execute()
                .await
                .unwrap();
            assert_eq!(n, 1);
        }

        // The same cached select, with different bindings each time.
        for i in 0..3_i64 {
            let v: String = db
                .query_scalar("select v from t where id = :id")
                .param("id", i)
                .fetch_one()
                .await
                .unwrap();
            assert_eq!(v, format!("v{i}"));
        }

        // A reader that stops after one row leaves the statement reusable.
        {
            let rows = db
                .query_scalar::<i64>("select id from t order by id")
                .fetch();
            futures_util::pin_mut!(rows);
            assert_eq!(rows.next().await.unwrap().unwrap(), 0);
        }
        let all: Vec<i64> = db
            .query_scalar("select id from t order by id")
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(all, [0, 1, 2]);

        // A schema change after the statement was cached: SQLite re-prepares it.
        let width = |row: &mut Row| Ok(row.len());
        assert_eq!(
            db.query_map("select * from t where id = 0", width)
                .fetch_one()
                .await
                .unwrap(),
            2
        );
        db.update("alter table t add column w integer default 7")
            .execute()
            .await
            .unwrap();
        let rows: Vec<(i64, String)> = db
            .query("select id, v from t where id = :id")
            .param("id", 1_i64)
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(rows, [(1, "v1".to_string())]);
        assert_eq!(
            db.query_map("select * from t where id = 0", width)
                .fetch_one()
                .await
                .unwrap(),
            3
        );

        // A parameter-count error does not poison the cached statement.
        assert!(
            db.query_scalar::<String>("select v from t where id = :id")
                .fetch_one()
                .await
                .is_err()
        );
        let v: String = db
            .query_scalar("select v from t where id = :id")
            .param("id", 2_i64)
            .fetch_one()
            .await
            .unwrap();
        assert_eq!(v, "v2");
    }
}
