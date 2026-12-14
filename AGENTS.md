# AGENTS.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commit Policy

**DO NOT commit code changes without explicit user approval.**

When you complete implementation work:
1. Verify that tests pass
2. Summarize what was implemented
3. Wait for user confirmation before creating a commit

This ensures the user has the final say on what gets committed to the repository.

---

## Project Overview

sql-rs is a Rust workspace providing a simple async SQL wrapper for PostgreSQL, SQL Server and SQLite, modelled on the Java `platform-spring-jdbc` library (`NamedParameterJdbcTemplate` style):
- `:name` parameters rewritten to the dialect's positional placeholders
- Fluent `Query` / `Update` statements, row mapping via `FromRow`
- Streaming results, transactions as RAII guards (savepoints when nested)
- A `BooleanMode` (Native, `Y`/`N`, `Yes`/`No`) for legacy boolean columns
- Connection pooling via bb8, with session setup and PostgreSQL TLS

Supported databases: PostgreSQL (tokio-postgres), SQL Server (tiberius), SQLite (rusqlite, bundled). sqlx is intentionally not used because it dropped SQL Server support.

## Build & Test Commands

```bash
# Build entire workspace
cargo build --workspace

# Run all tests (Docker-backed integration tests skip themselves without RUN_DOCKER_TESTS)
cargo test --workspace

# Run tests for a specific crate
cargo test -p sql-core

# Run a single test
cargo test lists_expand -p sql-core

# Lint / format (keep both clean, with warnings denied)
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all

# Docker-backed integration tests (PostgreSQL)
RUN_DOCKER_TESTS=1 cargo test -p sql-rs --test integration

# Colima users: testcontainers does not find the socket on its own
export DOCKER_HOST=unix://$HOME/.colima/default/docker.sock

# SQL Server integration test (ignored by default, see Testing)
RUN_DOCKER_TESTS=1 cargo test -p sql-rs --test integration -- --ignored

# Generate documentation (CI builds it with RUSTDOCFLAGS="-D warnings"; keep it warning-free)
cargo doc --workspace --open

# Generate code coverage (macOS)
cargo make coverage
```

**CI** (`.github/workflows/ci.yml`, GitHub Actions, ubuntu-latest): `check` (fmt, clippy with and without `--all-features`, `cargo test --workspace`, docs with `-D warnings`), `features` (`sql-rs` with no features and each backend alone), `msrv` (`cargo check --workspace --all-features` on 1.89), `postgres` (Docker tests, `RUN_DOCKER_TESTS=1`) and `sqlserver` (the `#[ignore]`d SQL Server tests). It runs only when started by hand (`workflow_dispatch`: the Actions tab or `gh workflow run ci.yml`); push, pull request and schedule triggers are disabled for now.

**MSRV: 1.89**, set once as `rust-version` in `[workspace.package]` and inherited by every crate. Edition 2024 needs 1.85 and let-chains 1.88, but `rusqlite` 0.44 (and `uuid` 1.29) need 1.89, so that is the floor. Verify with `cargo +1.89 check --workspace --all-features --all-targets`. When raising it, change `Cargo.toml`, the `msrv` job (the toolchain tag and the job name) and the README together.

## Architecture

### Workspace Structure

```
sql-core       → Executor trait, Query/Update, Transaction, Value, Row, Params, :name rewriting, Migrator
sql-macros     → #[derive(FromRow)], #[derive(IntoParams)], #[derive(SqlType)] (proc-macro)
sql-postgres   → PostgresConnection, PostgresManager/PostgresPool (tokio-postgres)
sql-sqlserver  → SqlServerConnection, SqlServerManager/SqlServerPool (tiberius)
sql-sqlite     → SqliteConnection, SqliteManager/SqlitePool (rusqlite, one thread per connection)
sql-rs         → Facade re-exporting the above (features: postgres, sqlite, sqlserver; none by default; plus `time` and `json`, which turn on the sql-core features of the same name), plus AnyConnection/AnyManager/AnyPool (any.rs); integration tests live here
```

Users depend on `sql-rs`. The derive macros emit paths under `::sql_rs` (override with `#[sql(crate = "...")]`), so code inside the workspace that uses them must go through the facade.

### Data Flow

```
sql.query("... :name ...").param(..)
  → Params (+ BooleanMode applied)
  → rewrite_named_parameters → "... $1 ..." / "... @P1 ..." + Vec<Value>
  → Executor::stream_rows / run   (backend: Value → driver types)
  → Row (column names + Vec<Value>) → FromRow → T
```

