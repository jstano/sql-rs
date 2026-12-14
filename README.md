# sql-rs

A simple async SQL wrapper for PostgreSQL, SQL Server and SQLite, modelled on the Java
`platform-spring-jdbc` library: named `:parameters`, fluent statements, row mapping,
a boolean mode, and closure-based transactions.

| Crate | Purpose |
| --- | --- |
| `sql-core` | `Executor`, `Query`, `Update`, `Transaction`, `Value`, `Row`, `Params`, `:name` rewriting |
| `sql-macros` | `#[derive(FromRow)]`, `#[derive(IntoParams)]` |
| `sql-postgres` | `PostgresConnection` + `PostgresPool` (tokio-postgres) |
| `sql-sqlserver` | `SqlServerConnection` + `SqlServerPool` (tiberius) |
| `sql-sqlite` | `SqliteConnection` + `SqlitePool` (rusqlite, bundled SQLite) |
| `sql-rs` | Facade re-exporting the above (features `postgres`, `sqlite`, `sqlserver`; none on by default) |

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
- Dates, times and UUIDs are stored as text, zoned timestamps as UTC.
- Decimals are stored as numbers when a double holds them exactly, else as text. A
  `numeric` column still rounds long values to a double; use a `text` column to keep them.
- For a transaction that will write, use `begin_with` and
  `IsolationLevel::Serializable`: it takes the write lock at the start, where a plain
  `begin` can fail with "database is locked" at the first write.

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

## Tests

```bash
cargo test --workspace
# Docker-backed integration tests (colima users: export DOCKER_HOST=unix://$HOME/.colima/default/docker.sock)
RUN_DOCKER_TESTS=1 cargo test -p sql-rs --test integration
RUN_DOCKER_TESTS=1 cargo test -p sql-rs --test integration -- --ignored   # SQL Server
```

## Changes

See [CHANGELOG.md](CHANGELOG.md), which lists breaking changes separately.
