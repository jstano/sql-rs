//! PostgreSQL backend for sql-rs, built on `tokio-postgres`.

mod convert;
mod pool;

use futures_util::TryStreamExt;
use sql_core::{BooleanMode, Dialect, Error, Executor, Result, Row, RowStream, TxState, Value};
use std::sync::Arc;
use tokio_postgres::error::SqlState;
use tokio_postgres::tls::MakeTlsConnect;
use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, NoTls, Socket};

pub use pool::{PostgresManager, PostgresPool};
pub use tokio_postgres;

/// A single PostgreSQL connection.
pub struct PostgresConnection {
    client: Client,
    boolean_mode: BooleanMode,
    tx: TxState,
}

impl PostgresConnection {
    /// Wraps an existing client (use this for TLS).
    pub fn new(client: Client) -> Self {
        Self {
            client,
            boolean_mode: BooleanMode::Native,
            tx: TxState::default(),
        }
    }

    /// Connects without TLS and spawns the connection task on the current Tokio runtime.
    pub async fn connect(config: &str) -> Result<Self> {
        Ok(Self::new(open(config, NoTls).await?))
    }

    /// Like [`connect`](Self::connect), using `tls` to secure the connection.
    pub async fn connect_tls<T>(config: &str, tls: T) -> Result<Self>
    where
        T: MakeTlsConnect<Socket> + Send + 'static,
        T::Stream: Send + 'static,
    {
        Ok(Self::new(open(config, tls).await?))
    }

    pub fn with_boolean_mode(mut self, boolean_mode: BooleanMode) -> Self {
        self.boolean_mode = boolean_mode;
        self
    }

    pub fn client(&self) -> &Client {
        &self.client
    }
}

/// Opens a client and spawns the task that drives its connection.
async fn open<T>(config: &str, tls: T) -> Result<Client>
where
    T: MakeTlsConnect<Socket> + 'static,
    T::Stream: Send + 'static,
{
    let config: tokio_postgres::Config = config.parse().map_err(Error::driver)?;
    let (client, connection) = config.connect(tls).await.map_err(Error::driver)?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok(client)
}

fn is_commit(sql: &str) -> bool {
    sql.trim()
        .trim_end_matches(';')
        .trim()
        .eq_ignore_ascii_case("commit")
}

#[derive(Debug)]
struct AbortedTransaction;

impl std::fmt::Display for AbortedTransaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("transaction was aborted; COMMIT rolled it back")
    }
}

impl std::error::Error for AbortedTransaction {}

fn as_params(values: &[Value]) -> Vec<convert::PgParam<'_>> {
    values.iter().map(convert::PgParam).collect()
}

impl Executor for PostgresConnection {
    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }

    fn boolean_mode(&self) -> BooleanMode {
        self.boolean_mode
    }

    fn tx_state(&mut self) -> &mut TxState {
        &mut self.tx
    }

    fn stream_rows(&mut self, sql: String, params: Vec<Value>) -> RowStream<'_> {
        let client = &self.client;
        Box::pin(async_stream::try_stream! {
            let owned = as_params(&params);
            let refs = owned.iter().map(|p| p as &(dyn ToSql + Sync));
            let stream = client.query_raw(&sql, refs).await.map_err(Error::driver)?;
            futures_util::pin_mut!(stream);

            let mut columns: Option<Arc<[String]>> = None;
            while let Some(row) = stream.try_next().await.map_err(Error::driver)? {
                let columns = columns
                    .get_or_insert_with(|| row.columns().iter().map(|c| c.name().to_string()).collect())
                    .clone();
                let values = (0..row.len())
                    .map(|i| convert::read_value(&row, i))
                    .collect::<Result<Vec<_>>>()?;
                yield Row::new(columns, values);
            }
        })
    }

    async fn run(&mut self, sql: String, params: Vec<Value>) -> Result<u64> {
        let owned = as_params(&params);
        let refs: Vec<&(dyn ToSql + Sync)> = owned.iter().map(|p| p as _).collect();
        self.client
            .execute(&sql, &refs)
            .await
            .map_err(Error::driver)
    }

    async fn batch(&mut self, sql: &str) -> Result<()> {
        // `RELEASE SAVEPOINT` needs no such special case: unlike `COMMIT`, PostgreSQL
        // rejects it in an aborted transaction with 25P02 (see the
        // `release_savepoint_of_an_aborted_transaction_fails` test).
        //
        // `COMMIT` of an aborted transaction succeeds with the tag `ROLLBACK`, and
        // tokio-postgres does not expose the tag. A statement sent in the same simple
        // query round trip fails with `in_failed_sql_transaction` (25P02) in that
        // state, and the failure skips the `COMMIT`, so nothing is silently discarded.
        if is_commit(sql) {
            return match self.client.simple_query("SELECT 1; COMMIT").await {
                Ok(_) => Ok(()),
                Err(e) if e.code() == Some(&SqlState::IN_FAILED_SQL_TRANSACTION) => {
                    Err(Error::driver(AbortedTransaction))
                }
                Err(e) => Err(Error::driver(e)),
            };
        }
        self.client.batch_execute(sql).await.map_err(Error::driver)
    }
}
