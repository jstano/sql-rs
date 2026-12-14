//! SQL Server backend for sql-rs, built on `tiberius`.

mod connect;
mod convert;
mod error;
mod pool;
mod varchar;

use futures_util::TryStreamExt;
use futures_util::io::{AsyncRead, AsyncWrite};
use sql_core::{BooleanMode, Dialect, Error, Executor, Result, Row, RowStream, TxState, Value};
use std::sync::Arc;
use tiberius::{AuthMethod, Client, Config, EncryptionLevel, Query, QueryItem};
use tokio::net::TcpStream;
use tokio_util::compat::Compat;

pub use pool::{SqlServerManager, SqlServerPool};
pub use tiberius;

/// A single SQL Server connection.
pub struct SqlServerConnection<S: AsyncRead + AsyncWrite + Unpin + Send = Compat<TcpStream>> {
    client: Client<S>,
    boolean_mode: BooleanMode,
    unicode_strings: bool,
    tx: TxState,
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> SqlServerConnection<S> {
    /// Wraps an existing tiberius client.
    pub fn new(client: Client<S>) -> Self {
        Self {
            client,
            boolean_mode: BooleanMode::Native,
            unicode_strings: true,
            tx: TxState::default(),
        }
    }

    pub fn with_boolean_mode(mut self, boolean_mode: BooleanMode) -> Self {
        self.boolean_mode = boolean_mode;
        self
    }

    /// Chooses how string parameters are sent. `true` (the default) binds them
    /// as `nvarchar`. `false` binds them as `varchar`, the equivalent of JDBC's
    /// `sendStringParametersAsUnicode=false`: comparing an indexed `varchar`
    /// column with an `nvarchar` parameter converts the column and scans, while
    /// a `varchar` parameter gets an index seek.
    ///
    /// tiberius cannot send a `varchar` parameter, so every placeholder bound
    /// to a non-null string is rewritten to `CAST(@Pn AS varchar(8000))`
    /// (`varchar(max)` above 8000 bytes). Trade-offs: characters outside the
    /// code page of the database's default collation are lost (replaced by
    /// `?`), the cast uses that default collation (not the column's), and
    /// `nvarchar` columns compared with these parameters pay the conversion
    /// instead. Typed NULLs stay `nvarchar`. Use it only when the string
    /// columns are `varchar`.
    ///
    /// A `CAST` is an expression, so a string parameter can then no longer be
    /// passed where T-SQL wants a constant or a variable, such as a stored
    /// procedure argument (`exec p @P1`). Run those on a connection with the
    /// default.
    pub fn with_unicode_strings(mut self, unicode_strings: bool) -> Self {
        self.unicode_strings = unicode_strings;
        self
    }

    pub fn client(&mut self) -> &mut Client<S> {
        &mut self.client
    }
}

impl SqlServerConnection {
    /// Connects over TCP using an ADO.NET connection string, e.g.
    /// `Server=tcp:localhost,1433;User Id=sa;Password=...;TrustServerCertificate=true`.
    pub async fn connect(ado_string: &str) -> Result<Self> {
        let config = Config::from_ado_string(ado_string).map_err(Error::driver)?;
        Self::connect_with(config).await
    }

    /// Connects over TCP with a tiberius [`Config`].
    ///
    /// - A named instance (`Config::instance_name`, or `Server=host\\INSTANCE` in an
    ///   ADO string) is resolved through SQL Browser: a UDP request to port 1434 of
    ///   the host (or to the config's port, if one is set), which must be reachable.
    /// - Azure SQL answers a login with a redirect to the node that serves the
    ///   database (`tiberius::error::Error::Routing`). It is followed (at most
    ///   twice) by reconnecting to the host and port it names.
    pub async fn connect_with(config: Config) -> Result<Self> {
        let client = connect::connect_tcp(config)
            .await
            .map_err(error::db_error)?;
        Ok(Self::new(client))
    }

