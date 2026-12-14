//! Choosing the database at runtime: [`AnyConnection`], [`AnyManager`] and [`AnyPool`].
//!
//! A connection URL picks the backend by its scheme, so the database can come from
//! configuration. Only the backends whose cargo feature is enabled are available.
//!
//! | URL | Backend |
//! | --- | --- |
//! | `postgres://user:pw@host:5432/db`, `postgresql://...` | PostgreSQL, the URL is handed to `tokio-postgres` as is (no TLS; see below) |
//! | `sqlite::memory:`, `sqlite:path/app.db`, `sqlite://path/app.db`, `sqlite:///abs/app.db` | SQLite |
//! | `sqlserver://user:pw@host:1433/db?TrustServerCertificate=true`, `mssql://...` | SQL Server |
//!
//! SQL Server URLs are turned into an ADO.NET string: `host`, `port`, `user`, `password`
//! and the path (the database) become `Server=tcp:host,port;User Id=..;Password=..;
//! Database=..`, and every query parameter is appended as `key=value` (for example
//! `TrustServerCertificate=true`, `Encrypt=required`). Percent-escapes are decoded; a
//! decoded value must not contain `;`. To use an ADO string verbatim, build a
//! [`SqlServerManager`](crate::sqlserver::SqlServerManager) yourself.
//!
//! Anything the URL cannot express (PostgreSQL TLS, the statement cache size, SQL Server
//! `unicode_strings`) is set on the backend's own manager, which converts with
//! [`AnyManager::from`]; use [`AnyManager::with_boolean_mode`] for the boolean mode.
//!
//! ```ignore
//! let manager = AnyManager::from_url(&std::env::var("DATABASE_URL")?)?
//!     .with_boolean_mode(BooleanMode::YN);
//! let pool: AnyPool = Pool::builder(manager).max_size(8).build()?;
//! let mut db = pool.get().await?;
//! ```

use sql_core::{
    BooleanMode, ConnectionManager, Dialect, Error, Executor, Pool, Result, RowStream, TxState,
    Value,
};

#[cfg(feature = "postgres")]
use sql_postgres::{PostgresConnection, PostgresManager};
#[cfg(feature = "sqlite")]
use sql_sqlite::{SqliteConnection, SqliteManager};
#[cfg(feature = "sqlserver")]
use sql_sqlserver::{SqlServerConnection, SqlServerManager};

/// A pool over [`AnyManager`]: `Pool::builder(AnyManager::from_url(url)?)`.
pub type AnyPool = Pool<AnyManager>;

/// Expands to a `match` over the enabled variants; with no backend enabled the enum is
/// empty and the match proves it unreachable.
macro_rules! delegate {
    ($value:expr, $inner:ident => $body:expr) => {
        match $value {
            #[cfg(feature = "postgres")]
            Self::Postgres($inner) => $body,
            #[cfg(feature = "sqlite")]
            Self::Sqlite($inner) => $body,
            #[cfg(feature = "sqlserver")]
            Self::SqlServer($inner) => $body,
            #[cfg(not(any(feature = "postgres", feature = "sqlite", feature = "sqlserver")))]
            _ => match *$value {},
        }
    };
}

/// A connection to any of the enabled databases. It is an [`Executor`], so it works
/// everywhere a backend connection does.
// Connections are long-lived and usually pooled, so the size gap is not worth a Box.
#[allow(clippy::large_enum_variant)]
#[non_exhaustive]
pub enum AnyConnection {
    #[cfg(feature = "postgres")]
    Postgres(PostgresConnection),
    #[cfg(feature = "sqlite")]
    Sqlite(SqliteConnection),
    #[cfg(feature = "sqlserver")]
    SqlServer(SqlServerConnection),
}

impl AnyConnection {
    /// Connects to the database named by `url` (see the [module docs](self)).
    pub async fn connect(url: &str) -> Result<Self> {
        AnyManager::from_url(url)?.connect().await
    }

