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

# Generate documentation
cargo doc --workspace --open

# Generate code coverage (macOS)
cargo make coverage
```

## Architecture

### Workspace Structure

```
sql-core       → Executor trait, Query/Update, Transaction, Value, Row, Params, :name rewriting
sql-macros     → #[derive(FromRow)], #[derive(IntoParams)] (proc-macro)
sql-postgres   → PostgresConnection, PostgresManager/PostgresPool (tokio-postgres)
sql-sqlserver  → SqlServerConnection, SqlServerManager/SqlServerPool (tiberius)
sql-sqlite     → SqliteConnection, SqliteManager/SqlitePool (rusqlite, one thread per connection)
sql-rs         → Facade re-exporting the above (features: postgres, sqlite, sqlserver; none by default); integration tests live here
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

- **`Executor`** (`executor.rs`) - the central trait, implemented by backend connections, `PooledConnection` and `Transaction`. Backends implement only the required `#[doc(hidden)]` methods: `dialect`, `boolean_mode`, `tx_state`, `stream_rows`, `run`, `batch`. Everything user-facing (`query`, `query_map`, `query_scalar`, `update`, `begin`, `begin_with`) is a provided method. Write application code as `async fn f(db: &mut impl Executor)` so it works in or out of a transaction. Native async-fn-in-trait is used, so the trait is **not** dyn-compatible; stay generic.
- **`Value`** (`value.rs`) - backend-agnostic parameter/column value. `From<T> for Value` for binding (`None::<T>` → `Value::TypedNull(NullKind)`, which needs `T: ValueType`; a user type opts in with `impl ValueType for MyType {}` and gets an untyped NULL; rows read back always use plain `Value::Null`; `Vec<T>` → list, `Vec<u8>` → bytes; there is deliberately no `From<u8>`), `TryFrom<Value> for T` for reading (numeric widening with range checks, lenient `bool` that reads every `BooleanMode` form).
- **`Params` / `IntoParams` / `params!`** (`params.rs`) - named parameter set (later binding of a name wins). `BooleanMode` is applied when a statement runs, not when a value is bound.
- **`rewrite_named_parameters`** (`named.rs`) - scans SQL, skipping `'...'`, `"..."`, `[...]` (SQL Server, SQLite), `--`, `/* */` and `::`; on PostgreSQL also `$$...$$` / `$tag$...$tag$`, `E'...'`, and a `:` that follows an identifier character, digit or `)` (`arr[1:n]`, `arr[array_lower(arr, 1):n]`). A name must start with a letter or `_`, so `arr[:2]` / `arr[:]` are slices on every dialect. `arr[:n]` (colon right after `[`, then a name) is deliberately still a parameter, since indexing by a parameter is common; spell the lower bound out instead. A repeated name binds once and reuses the placeholder; a `Value::List` expands to `$2, $3, ...`; an empty list is an error rather than `in ()`.
- **`Row` / `FromRow`** (`row.rs`, `from_row.rs`) - `Row::try_get` clones, `Row::take` moves the value out (leaves NULL). `FromRow::from_row(&mut Row)` uses `take`. Tuples up to 6 implement `FromRow` by position. The derive also overrides the hidden `FromRow::from_row_planned`: `Query` keeps one opaque `ColumnPlan` per stream, and the derive resolves its field names to column positions once per result set (rebuilt when the row's column `Arc` changes, as on each SQL Server result set), then reads fields with `Row::take_planned`. Errors still name the column and a missing one is `NoSuchColumn(name)`. Hand-written impls, tuples and closures are unaffected.
- **`Query` / `Update`** (`statement.rs`) - `#[must_use]` builders. `Query::fetch()` is the primitive (a lazy `Stream`); `fetch_all`/`fetch_optional`/`fetch_one` are built on it. `Update::execute_batch` runs once per `IntoParams` item. `Update::execute_returning_key` extends an insert via `Dialect::returning_key_sql` (`returning col`, unquoted / `SCOPE_IDENTITY()`).

### Transactions (`sql-core/src/transaction.rs`)

`db.begin().await?` returns a `Transaction` guard that is itself an `Executor`. End it with `commit()` / `rollback()`; dropping it rolls back. `tx.begin()` opens a savepoint.

- Each connection owns a `TxState` (depth, pending rollback, isolation flag) exposed via `Executor::tx_state`; the `Transaction` delegates to the underlying connection's state.
- `Drop` cannot be async, so a dropped guard records `pending_rollback` and the rollback is sent lazily by `flush()`, which `Query`/`Update`/`begin` call before every statement. `reset_transaction()` does the same for pool recycling.
- `begin()` records the rollback as pending *before* sending `BEGIN`, so a dropped `begin` future cannot leave an untracked transaction. On SQL Server that connection is then unusable (tiberius loses the transaction descriptor) and the pool replaces it.
- Dialect specifics live on `Dialect` as private helpers: PostgreSQL uses `BEGIN [ISOLATION LEVEL ..]` / `SAVEPOINT` / `RELEASE` / `ROLLBACK TO`; SQL Server uses `BEGIN TRANSACTION` / `SAVE TRANSACTION` / `ROLLBACK TRANSACTION name`, has no release, and its isolation level is session-scoped. When a transaction sets one, the begin batch first saves the session's current level (`sys.dm_exec_sessions.transaction_isolation_level`) with `sp_set_session_context` (key `sql_rs_isolation`), and the restore batch after the outermost transaction reads it back via `SESSION_CONTEXT`, so a level set through `init_sql` survives (0 / unset means READ COMMITTED). Needs SQL Server 2016+.
- `IsolationLevel::Snapshot`: SQL Server `SNAPSHOT` (database needs `ALLOW_SNAPSHOT_ISOLATION ON`), PostgreSQL `REPEATABLE READ`, SQLite plain `BEGIN`.
- Not supported (vs. Spring): propagation modes other than "nest as savepoint", transaction timeouts.

### Pooling (`sql-core/src/pool.rs`)

`Pool<M>` / `PooledConnection<M>` wrap `bb8`; bb8 types stay private. Backends implement `ConnectionManager` (`connect`, `check`, `is_closed`), and a private `Adapter` turns that into `bb8::ManageConnection`, adding `init_sql` / `after_connect` session setup, timeouts and transaction reset.

- Builder defaults: `max_size` 10, no `min_idle`, idle timeout 10 min, max lifetime 30 min, wait/create/recycle/rollback timeouts 30s, `test_on_check_out` true (`check` on every `get`; `false` skips it, so a silently dead socket is handed out; `check_after_idle(d)` runs it only for connections idle at least `d`, tracked by `has_broken` stamping `TxState` when a connection comes back). bb8's reaper runs at least every 30s (more often if a lifetime is shorter).
- bb8 does not return connection errors from `get`, so the adapter keeps the last one and `Error::PoolTimeout` carries it.
- Dropping a `PooledConnection` with transaction state (`TxState::is_dirty`) spawns the rollback immediately; `has_broken` discards the connection if it is still dirty (failed, timed out, or no runtime).
- `Adapter::connect` boxes the connect future: tiberius' is large and overflows a 2 MiB thread stack in debug builds otherwise. Keep it boxed.
- Unit tests use a fake manager and need no database.

### Backends

**PostgreSQL** (`sql-postgres`):
- `convert.rs`: parameters are binary, so every `PgParam` arm must convert to the server's type or fail (use `to_sql_checked`, never a bare `to_sql` for an unchecked type).
- `PgParam` implements `ToSql` and adapts a `Value` to whatever type the server inferred (an `i32` binds to `bigint`, a string to `uuid`, a naive datetime to `timestamptz` as UTC). `read_value` maps result column types back to `Value`: enums, json and jsonb are read as text, domains as their base type; unsupported types (arrays, intervals, ...) return `Error::UnsupportedType`. Text binds to jsonb by prefixing the version byte.
- Placeholders `$n`. `stream_rows` uses `Client::query_raw`.
- `batch` sends a bare `COMMIT` as `SELECT 1; COMMIT`. In a failed transaction PostgreSQL answers `COMMIT` with a `ROLLBACK` and no error, and tokio-postgres does not expose the command tag. The `SELECT` fails with 25P02 instead, and the simple-query protocol skips the `COMMIT`, so `commit()` returns an error. Don't simplify this back to `batch_execute("COMMIT")`.
- Statement cache (`cache.rs`): `stream_rows` and `run` prepare through a per-connection LRU of `Statement`s keyed by SQL text (default 100; `with_statement_cache_capacity` on `PostgresConnection` and `PostgresManager`, 0 disables). `batch` stays on the simple query protocol. After DDL a cached statement can fail with 0A000 (`cached plan must not change result type`) or 42704; that evicts the entry, and outside a transaction (`tx.in_transaction()` false) the statement is prepared again and retried once. Inside a transaction the error has already aborted it, so it is returned as is.
- Pool check: rejects a closed client, then probes with `simple_query("")` so a silently dead socket is not handed out. TLS: `PostgresManager::with_tls` takes any `MakeTlsConnect` (type-erased into a connect closure); the default is `NoTls`.

**SQL Server** (`sql-sqlserver`):
- `convert.rs`: `bind` maps `Value` to tiberius `IntoSql` types; `read_value` maps `ColumnData` back (`tinyint` → `I16`; XML is unsupported). `Value::Null` binds as nvarchar NULL; `Value::TypedNull(kind)` binds `Option::<matching type>::None`.
- Placeholders `@Pn`. `stream_rows` iterates `Query::query(..)` items, yielding rows from every result set, each with its own result set's column names. `run` returns the last row count (the statement's own; trigger counts come before it). `batch` uses `simple_query` so `BEGIN TRANSACTION` is not wrapped in `sp_executesql`.
- Inside a transaction, `run` / `stream_rows` prefix statements with `IF @@TRANCOUNT = 0 THROW ...` so that work after a server-side rollback (deadlock, `XACT_ABORT`) fails instead of autocommitting. Statements that must start a batch (`CREATE VIEW/PROC/...`) are left unguarded.
- SQL Server will not convert an nvarchar NULL to `varbinary`, so `None::<T>` binds as a typed NULL (`Value::TypedNull`); only a hand-built `Value::Null` is nvarchar.
- Tiberius uses `futures_io` traits, so the connection is generic over `futures_util::io::{AsyncRead, AsyncWrite}`; the default stream is `Compat<TcpStream>`.
- `with_unicode_strings(false)` (also on `SqlServerManager`; default true) binds strings as `varchar` (JDBC `sendStringParametersAsUnicode=false`) so indexed `varchar` columns get seeks. tiberius 0.13 can only send `nvarchar` parameters, so `varchar.rs` rewrites each `@Pn` bound to a non-null `Value::Text` into `CAST(@Pn AS varchar(8000))` (`varchar(max)` above 8000 bytes), skipping strings, quoted identifiers and comments, then `guard_sql` runs on the result (both in `stream_rows` and `run`). Characters outside the database code page are lost; the cast uses the database default collation; a cast string can't be a stored procedure argument (`exec p @P1`). Not available through the ADO string.
- Pool check: a `SELECT 1` probe (tiberius cannot tell if the socket died). TLS is configured in the connection string.