    /// Like [`connect_with`](Self::connect_with), authenticating with an Azure AD
    /// (Entra ID) access token for the `https://database.windows.net/` resource.
    /// The caller obtains the token; it expires after about an hour, so for a
    /// pool use [`SqlServerManager::with_aad_token_provider`] instead.
    pub async fn connect_with_aad_token(mut config: Config, token: impl ToString) -> Result<Self> {
        config.authentication(AuthMethod::aad_token(token));
        Self::connect_with(config).await
    }

    /// Convenience config for the common host/user/password case.
    pub fn config(
        host: &str,
        port: u16,
        user: &str,
        password: &str,
        trust_certificate: bool,
    ) -> Config {
        let mut config = Config::new();
        config.host(host);
        config.port(port);
        config.authentication(AuthMethod::sql_server(user, password));
        if trust_certificate {
            config.trust_cert();
        }
        config.encryption(EncryptionLevel::Required);
        config
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> SqlServerConnection<S> {
    /// Applies the `varchar` rewrite (if enabled), then the transaction guard.
    fn prepare_sql(&self, sql: String, params: &[Value]) -> String {
        let sql = if self.unicode_strings {
            sql
        } else {
            varchar::cast_text_params(&sql, params)
        };
        guard_sql(sql, self.tx.in_transaction())
    }
}

fn bind_all<'a>(sql: String, params: &[Value]) -> Result<Query<'a>> {
    let mut query = Query::new(sql);
    for param in params {
        convert::bind(&mut query, param)?;
    }
    Ok(query)
}

const TRANSACTION_GUARD: &str =
    "IF @@TRANCOUNT = 0 THROW 50000, 'the transaction was rolled back by the server', 1;\n";

/// Inside a transaction, makes a statement fail when the server has already
/// rolled the transaction back (deadlock victim, `XACT_ABORT`, doomed
/// transaction). Otherwise the statement would silently autocommit while
/// `TxState` still believes a transaction is open. The check travels with the
/// statement, so it costs no extra round trip. It does not change the result
/// sets or the row counts (the `IF` has no row count, and `run` uses the last).
///
/// `batch` is not guarded: it carries BEGIN / SAVE / COMMIT / ROLLBACK.
fn guard_sql(sql: String, in_transaction: bool) -> String {
    if !in_transaction || must_start_batch(&sql) {
        return sql;
    }
    format!("{TRANSACTION_GUARD}{sql}")
}

/// `CREATE VIEW` and friends have to be the first statement of a batch, so
/// they cannot be preceded by the guard.
fn must_start_batch(sql: &str) -> bool {
    let mut words = Vec::new();
    let mut rest = sql;
    while words.len() < 3 {
        rest = rest.trim_start();
        if let Some(r) = rest.strip_prefix("--") {
            rest = r.split_once('\n').map_or("", |(_, tail)| tail);
        } else if let Some(r) = rest.strip_prefix("/*") {
            rest = r.split_once("*/").map_or("", |(_, tail)| tail);
        } else {
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            if end == 0 {
                break;
            }
            words.push(rest[..end].to_ascii_lowercase());
            rest = &rest[end..];
        }
    }
    let kind = |w: &str| {
        matches!(
            w,
            "view" | "proc" | "procedure" | "function" | "trigger" | "schema" | "default" | "rule"
        )
    };
    match words.first().map(String::as_str) {
        Some("create" | "alter") => {
            words.get(1).is_some_and(|w| kind(w))
                || (words.get(1).map(String::as_str) == Some("or")
                    && words.get(2).map(String::as_str) == Some("alter"))
        }
        _ => false,
    }
}

/// Picks the row count of the user's statement out of the counts the server
/// reports for the whole request.
///
/// tiberius yields one count per DONE / DONEINPROC token (the final DONEPROC of
/// the RPC is dropped). Triggers fire while the statement runs, so their
/// DONEINPROC tokens (when they do not `SET NOCOUNT ON`) arrive before the
/// statement's own. A guard `IF` also comes first. So the statement's count is
/// the last one. Summing (`total()`) would add trigger counts to it. If the
/// SQL holds several statements, this reports the last one's count.
fn statement_count(counts: &[u64]) -> u64 {
    counts.last().copied().unwrap_or(0)
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> Executor for SqlServerConnection<S> {
    fn dialect(&self) -> Dialect {
        Dialect::SqlServer
    }

    fn boolean_mode(&self) -> BooleanMode {
        self.boolean_mode
    }

    fn tx_state(&mut self) -> &mut TxState {
        &mut self.tx
    }

    fn stream_rows(&mut self, sql: String, params: Vec<Value>) -> RowStream<'_> {
        let sql = self.prepare_sql(sql, &params);
        let client = &mut self.client;
        Box::pin(async_stream::try_stream! {
            let query = bind_all(sql, &params)?;
            let stream = query.query(client).await.map_err(error::db_error)?;
            futures_util::pin_mut!(stream);

            // The stream covers every result set. Each one starts with a
            // `Metadata` item, so rows are always labelled with the column names
            // of their own result set.
            let mut columns: Arc<[String]> = Arc::from(Vec::new());
            while let Some(item) = stream.try_next().await.map_err(error::db_error)? {
                match item {
                    QueryItem::Metadata(meta) => {
                        columns = meta.columns().iter().map(|c| c.name().to_string()).collect();
                    }
                    QueryItem::Row(row) => {
                        yield Row::new(columns.clone(), convert::read_row(row)?);
                    }
                }
            }
        })
    }

    async fn run(&mut self, sql: String, params: Vec<Value>) -> Result<u64> {
        let sql = self.prepare_sql(sql, &params);
        let result = bind_all(sql, &params)?
            .execute(&mut self.client)
            .await
            .map_err(error::db_error)?;
        Ok(statement_count(result.rows_affected()))
    }

    /// A script inside a transaction gets the guard (`batch` itself carries BEGIN /
    /// COMMIT / ROLLBACK and must not). `simple_query` sends it as one batch, so the
    /// guard's `THROW` stops the whole script when the server has already rolled the
    /// transaction back, instead of letting it autocommit.
    async fn script_batch(&mut self, sql: &str) -> Result<()> {
        let sql = guard_sql(sql.to_owned(), self.tx.in_transaction());
        self.batch(&sql).await
    }

    async fn batch(&mut self, sql: &str) -> Result<()> {
        self.client
            .simple_query(sql)
            .await
            .map_err(error::db_error)?
            .into_results()
            .await
            .map_err(error::db_error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_only_inside_a_transaction() {
        assert_eq!(guard_sql("select 1".into(), false), "select 1");
        let guarded = guard_sql("select 1".into(), true);
        assert!(guarded.starts_with("IF @@TRANCOUNT = 0 THROW 50000,"));
        assert!(guarded.ends_with("\nselect 1"));
    }

    #[test]
    fn guard_keeps_the_returning_key_suffix_and_skips_batch_starters() {
        let sql = "insert into t values (@P1)\n;select @@ROWCOUNT, SCOPE_IDENTITY()";
        assert!(guard_sql(sql.into(), true).ends_with(sql));
        for sql in [
            "create view v as select 1",
            "  -- c\n/* x */ CREATE   PROCEDURE p as select 1",
            "create or alter function f() returns int as begin return 1 end",
        ] {
            assert_eq!(guard_sql(sql.into(), true), sql);
        }
        assert!(guard_sql("create table t (a int)".into(), true).starts_with("IF"));
        assert!(guard_sql("create index i on t (a)".into(), true).starts_with("IF"));
    }

    #[test]
    fn statement_count_ignores_trigger_counts() {
        assert_eq!(statement_count(&[]), 0);
        assert_eq!(statement_count(&[1]), 1);
        // trigger inserted 5 audit rows, then the statement updated 1
        assert_eq!(statement_count(&[5, 1]), 1);
        // guard IF (0), then the statement
        assert_eq!(statement_count(&[0, 3]), 3);
    }
}