    /// Sets how boolean columns are read and written.
    #[allow(unused_variables)]
    pub fn with_boolean_mode(self, mode: BooleanMode) -> Self {
        match self {
            #[cfg(feature = "postgres")]
            Self::Postgres(c) => Self::Postgres(c.with_boolean_mode(mode)),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(c) => Self::Sqlite(c.with_boolean_mode(mode)),
            #[cfg(feature = "sqlserver")]
            Self::SqlServer(c) => Self::SqlServer(c.with_boolean_mode(mode)),
        }
    }
}

#[cfg(feature = "postgres")]
impl From<PostgresConnection> for AnyConnection {
    fn from(conn: PostgresConnection) -> Self {
        Self::Postgres(conn)
    }
}

#[cfg(feature = "sqlite")]
impl From<SqliteConnection> for AnyConnection {
    fn from(conn: SqliteConnection) -> Self {
        Self::Sqlite(conn)
    }
}

#[cfg(feature = "sqlserver")]
impl From<SqlServerConnection> for AnyConnection {
    fn from(conn: SqlServerConnection) -> Self {
        Self::SqlServer(conn)
    }
}

#[allow(unused_variables)]
impl Executor for AnyConnection {
    fn dialect(&self) -> Dialect {
        delegate!(self, c => c.dialect())
    }

    fn boolean_mode(&self) -> BooleanMode {
        delegate!(self, c => c.boolean_mode())
    }

    fn tx_state(&mut self) -> &mut TxState {
        delegate!(self, c => c.tx_state())
    }

    fn stream_rows(&mut self, sql: String, params: Vec<Value>) -> RowStream<'_> {
        delegate!(self, c => c.stream_rows(sql, params))
    }

    async fn run(&mut self, sql: String, params: Vec<Value>) -> Result<u64> {
        delegate!(self, c => c.run(sql, params).await)
    }

    async fn batch(&mut self, sql: &str) -> Result<()> {
        delegate!(self, c => c.batch(sql).await)
    }

    // Forwarded so SQL Server keeps its transaction guard on scripts.
    async fn script_batch(&mut self, sql: &str) -> Result<()> {
        delegate!(self, c => c.script_batch(sql).await)
    }
}

/// Opens and checks the [`AnyConnection`]s of an [`AnyPool`].
#[non_exhaustive]
pub enum AnyManager {
    #[cfg(feature = "postgres")]
    Postgres(PostgresManager),
    #[cfg(feature = "sqlite")]
    Sqlite(SqliteManager),
    #[cfg(feature = "sqlserver")]
    SqlServer(SqlServerManager),
}

impl AnyManager {
    /// Picks the backend from the scheme of `url` (see the [module docs](self)). Does
    /// not connect.
    pub fn from_url(url: &str) -> Result<Self> {
        match parse_url(url)? {
            Target::Postgres(config) => {
                #[cfg(feature = "postgres")]
                return Ok(Self::Postgres(PostgresManager::new(config)));
                #[cfg(not(feature = "postgres"))]
                return disabled("postgres", config);
            }
            Target::Sqlite(path) => {
                #[cfg(feature = "sqlite")]
                return Ok(Self::Sqlite(SqliteManager::new(path)));
                #[cfg(not(feature = "sqlite"))]
                return disabled("sqlite", path);
            }
            Target::SqlServer(ado) => {
                #[cfg(feature = "sqlserver")]
                return Ok(Self::SqlServer(SqlServerManager::new(ado)));
                #[cfg(not(feature = "sqlserver"))]
                return disabled("sqlserver", ado);
            }
        }
    }

    /// Sets the boolean mode of every connection this manager opens.
    #[allow(unused_variables)]
    pub fn with_boolean_mode(self, mode: BooleanMode) -> Self {
        match self {
            #[cfg(feature = "postgres")]
            Self::Postgres(m) => Self::Postgres(m.with_boolean_mode(mode)),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(m) => Self::Sqlite(m.with_boolean_mode(mode)),
            #[cfg(feature = "sqlserver")]
            Self::SqlServer(m) => Self::SqlServer(m.with_boolean_mode(mode)),
        }
    }
}

