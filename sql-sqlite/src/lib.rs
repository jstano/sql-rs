//! SQLite backend for sql-rs, built on `rusqlite` with a bundled SQLite.
//!
//! `rusqlite` is blocking, so each connection runs on a thread of its own and the async
//! side talks to it over channels.

mod convert;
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
) -> Result<rusqlite::Statement<'c>> {
    let mut statement = conn.prepare(sql).map_err(Error::driver)?;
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
            .map_err(Error::driver)?;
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
    let columns: Arc<[String]> = statement.column_names().map(String::from).collect();
    let mut rows = statement.raw_query();
    while let Some(row) = rows.next().map_err(Error::driver)? {
        let values = (0..columns.len())
            .map(|i| convert::read(row.get_ref(i).map_err(Error::driver)?))
            .collect::<Result<Vec<_>>>()?;
        let message = Message::Row(Row::new(columns.clone(), values));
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
    while rows.next().map_err(Error::driver)?.is_some() {}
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
                conn.execute_batch(&sql).map_err(Error::driver)
            })
            .await
    }
}
