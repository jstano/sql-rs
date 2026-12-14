# sql-rs

[![CI](https://github.com/jstano/sql-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/jstano/sql-rs/actions/workflows/ci.yml)

A simple async SQL wrapper for PostgreSQL, SQL Server and SQLite, modelled on the Java
`platform-spring-jdbc` library: named `:parameters`, fluent statements, row mapping,
a boolean mode, and closure-based transactions.

| Crate | Purpose |
| --- | --- |
| `sql-core` | `Executor`, `Query`, `Update`, `Transaction`, `Value`, `Row`, `Params`, `:name` rewriting |
| `sql-macros` | `#[derive(FromRow)]`, `#[derive(IntoParams)]`, `#[derive(SqlType)]` |
| `sql-postgres` | `PostgresConnection` + `PostgresPool` (tokio-postgres) |
| `sql-sqlserver` | `SqlServerConnection` + `SqlServerPool` (tiberius) |
| `sql-sqlite` | `SqliteConnection` + `SqlitePool` (rusqlite, bundled SQLite) |
| `sql-rs` | Facade re-exporting the above (features `postgres`, `sqlite`, `sqlserver`; none on by default; optional `time` and `json` add `time` crate and `serde_json` / `Json<T>` values) |

Turn on the databases you use:

```toml
[dependencies]
sql-rs = { version = "0.1", features = ["postgres"] }   # and/or "sqlserver", "sqlite"
```

```rust
use sql_rs::postgres::{PostgresManager, PostgresPool};
use sql_rs::{Executor, FromRow, IntoParams, params};

#[derive(FromRow, IntoParams)]
struct Item {
    id: i64,
    #[sql(rename = "name")]
    title: String,
}

let pool = PostgresPool::builder(PostgresManager::new("host=localhost user=postgres")).build()?;
let mut db = pool.get().await?;

// Named parameters, collections expand in `in (...)`, rows map via the derive.
let items: Vec<Item> = db
    .query("select id, name from item where id in (:ids) and active = :active")
    .param("ids", vec![1_i64, 2, 3])
    .param("active", true)
    .fetch_all()
    .await?;

// `#[derive(SqlType)]` makes a newtype (`struct UserId(i64);`) or a fieldless enum
// (text, or an integer with `#[repr(i32)]`) usable as a column and a parameter.
// `FromRow` also takes `rename_all`, `default`, `flatten` and `try_from`.

// Stream large results; scalars and tuples work too.
let mut rows = db.query_scalar::<i64>("select id from item").fetch();

// Transactions are guards: commit explicitly, or drop to roll back.
let mut tx = db.begin().await?;
tx.update("update item set name = :n where id = :id")
    .params(params! { "n" => "x", "id" => 1_i64 })
    .execute()
    .await?;
tx.commit().await?;
```

## Pooling

```rust
let manager = PostgresManager::new("host=db user=app sslmode=require").with_tls(tls);

let pool = PostgresPool::builder(manager)
    .max_size(16)                                   // default 10
    .min_idle(2)                                    // default none
    .idle_timeout(Duration::from_secs(300))         // default 10 min
    .max_lifetime(Duration::from_secs(1800))        // default 30 min
    .wait_timeout(Duration::from_secs(5))           // default 30s, also create/recycle
    .rollback_timeout(Duration::from_secs(5))       // default 30s
    .init_sql("set search_path to app")             // every new connection
    .after_connect(|conn| Box::pin(async move {     // arbitrary setup
        conn.update("set statement_timeout = '5s'").execute().await?;
        Ok(())
    }))
    .build()?;                                      // inside a Tokio runtime; does not connect yet
```

`tls` is any `tokio-postgres` TLS connector, such as the one from `postgres-native-tls`
or `tokio-postgres-rustls`. SQL Server takes its TLS settings from the connection
string. On SQL Server use `init_sql` for `SET` statements: a `SET` issued through
`update` does not outlive the call. A connection returned with a transaction open is
rolled back immediately.

### SQL Server connections

`SqlServerManager::new(ado_string)` or `SqlServerManager::from_config(tiberius::Config)`
(the config is cloned for each connection; `sql_rs::sqlserver::tiberius` is re-exported).

- **Azure SQL** redirects a login to the node serving the database; it is followed
  automatically (at most twice).
- **Named instances:** `Server=host\\INSTANCE` in an ADO string, or `Config::instance_name`.
  The instance is looked up through SQL Browser, a UDP request to port 1434 of the host
  (or to the config's port, if one is set), so that port must be reachable. A URL cannot
  hold a backslash; build the manager yourself and use `AnyManager::from(manager)`.
- **Azure AD:** `SqlServerManager::with_aad_token_provider(|| async { Ok(token) })` is
  called for every new connection, so the pool never uses an expired token (they last
  about an hour). Use `SqlServerConnection::connect_with_aad_token(config, token)` for a
  single connection. You supply the token (Azure SDK, managed identity, ...).
- **Windows authentication** is opt-in: feature `sqlserver-winauth` (SSPI, Windows) and
  `AuthMethod::Integrated`, or `Integrated Security=true` in an ADO string. On Unix,
  `sqlserver-gssapi` enables Kerberos `AuthMethod::Integrated`; it needs the system
  GSSAPI library (MIT Kerberos or Heimdal) and headers to build. NTLM with a user name
  and password on Unix (tiberius' `sspi-rs`) is not offered.

## SQLite

SQLite is meant mainly for tests. To use it only in yours:

```toml
[dev-dependencies]
sql-rs = { version = "0.1", features = ["sqlite"] }
```

```rust
use sql_rs::sqlite::{SqliteManager, SqlitePool};

let pool = SqlitePool::builder(SqliteManager::new("app.db"))
    .init_sql("pragma journal_mode = wal")
    .build()?;
```

- SQLite is bundled, so building needs a C compiler. It enforces foreign keys by default.
- Use a file with a pool: every connection to `":memory:"` is a separate database.
- Dates, times and UUIDs are stored as text, `DateTime<Utc>` as UTC and `DateTime<FixedOffset>` as RFC 3339 with its offset.
- Decimals are stored as numbers when a double holds them exactly, else as text. A
  `numeric` column still rounds long values to a double; use a `text` column to keep them.
- For a transaction that will write, use `begin_with` and
  `IsolationLevel::Serializable`: it takes the write lock at the start, where a plain
  `begin` can fail with "database is locked" at the first write.

## Choosing the database at runtime

`AnyConnection` and `AnyPool` pick the backend from a URL, so it can come from config
(only the enabled features are available):

```rust
use sql_rs::{AnyManager, AnyPool, Pool};

let pool: AnyPool = Pool::builder(AnyManager::from_url(&std::env::var("DATABASE_URL")?)?).build()?;
let mut db = pool.get().await?;   // implements `Executor`
// or, unpooled: AnyConnection::connect("sqlite::memory:").await?
```

- `postgres://user:pw@host:5432/db` (also `postgresql://`): passed to `tokio-postgres`; no TLS.
- `sqlite::memory:`, `sqlite:app.db`, `sqlite://app.db`, `sqlite:///abs/app.db`.
- `sqlserver://user:pw@host:1433/db?TrustServerCertificate=true` (also `mssql://`): becomes
  an ADO string; query parameters are appended as `key=value`, and values may be
  percent-encoded but not contain `;`.
- For TLS, the statement cache size and so on, build the backend's manager and convert
  it with `AnyManager::from(manager)`.

## Generated keys

```rust
let id: i64 = db
    .update("insert into item (name) values (:name)")
    .param("name", "apple")
    .execute_returning_key("id")
    .await?;
```

PostgreSQL and SQLite append `returning id`. SQL Server reads `SCOPE_IDENTITY()`, so there it
only works for `identity` columns; use a query with `output` for other keys.

## Transactions and executors

Everything hangs off the `Executor` trait, which connections, pooled connections and
transactions all implement, so `async fn f(db: &mut impl Executor)` works in or out of a
transaction. `tx.begin()` opens a savepoint.

Differences from the Java library: no `QuerySingleResult` (use
`query_scalar(..).fetch_one()`); `fetch_optional` errors on more than one row instead of
returning empty; an empty collection parameter is an error; no transaction timeout or
propagation modes (nesting is savepoints); enum and locale converters are not ported (bind
strings).

## Scripts and logging

`db.execute_script("create table ...; insert ...;").await?` runs several statements in one
round trip, without parameters (PostgreSQL simple query protocol, one SQL Server batch
without `GO`, SQLite `execute_batch`). Inside a transaction it is part of it.

Statements are logged through [`tracing`](https://docs.rs/tracing) with the target
`sql_rs`: `debug` with the SQL, parameter count (never the values), rows and elapsed time,
and `warn` for statements at least `set_slow_statement_threshold(..)` long (default 1s).

## Migrations

```rust
let migrator = Migrator::from_dir("migrations")?; // V1__create_users.sql, V2__add_index.sql
// or embedded: Migrator::from_files([("V1__a.sql", include_str!("../migrations/V1__a.sql"))])?
let report = migrator.run(&mut db).await?;
```

Flyway-style: integer versions only (no `V1_1`, no `R__`), a `sql_rs_migrations` history
table, a checksum per script (CRLF/LF agnostic) so an edited, missing or out-of-order
migration is an error (`ignore_missing`, `out_of_order` relax that), and one transaction
per migration. Concurrent migrators are serialised with an advisory lock on PostgreSQL and
SQL Server (SQLite: `BEGIN IMMEDIATE`). SQL Server scripts may use `GO` separator lines. A
leading `-- sql-rs: no-transaction` comment runs a script outside a transaction (`CREATE INDEX
CONCURRENTLY`, `VACUUM`). `migrator.status(&mut db)` lists applied and pending versions.

## Tests

```bash
cargo test --workspace
# Docker-backed integration tests (colima users: export DOCKER_HOST=unix://$HOME/.colima/default/docker.sock)
RUN_DOCKER_TESTS=1 cargo test -p sql-rs --test integration
RUN_DOCKER_TESTS=1 cargo test -p sql-rs --test integration -- --ignored   # SQL Server
```

## Minimum supported Rust version

The MSRV is **Rust 1.89** (edition 2024; `rusqlite` 0.44 sets the floor). CI checks it on every
change, and raising it is noted in the changelog.

## Changes

See [CHANGELOG.md](CHANGELOG.md), which lists breaking changes separately.