#[cfg(not(all(feature = "postgres", feature = "sqlite", feature = "sqlserver")))]
fn disabled<T>(backend: &str, _target: String) -> Result<T> {
    Err(Error::InvalidUrl(format!(
        "the `{backend}` feature of sql-rs is not enabled"
    )))
}

#[cfg(feature = "postgres")]
impl From<PostgresManager> for AnyManager {
    fn from(manager: PostgresManager) -> Self {
        Self::Postgres(manager)
    }
}

#[cfg(feature = "sqlite")]
impl From<SqliteManager> for AnyManager {
    fn from(manager: SqliteManager) -> Self {
        Self::Sqlite(manager)
    }
}

#[cfg(feature = "sqlserver")]
impl From<SqlServerManager> for AnyManager {
    fn from(manager: SqlServerManager) -> Self {
        Self::SqlServer(manager)
    }
}

impl ConnectionManager for AnyManager {
    type Connection = AnyConnection;

    async fn connect(&self) -> Result<AnyConnection> {
        match self {
            #[cfg(feature = "postgres")]
            Self::Postgres(m) => m.connect().await.map(AnyConnection::Postgres),
            #[cfg(feature = "sqlite")]
            Self::Sqlite(m) => m.connect().await.map(AnyConnection::Sqlite),
            #[cfg(feature = "sqlserver")]
            Self::SqlServer(m) => m.connect().await.map(AnyConnection::SqlServer),
            #[cfg(not(any(feature = "postgres", feature = "sqlite", feature = "sqlserver")))]
            _ => match *self {},
        }
    }

    #[allow(unreachable_patterns)]
    async fn check(&self, conn: &mut AnyConnection) -> Result<()> {
        match (self, conn) {
            #[cfg(feature = "postgres")]
            (Self::Postgres(m), AnyConnection::Postgres(c)) => m.check(c).await,
            #[cfg(feature = "sqlite")]
            (Self::Sqlite(m), AnyConnection::Sqlite(c)) => m.check(c).await,
            #[cfg(feature = "sqlserver")]
            (Self::SqlServer(m), AnyConnection::SqlServer(c)) => m.check(c).await,
            _ => Err(Error::InvalidUrl(
                "connection does not belong to this manager".into(),
            )),
        }
    }

    #[allow(unreachable_patterns)]
    fn is_closed(&self, conn: &mut AnyConnection) -> bool {
        match (self, conn) {
            #[cfg(feature = "postgres")]
            (Self::Postgres(m), AnyConnection::Postgres(c)) => m.is_closed(c),
            #[cfg(feature = "sqlite")]
            (Self::Sqlite(m), AnyConnection::Sqlite(c)) => m.is_closed(c),
            #[cfg(feature = "sqlserver")]
            (Self::SqlServer(m), AnyConnection::SqlServer(c)) => m.is_closed(c),
            _ => true,
        }
    }
}

/// The backend a URL names, with the string its driver takes. Independent of features.
#[derive(Debug, PartialEq)]
#[allow(dead_code)]
enum Target {
    Postgres(String),
    Sqlite(String),
    SqlServer(String),
}

fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidUrl(message.into())
}

fn parse_url(url: &str) -> Result<Target> {
    let (scheme, rest) = url
        .split_once(':')
        .ok_or_else(|| invalid("expected `scheme:...`, such as `postgres://` or `sqlite:`"))?;
    match scheme.to_ascii_lowercase().as_str() {
        "postgres" | "postgresql" => Ok(Target::Postgres(url.to_string())),
        "sqlite" => {
            let path = rest.strip_prefix("//").unwrap_or(rest);
            if path.is_empty() {
                return Err(invalid("sqlite URL has no path (use `sqlite::memory:`)"));
            }
            Ok(Target::Sqlite(path.to_string()))
        }
        "sqlserver" | "mssql" => sqlserver_ado(rest).map(Target::SqlServer),
        other => Err(invalid(format!(
            "unknown scheme `{other}` (expected postgres, postgresql, sqlite, sqlserver or mssql)"
        ))),
    }
}