**SQLite** (`sql-sqlite`):
- `worker.rs`: `rusqlite` is blocking, so each connection lives on its own thread and runs queued closures; rows come back over a bounded channel ending in an explicit `Done`.
- Statements come from `prepare_cached` (capacity `STATEMENT_CACHE`, 100). `send_rows` reads column names from the first row, not before stepping: SQLite re-prepares a stale cached statement at its first step, so names taken earlier miss columns a schema change added to `select *`.
- `convert.rs`: dates, times and UUIDs bind as text (`value.rs` parses them back). Decimals bind as numbers when exact, because SQLite orders numbers before text.
- SQLite can roll a transaction back by itself; `ensure_in_transaction` fails later statements instead of letting them autocommit.
- Placeholders `?n`. `BEGIN IMMEDIATE` for `Serializable`, otherwise a deferred `BEGIN` (whose read-to-write lock upgrade can fail at once with `SQLITE_BUSY`; documented on `IsolationLevel`).

## Testing

**Unit tests** live in the same file as the code they test (`named.rs`, `value.rs`, `params.rs`, `row.rs`).

**Integration tests:** `sql-rs/tests/integration.rs` runs one generic `scenario(&mut impl Executor)` against each database via testcontainers (derives, batch, streaming, scalars/tuples/closures, transactions, savepoints, drop-rollback), then `pool_scenario` (leaked transaction, `tokio::spawn`). SQLite needs no Docker, so its test always runs. `postgres_tls` checks TLS for direct and pooled connections. The SQL Server test also checks connection reuse, isolation-level restore (including an `init_sql` level), snapshot isolation and replacement of a killed connection.
- Skipped unless `RUN_DOCKER_TESTS` is set.
- The SQL Server test is `#[ignore]`d because the image is amd64-only and needs at least 2 GB RAM. It passes on Apple Silicon under Rosetta, but crashes on startup under QEMU (colima's default profile).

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