### Core Abstractions (`sql-core/src/`)

- **`Executor`** (`executor.rs`) - the central trait, implemented by backend connections, `PooledConnection` and `Transaction`. Backends implement only the required `#[doc(hidden)]` methods: `dialect`, `boolean_mode`, `tx_state`, `stream_rows`, `run`, `batch`. Everything user-facing (`query`, `query_map`, `query_scalar`, `update`, `execute_script`, `begin`, `begin_with`) is a provided method. Write application code as `async fn f(db: &mut impl Executor)` so it works in or out of a transaction. Native async-fn-in-trait is used, so the trait is **not** dyn-compatible; stay generic.
- **`Value`** (`value.rs`) - backend-agnostic parameter/column value. `From<T> for Value` for binding (`None::<T>` → `Value::TypedNull(NullKind)`, which needs `T: ValueType`; a user type opts in with `impl ValueType for MyType {}` and gets an untyped NULL; rows read back always use plain `Value::Null`; `Vec<T>` → list, `Array<T>` → `Value::Array` (one parameter, PostgreSQL only; `None::<Array<T>>` is `TypedNull(NullKind::Array)`; `BooleanMode` applies to its elements), `Vec<u8>` → bytes; there is deliberately no `From<u8>`: it would turn `Vec<u8>` into a list, so bind a byte as `i16::from(x)`; `i8` → `I16`, `u16` → `I32`, `u64`/`usize` → `I64` when it fits else a lossless `Decimal` (no unsigned 64-bit in any database; a `bigint` column rejects the big case, a `numeric(20,0)` takes it; the NULL is `I64`); `u64` reads `Decimal` and text too, since SQLite keeps a big number as text; `Value::DateTimeOffset(DateTime<FixedOffset>)` is `datetimeoffset`, and `DateTime<Utc>`/`DateTime<FixedOffset>` read each other's variants. Optional sql-core features, each in its own file so the backends do not change: `time` (`value_time.rs`: `time::Date`/`Time`/`PrimitiveDateTime`/`OffsetDateTime` convert exactly to the chrono variants, no variants of their own) and `json` (`value_json.rs`: JSON is `Value::Text` holding the serialised document, so every backend and the existing json/jsonb text reading are unchanged; `serde_json::Value` converts both ways, `Json<T>` reads any `DeserializeOwned` and has no `Into<Value>` because serialising can fail: use `Json::to_value()`), `TryFrom<Value> for T` for reading (numeric widening with range checks, lenient `bool` that reads every `BooleanMode` form). Reading a collection: `TryFrom<Value> for Array<T>` (accepts `Array` and `List`; `Array<Option<T>>` for NULL elements; deliberately not `Vec<T>`, which would conflict with `Vec<u8>` = bytea). `Interval` (months/days/microseconds, `Value::Interval`) and `IpNetwork` (address + prefix, `Value::Inet`, used for both `inet` and `cidr`; `IpAddr` converts when the prefix is full length) live in `special.rs`; SQL Server/SQLite store `Inet` as text and reject `Interval`.
- **`Params` / `IntoParams` / `params!`** (`params.rs`) - named parameter set (later binding of a name wins). `BooleanMode` is applied when a statement runs, not when a value is bound.
- **`rewrite_named_parameters`** (`named.rs`) - scans SQL, skipping `'...'`, `"..."`, `[...]` (SQL Server, SQLite), `--`, `/* */` and `::`; on PostgreSQL also `$$...$$` / `$tag$...$tag$`, `E'...'`, and a `:` that follows an identifier character, digit or `)` (`arr[1:n]`, `arr[array_lower(arr, 1):n]`). A name must start with a letter or `_`, so `arr[:2]` / `arr[:]` are slices on every dialect. `arr[:n]` (colon right after `[`, then a name) is deliberately still a parameter, since indexing by a parameter is common; spell the lower bound out instead. A repeated name binds once and reuses the placeholder; a `Value::List` expands to `$2, $3, ...`; an empty list is an error rather than `in ()`. A `Value::Array` is one placeholder, so `any(:ids)` has no size limit and an empty array is valid. After rewriting, a statement with more placeholders than `Dialect::max_parameters()` (PostgreSQL 65,535; SQL Server 2,098, because tiberius' `@stmt` and `@params` use two of `sp_executesql`'s 2,100; SQLite 32,766, the bundled 3.55 default) fails with `Error::TooManyParameters` before it is sent. Every statement path, including `execute_batch`, goes through this check.
- **`Error`** (`error.rs`) - `Error::Database(Box<DatabaseError>)` is an error the server reported; `Error::Driver` is anything else from the driver (I/O, config, binding, `AbortedTransaction`, SQLite's "already rolled back"). `DatabaseError` has `message`, `code` (SQLSTATE on PostgreSQL, error number as text on SQL Server, extended result code as text on SQLite), `number`, `constraint`, `table`, `column`, a `DatabaseErrorKind` and the driver error as `source()`; `Error::is_unique_violation` / `is_foreign_key_violation` / `is_serialization_failure` / `is_deadlock` are false for non-`Database` errors. Each backend has an `error.rs` that classifies (`db_error` / `sqlite_error`); use it wherever a driver error is mapped, so new call sites stay structured. SQL Server classifies by number (2627/2601 unique, 547 FK vs CHECK by message, 515 not null, 1205 deadlock, 3960/3961 serialization) and parses names out of the English message (best effort). SQLite maps `SQLITE_BUSY` / `SQLITE_LOCKED` to `SerializationFailure` (retry the transaction) and parses table/column from `UNIQUE` / `NOT NULL` messages and the name from `CHECK` ones; it has no deadlock kind.
- **`Row` / `FromRow`** (`row.rs`, `from_row.rs`) - `Row::try_get` clones, `Row::take` moves the value out (leaves NULL). `FromRow::from_row(&mut Row)` uses `take`. Tuples up to 6 implement `FromRow` by position. The derive also overrides the hidden `FromRow::from_row_planned`: `Query` keeps one opaque `ColumnPlan` per stream, and the derive resolves its field names to column positions once per result set (rebuilt when the row's column `Arc` changes, as on each SQL Server result set), then reads fields with `Row::take_planned`. Errors still name the column and a missing one is `NoSuchColumn(name)`. Hand-written impls, tuples and closures are unaffected.
  - Derive attributes (`sql-macros/src/lib.rs` docs list them): container `rename_all` (serde's rule set, `case.rs`; `lowercase`/`UPPERCASE` only change case and keep underscores; a field `rename` wins) and `crate`; field `rename`, `skip`, `default`, `flatten`, `try_from = "Type"`. `default` means a *missing column* (`NoSuchColumn`) only: a present NULL converts normally. `try_from` reads the column as `Type`, then `TryFrom<Type>`; a failure is `Error::Conversion { column, from: "Type", to: "Field" }` and drops the cause, so values never reach messages. `flatten` calls the nested type's `from_row_planned` with `ColumnPlan::child(n)` (the n-th flatten field), a sub-plan that does its own `Arc::ptr_eq` check, so it rebuilds whenever the row's columns change, independent of the parent. Nested types share the row, so two flattened types that read the same column name conflict (`take` leaves NULL). `IntoParams` honours `rename_all`, `rename`, `skip` and `flatten` (`Params::extend`) and ignores the read-only ones.
  - `#[derive(SqlType)]` (`sql_type.rs`) implements `From<T> for Value`, `TryFrom<Value> for T` and `ValueType` for a one-field tuple struct (delegates to the inner type, whose `NULL` it reuses; conversion errors are re-targeted to the newtype's name with `Error::with_target`) and for unit-variant enums: text (variant name / `rename` / `rename_all`) or integer (`#[sql(repr = "i16"|"i32"|"i64"|"u32")]`, or a `#[repr(..)]` of those; discriminants via `as`; reads accept any integer `Value` and compare as `i64`). Unknown text / discriminant is `Error::Conversion` naming the enum and the value's *kind*, never its contents. The enum's `ValueType::NULL` is `TypedNull(Text)` or the repr's kind. Named `SqlType` (not `Type`) to avoid clashing with `sqlx::Type` and user types called `Type`. PostgreSQL enum types work through the text path (`PgParam` adapts text to the enum type).
- **`Query` / `Update`** (`statement.rs`) - `#[must_use]` builders. `Query::fetch()` is the primitive (a lazy `Stream`); `fetch_all`/`fetch_optional`/`fetch_one` are built on it. `Update::execute_batch` runs once per `IntoParams` item. `Executor::bulk_insert(table)` (`bulk.rs`, `BulkInsert`) builds multi-row `insert into t (cols) values (...), (...)` statements directly with the dialect's placeholders (not through the `:name` rewriter), chunked to stay under the parameter limit (PostgreSQL 65,535, SQLite 32,766, SQL Server 2,000 as a margin below 2,100) and SQL Server's 1,000-row `values` limit. Columns are explicit; each row is an `IntoParams`. More than one chunk runs in `begin()` (a savepoint inside a caller's transaction), so it is all or nothing; one chunk is a single statement. Table and column names are raw SQL. `Update::execute_returning_key` extends an insert via `Dialect::returning_key_sql` (`returning col`, unquoted / `SCOPE_IDENTITY()`).

`execute_script(sql)` flushes, then runs `script_batch`, a `#[doc(hidden)]` provided method that defaults to `batch` (wrappers `Transaction` / `PooledConnection` must forward it). SQL Server overrides it to prepend the `@@TRANCOUNT` guard inside a transaction, which `batch` cannot carry because it sends BEGIN / COMMIT / ROLLBACK. Scripts take no parameters and must not contain transaction control inside a `Transaction`.

### Logging (`sql-core/src/trace.rs`)

Every statement ends in one `tracing` event with target `sql_rs`: `debug!`, or `warn!` when it took at least `set_slow_statement_threshold` (process-wide atomic, default 1s, `None` disables). Fields: `kind`, `sql` (rewritten), `params` (a count; never log values, they may be secrets), `rows`, `elapsed_ms`, `error`. A `Tracker` logs from `Drop`, so a dropped future or stream is logged too (message "dropped before it finished"). It is inert and allocation-free when neither level is enabled for the target. Transaction control statements (begin, savepoint, commit, release, rollback, isolation restore) are traced as well. Tests capture events with a custom `Subscriber` installed globally (thread-local defaults race on callsite registration).

### Transactions (`sql-core/src/transaction.rs`)

`db.begin().await?` returns a `Transaction` guard that is itself an `Executor`. End it with `commit()` / `rollback()`; dropping it rolls back. `tx.begin()` opens a savepoint.

- Each connection owns a `TxState` (depth, pending rollback, isolation flag) exposed via `Executor::tx_state`; the `Transaction` delegates to the underlying connection's state.
- `Drop` cannot be async, so a dropped guard records `pending_rollback` and the rollback is sent lazily by `flush()`, which `Query`/`Update`/`begin` call before every statement. `reset_transaction()` does the same for pool recycling.
- `begin()` records the rollback as pending *before* sending `BEGIN`, so a dropped `begin` future cannot leave an untracked transaction. On SQL Server that connection is then unusable (tiberius loses the transaction descriptor) and the pool replaces it.
- Dialect specifics live on `Dialect` as private helpers: PostgreSQL uses `BEGIN [ISOLATION LEVEL ..]` / `SAVEPOINT` / `RELEASE` / `ROLLBACK TO`; SQL Server uses `BEGIN TRANSACTION` / `SAVE TRANSACTION` / `ROLLBACK TRANSACTION name`, has no release, and its isolation level is session-scoped. When a transaction sets one, the begin batch first saves the session's current level (`sys.dm_exec_sessions.transaction_isolation_level`) with `sp_set_session_context` (key `sql_rs_isolation`), and the restore batch after the outermost transaction reads it back via `SESSION_CONTEXT`, so a level set through `init_sql` survives (0 / unset means READ COMMITTED). Needs SQL Server 2016+.
- `IsolationLevel::Snapshot`: SQL Server `SNAPSHOT` (database needs `ALLOW_SNAPSHOT_ISOLATION ON`), PostgreSQL `REPEATABLE READ`, SQLite plain `BEGIN`.
- Not supported (vs. Spring): propagation modes other than "nest as savepoint", transaction timeouts.

### Choosing the database at runtime (`sql-rs/src/any.rs`)

`AnyConnection` is an enum over the backend connections (each variant behind its feature, `#[non_exhaustive]`, empty with no feature) that implements `Executor` by delegating every hidden method through the `delegate!` macro. `AnyManager` (enum of the backend managers, `From<XManager>` for each) implements `ConnectionManager`; `AnyPool = Pool<AnyManager>`. `AnyConnection::connect(url)` / `AnyManager::from_url(url)` choose by scheme: `postgres://` / `postgresql://` (passed to tokio-postgres as is, no TLS), `sqlite::memory:` / `sqlite:path` / `sqlite://path`, `sqlserver://` / `mssql://` (turned into an ADO string: `Server=tcp:host,port;User Id;Password;Database` plus every query parameter as `key=value`, percent-decoded, `;` rejected). Unknown scheme or a disabled feature is `Error::InvalidUrl`. Anything the URL cannot express (TLS, statement cache, `unicode_strings`) is set on the backend manager and converted with `AnyManager::from`. URL parsing is feature-independent (`parse_url`, unit-tested); the feature check happens when the manager is built.

### Migrations (`sql-core/src/migrate.rs`)

Flyway-style versioned migrations. `Migrator::from_dir` (files `V<int>__<description>.sql`; dotted versions and `R__` files are rejected), `Migrator::from_files([(name, include_str!(..))])` for embedding, or `Migrator::new(vec![Migration::new(..)])`. `run(&mut impl Executor)` validates, then applies pending versions in order; `status` lists applied/pending without writing.

- History table `sql_rs_migrations` (configurable, unquoted identifier so only `[A-Za-z0-9_.]`): `version, description, checksum, applied_at, execution_ms, success`. `success` is an integer (0/1), not a boolean, so a `BooleanMode` of `Y`/`N` cannot corrupt it.
- Checksum is FNV-1a 64 over the script with `\r\n` folded to `\n` (a leading BOM is stripped). The value is pinned by a unit test; never change the algorithm.
- Validation (all before anything is applied): an applied row with `success = 0`, a changed checksum, a missing source (`ignore_missing`) and a pending version below the highest applied (`out_of_order`) are `Error::Migration`.
- Each migration is `begin` -> script -> history insert -> `commit`, and rechecks the history inside the transaction. A script marked `-- sql-rs: no-transaction` (leading comment, or `Migration::no_transaction`) runs bare; a failure is recorded as a `success = 0` row and later runs refuse until it is deleted by hand. On PostgreSQL such a script is one simple-query message, so it must be a single statement (`CREATE INDEX CONCURRENTLY`).
- SQL Server scripts are split on lines that are only `GO` (any case, no count argument) and sent batch by batch; `GO` inside a string or block comment is split too.
- Concurrency lives on `Dialect` helpers (`migration_lock_sql`): PostgreSQL `pg_advisory_lock(fnv(table))`, SQL Server `sp_getapplock` (Session owner, no timeout), both taken before the history table is created and released on every path. SQLite has no lock: each migration uses `BEGIN IMMEDIATE`, so a competing migrator waits for the busy timeout and may fail with `SQLITE_BUSY`.

### Pooling (`sql-core/src/pool.rs`)

`Pool<M>` / `PooledConnection<M>` wrap `bb8`; bb8 types stay private. Backends implement `ConnectionManager` (`connect`, `check`, `is_closed`), and a private `Adapter` turns that into `bb8::ManageConnection`, adding `init_sql` / `after_connect` session setup, timeouts and transaction reset.

- Builder defaults: `max_size` 10, no `min_idle`, idle timeout 10 min, max lifetime 30 min, wait/create/recycle/rollback timeouts 30s, `test_on_check_out` true (`check` on every `get`; `false` skips it, so a silently dead socket is handed out; `check_after_idle(d)` runs it only for connections idle at least `d`, tracked by `has_broken` stamping `TxState` when a connection comes back). bb8's reaper runs at least every 30s (more often if a lifetime is shorter).
- bb8 does not return connection errors from `get`, so the adapter keeps the last one and `Error::PoolTimeout` carries it.
- Dropping a `PooledConnection` with transaction state (`TxState::is_dirty`) spawns the rollback immediately; `has_broken` discards the connection if it is still dirty (failed, timed out, or no runtime).
- bb8 is always built with `test_on_check_out(true)`; the adapter itself skips `ConnectionManager::check` when the option is off, so `is_valid` (transaction reset, then check, then the `before_acquire` hook) runs on every checkout. Keep it that way: with bb8's flag off the reset and the hook would not run.
- Hooks return `Result<bool>` (`Ok(false)` / `Err` discards the connection). `before_acquire` runs last in `is_valid` (an `Ok(false)` becomes `Error::ConnectionRejected`, which bb8 turns into "try another"; it is bounded by `recycle_timeout`). `after_release` runs in the same spawned task as the drop-rollback: rollback first, hook only if that succeeded, all within `rollback_timeout`. The task is spawned whenever a hook is set, not only for dirty connections, and a failure, timeout or missing runtime calls `TxState::mark_discard`, which `has_broken` honours. The connection goes back to bb8 only after the hook, so it is not idle meanwhile.
- Closing: `close()` takes the bb8 pool out of `Pool::inner` and returns at once. `close_and_wait()` also waits for `Leases`: every `get` takes a `Lease` (under the same lock `close` takes the pool with), the lease moves into the drop task and is released after the connection is back in bb8, so the wait covers the rollback, `after_release`, and `get`s already in flight. It then drops the held bb8 handle, which frees the idle connections. It never returns while a `PooledConnection` is alive.
- `Adapter::connect` boxes the connect future: tiberius' is large and overflows a 2 MiB thread stack in debug builds otherwise. Keep it boxed.
- For the same reason `flush` boxes its rarely taken rollback path, and every `trace::traced(.., Box::pin(exec.batch(..)))` call boxes the backend future: in debug builds each wrapper layer holds its own copy of an inline future, which made SQL Server's `begin` future ~7 KB and overflowed the integration test's stack. Keep them boxed.
- Unit tests use a fake manager and need no database.

### Backends

**PostgreSQL** (`sql-postgres`):
- `convert.rs`: parameters are binary, so every `PgParam` arm must convert to the server's type or fail (use `to_sql_checked`, never a bare `to_sql` for an unchecked type).
- `PgParam` implements `ToSql` and adapts a `Value` to whatever type the server inferred (an `i32` binds to `bigint`, a string to `uuid`, a naive datetime to `timestamptz` as UTC; a `DateTimeOffset` binds as its instant, to `timestamp` as UTC; `timestamptz` is still read as `DateTimeUtc`). `read_value` maps result column types back to `Value`: enums, json and jsonb are read as text, domains as their base type; unsupported types (ranges, geometric types, ...) return `Error::UnsupportedType`. `interval` and `inet`/`cidr` use their binary wire formats, implemented by hand in `sql-core/src/special.rs` (`Interval::to_be_bytes`, `IpNetwork::to_pg_bytes`); text also binds to `inet`/`cidr`. Text binds to jsonb by prefixing the version byte.
- `Value::Array` binds through the `&[PgParam]` array `ToSql` impl: each element is adapted to the element type of the array type the server inferred (`Kind::Array`), so an `Array<i32>` binds to `bigint[]` and text to `uuid[]`; NULL elements work, nested arrays and non-array parameter types are errors. Array columns are read by `decode_array` (own parser of the binary format, elements go through `decode`, so NULL elements and every readable element type work): `Value::Array`, multi-dimensional arrays nest, lower bounds are dropped, an empty array is `Value::Array(vec![])`.
- Placeholders `$n`. `stream_rows` uses `Client::query_raw`.
- `batch` sends a bare `COMMIT` as `SELECT 1; COMMIT`. In a failed transaction PostgreSQL answers `COMMIT` with a `ROLLBACK` and no error, and tokio-postgres does not expose the command tag. The `SELECT` fails with 25P02 instead, and the simple-query protocol skips the `COMMIT`, so `commit()` returns an error. Don't simplify this back to `batch_execute("COMMIT")`.
- Statement cache (`cache.rs`): `stream_rows` and `run` prepare through a per-connection LRU of `Statement`s keyed by SQL text (default 100; `with_statement_cache_capacity` on `PostgresConnection` and `PostgresManager`, 0 disables). `batch` stays on the simple query protocol. After DDL a cached statement can fail with 0A000 (`cached plan must not change result type`) or 42704; that evicts the entry, and outside a transaction (`tx.in_transaction()` false) the statement is prepared again and retried once. Inside a transaction the error has already aborted it, so it is returned as is.
- Pool check: rejects a closed client, then probes with `simple_query("")` so a silently dead socket is not handed out. TLS: `PostgresManager::with_tls` takes any `MakeTlsConnect` (type-erased into a connect closure); the default is `NoTls`.

**SQL Server** (`sql-sqlserver`):
- `convert.rs`: `bind` maps `Value` to tiberius `IntoSql` types; `read_value` maps `ColumnData` back (`tinyint` → `I16`; `datetimeoffset` ↔ `DateTimeOffset`, keeping the offset; `xml` → `Text`; `money` / `smallmoney` → `Decimal` with 4 decimals: tiberius decodes money to `f64` before we see it, so `read_row` checks the column type and rounds `f * 1e4` back to the scaled integer, which is exact below 2^51 scaled units (about 225 billion; all of `smallmoney`) and only nearest-`f64` (off by up to about 0.1) toward the `money` extremes). `Value::Null` binds as nvarchar NULL; `Value::TypedNull(kind)` binds `Option::<matching type>::None`.
- Placeholders `@Pn`. `stream_rows` iterates `Query::query(..)` items, yielding rows from every result set, each with its own result set's column names. `run` returns the last row count (the statement's own; trigger counts come before it). `batch` uses `simple_query` so `BEGIN TRANSACTION` is not wrapped in `sp_executesql`.
- Inside a transaction, `run` / `stream_rows` prefix statements with `IF @@TRANCOUNT = 0 THROW ...` so that work after a server-side rollback (deadlock, `XACT_ABORT`) fails instead of autocommitting. Statements that must start a batch (`CREATE VIEW/PROC/...`) are left unguarded.
- SQL Server will not convert an nvarchar NULL to `varbinary`, so `None::<T>` binds as a typed NULL (`Value::TypedNull`); only a hand-built `Value::Null` is nvarchar.
- Tiberius uses `futures_io` traits, so the connection is generic over `futures_util::io::{AsyncRead, AsyncWrite}`; the default stream is `Compat<TcpStream>`.
- `with_unicode_strings(false)` (also on `SqlServerManager`; default true) binds strings as `varchar` (JDBC `sendStringParametersAsUnicode=false`) so indexed `varchar` columns get seeks. tiberius 0.13 can only send `nvarchar` parameters, so `varchar.rs` rewrites each `@Pn` bound to a non-null `Value::Text` into `CAST(@Pn AS varchar(8000))` (`varchar(max)` above 8000 bytes), skipping strings, quoted identifiers and comments, then `guard_sql` runs on the result (both in `stream_rows` and `run`). Characters outside the database code page are lost; the cast uses the database default collation; a cast string can't be a stored procedure argument (`exec p @P1`). Not available through the ADO string.
- Pool check: a `SELECT 1` probe (tiberius cannot tell if the socket died). TLS is configured in the connection string or `Config`.
- `connect.rs`: `connect_with` goes through `follow_routing` (generic over an injectable connect function, unit-tested): a `tiberius::Error::Routing` (Azure SQL) reconnects to its host/port, at most `MAX_REDIRECTS` (2) times; redirected attempts dial plainly. The first attempt uses tiberius' `SqlBrowser::connect_named` (feature `sql-browser-tokio`, always on): with a `Config` instance name it asks SQL Browser over UDP 1434 (or the config's port), otherwise it is a plain connect. Config has no getter for the instance name, so there is no separate branch. `connect_tcp` boxes the whole future; keep it boxed.
- `SqlServerManager` holds an ADO string or a `Config` (`from_config`, cloned per connection) and an optional AAD token provider (`with_aad_token_provider`, called per connect, sets `AuthMethod::aad_token`). `connection_config()` builds the per-connection `Config` and is what the unit tests exercise.
- Auth features: `winauth` (Windows SSPI) and `integrated-auth-gssapi` (Kerberos on Unix, needs libgssapi; compiles on macOS), forwarded as `sqlserver-winauth` / `sqlserver-gssapi` by the facade. tiberius' `sspi-rs` (NTLM on Unix) is deliberately absent: its `crypto-common =0.2.0-rc.4` pin cannot resolve next to tokio-postgres 0.7.19 (`digest 0.11`).
- `tests/sqlserver_connect.rs` (ignored, Docker): pool from `from_config`, token provider. Named instances and routing cannot be tested with the Linux image.

**SQLite** (`sql-sqlite`):
- `worker.rs`: `rusqlite` is blocking, so each connection lives on its own thread and runs queued closures; rows come back over a bounded channel ending in an explicit `Done`.
- Statements come from `prepare_cached` (capacity `STATEMENT_CACHE`, 100). `send_rows` reads column names from the first row, not before stepping: SQLite re-prepares a stale cached statement at its first step, so names taken earlier miss columns a schema change added to `select *`.
- `convert.rs`: dates, times and UUIDs bind as text (`value.rs` parses them back); a `DateTimeOffset` binds as RFC 3339 text with its offset (a `DateTimeUtc` as naive UTC text). Decimals bind as numbers when exact, because SQLite orders numbers before text.
- SQLite can roll a transaction back by itself; `ensure_in_transaction` fails later statements instead of letting them autocommit.
- Placeholders `?n`. `BEGIN IMMEDIATE` for `Serializable`, otherwise a deferred `BEGIN` (whose read-to-write lock upgrade can fail at once with `SQLITE_BUSY`; documented on `IsolationLevel`).

## Testing

**Unit tests** live in the same file as the code they test (`named.rs`, `value.rs`, `params.rs`, `row.rs`).

**Integration tests:** `sql-rs/tests/integration.rs` runs one generic `scenario(&mut impl Executor)` against each database via testcontainers (derives, batch, streaming, scalars/tuples/closures, transactions, savepoints, drop-rollback), then `pool_scenario` (leaked transaction, `tokio::spawn`). SQLite needs no Docker, so its test always runs. `postgres_tls` checks TLS for direct and pooled connections. The SQL Server test also checks connection reuse, isolation-level restore (including an `init_sql` level), snapshot isolation and replacement of a killed connection.
- Skipped unless `RUN_DOCKER_TESTS` is set.
- CI runs the `#[ignore]`d SQL Server tests (`RUN_DOCKER_TESTS=1 cargo test -p sql-rs --all-features --tests -- --ignored`) in the `sqlserver` job: GitHub's ubuntu-latest runners are amd64, so the image runs natively with enough RAM. Each test binary starts its own container, so it is the slowest job.
- The SQL Server tests are `#[ignore]`d locally because the image is amd64-only and needs at least 2 GB RAM. It passes on Apple Silicon under Rosetta, but crashes on startup under QEMU (colima's default profile).

  ```bash
  colima start sqlrs-test --vm-type vz --vz-rosetta --cpu 4 --memory 4 --disk 30 --activate=false
  DOCKER_HOST=unix://$HOME/.colima/sqlrs-test/docker.sock RUN_DOCKER_TESTS=1 \
    cargo test -p sql-rs --test integration sqlserver -- --ignored
  colima stop sqlrs-test
  ```
- **Apple Silicon:** the SQL Server image is amd64-only and crashes under QEMU emulation (`Invalid mapping of address ... in reserved address space`). Use Rosetta instead:
  - Colima (macOS 13+): `colima stop && colima start --vz-rosetta` if the VM is already `vz`. Otherwise recreate it with `colima delete && colima start --arch aarch64 --vm-type vz --vz-rosetta --cpu 4 --memory 6` (`delete` wipes existing containers).
  - Docker Desktop: enable "Use Rosetta for x86_64/amd64 emulation on Apple Silicon" (requires the Virtualization framework).
  - Otherwise use a remote amd64 host via `DOCKER_HOST`.

## Adding a New Database

1. Create `sql-{db}/` and add it to the workspace `members` and `[workspace.dependencies]`.
2. Add a `Dialect` variant in `sql-core/src/executor.rs`: `placeholder`, and every transaction helper in `transaction.rs` (`begin_sql`, `commit_sql`, `rollback_sql`, `savepoint_sql`, `release_sql`, `rollback_to_sql`, `restore_isolation_sql`).
3. Implement `Executor` for a connection struct that owns a `TxState` and a `BooleanMode`; write `convert.rs` for `Value` ↔ driver types.
4. Implement `sql_core::ConnectionManager` (`connect`, `check`, `is_closed`); the pool handles transaction reset.
5. Re-export it from `sql-rs` behind an opt-in feature (also add it to the self dev-dependency), and add a container to `sql-rs/tests/integration.rs` that runs `scenario`.

## Extending the Value Model

1. Add the variant to `Value` and its `From` / `TryFrom` impls in `sql-core/src/value.rs`. Also add a `NullKind` variant and an `impl_value_type!` entry (so `None::<T>` is a typed NULL), and handle both in `Value::kind` and `BooleanMode` if relevant.
2. Handle it in every backend's `convert.rs` (binding, the typed NULL arm, and reading). SQL Server needs a `NullKind` arm binding `Option::<T>::None`.
3. Add a unit test in `value.rs` and an assertion in the integration scenario.

## Conventions

- **Edition:** Rust 2024 (uses `AsyncFn*`-era features, let-chains and native async fn in traits).
- Public enums and option structs are `#[non_exhaustive]`; statement builders are `#[must_use]`.
- Prefer std traits (`From`, `TryFrom`, `FromRow`/`IntoParams` derives) over bespoke conversion traits.
- Keep `sql-core` driver-free: no tokio-postgres or tiberius types may leak into it.
- Dual-licensed MIT OR Apache-2.0.