/// Turns the part of a SQL Server URL after `scheme:` into an ADO.NET string.
fn sqlserver_ado(rest: &str) -> Result<String> {
    let rest = rest.strip_prefix("//").ok_or_else(|| {
        invalid("expected `sqlserver://[user[:password]@]host[:port][/database]`")
    })?;
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (authority, database) = rest.split_once('/').unwrap_or((rest, ""));
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((userinfo, hostport)) => (Some(userinfo), hostport),
        None => (None, authority),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((host, port)) if !host.ends_with(']') || host.starts_with('[') => (host, Some(port)),
        _ => (hostport, None),
    };
    if host.is_empty() {
        return Err(invalid("sqlserver URL has no host"));
    }
    if let Some(port) = port
        && port.parse::<u16>().is_err()
    {
        return Err(invalid("sqlserver URL has an invalid port"));
    }

    let mut pairs: Vec<(String, String)> = Vec::new();
    let server = match port {
        Some(port) => format!("tcp:{},{port}", decode(host)?),
        None => format!("tcp:{}", decode(host)?),
    };
    pairs.push(("Server".into(), server));
    if let Some(userinfo) = userinfo {
        let (user, password) = userinfo.split_once(':').unwrap_or((userinfo, ""));
        pairs.push(("User Id".into(), decode(user)?));
        if !password.is_empty() {
            pairs.push(("Password".into(), decode(password)?));
        }
    }
    if !database.is_empty() {
        pairs.push(("Database".into(), decode(database)?));
    }
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        pairs.push((decode(key)?, decode(value)?));
    }

    let mut ado = String::new();
    for (key, value) in pairs {
        if key.contains([';', '=']) || value.contains(';') {
            return Err(invalid(format!(
                "sqlserver URL value for `{key}` contains `;` or `=`, which an ADO string cannot carry"
            )));
        }
        ado.push_str(&format!("{key}={value};"));
    }
    Ok(ado)
}

/// Percent-decodes a URL component (`+` is left alone).
fn decode(s: &str) -> Result<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or_else(|| invalid("bad percent-escape in URL"))?;
            out.push(hex);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| invalid("URL is not valid UTF-8 after decoding"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemes() {
        let pg = "postgres://u:p@h/db";
        assert_eq!(parse_url(pg).unwrap(), Target::Postgres(pg.into()));
        assert!(matches!(
            parse_url("PostgreSQL://h").unwrap(),
            Target::Postgres(_)
        ));
        assert_eq!(
            parse_url("sqlite::memory:").unwrap(),
            Target::Sqlite(":memory:".into())
        );
        assert_eq!(
            parse_url("sqlite:app.db").unwrap(),
            Target::Sqlite("app.db".into())
        );
        assert_eq!(
            parse_url("sqlite://rel/app.db").unwrap(),
            Target::Sqlite("rel/app.db".into())
        );
        assert_eq!(
            parse_url("sqlite:///abs/app.db").unwrap(),
            Target::Sqlite("/abs/app.db".into())
        );
        assert!(parse_url("sqlite:").is_err());
        assert!(parse_url("mysql://h").is_err());
        assert!(parse_url("nonsense").is_err());
    }

    #[test]
    fn sqlserver_urls() {
        assert_eq!(
            parse_url("sqlserver://sa:p%40ss%28w%29@localhost:1433/master?TrustServerCertificate=true")
                .unwrap(),
            Target::SqlServer(
                "Server=tcp:localhost,1433;User Id=sa;Password=p@ss(w);Database=master;TrustServerCertificate=true;"
                    .into()
            )
        );
        assert_eq!(
            parse_url("mssql://db.example.com").unwrap(),
            Target::SqlServer("Server=tcp:db.example.com;".into())
        );
        assert!(parse_url("sqlserver://u:a%3Bb@h").is_err());
        assert!(parse_url("sqlserver://h:notaport").is_err());
        assert!(parse_url("sqlserver://@/db").is_err());
        assert!(parse_url("sqlserver:host").is_err());
    }

    #[test]
    fn errors_hide_the_password() {
        let err = parse_url("sqlserver://u:secret%3B@h")
            .unwrap_err()
            .to_string();
        assert!(!err.contains("secret"), "{err}");
    }
}
