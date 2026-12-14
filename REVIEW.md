# sql-rs improvement plan

From the code review of 2026-12-13, which compared sql-rs with sqlx. Ticked items are done. They were committed in `1d47863`, and each has a regression test.

## 1. Bugs found in the review

- [x] **SQL Server: NULL into `varbinary` failed.** Every NULL was bound as `nvarchar`. `None::<T>` now binds as `Value::TypedNull(NullKind)`, typed to match the column.
- [x] **SQL Server: statements autocommitted after a server-side rollback** (deadlock, `XACT_ABORT`). Inside a transaction, statements are now prefixed with `IF @@TRANCOUNT = 0 THROW ...`.
- [x] **PostgreSQL: `commit()` returned `Ok` for a transaction that had already failed.** It is now sent as `SELECT 1; COMMIT`, which errors in a failed transaction.
- [x] **SQL Server: `execute()` overcounted affected rows.** It summed trigger counts. It now returns the statement's own count.
- [x] **SQL Server: rows from later result sets got the first set's column names.** Each row now carries its own result set's names.
- [x] **Core: a mismatched `Row` could panic on lookup by name.** Lookups now return `Error::NoSuchColumn`.
- [x] **Core: conversion errors printed the whole value and no column.** They now name the column and the value's kind only.
- [x] **Core: the named-parameter rewriter broke on some PostgreSQL syntax:** `$$…$$` and `$tag$…$tag$` strings, `E'…'` strings, and `arr[1:n]`.
- [x] **PostgreSQL: enums, domains, `json` and `jsonb` could be bound but not read.** Text can now also be bound to `jsonb`.
- [x] **PostgreSQL: the pool handed out dead connections.** `check` now sends an empty query.

## 2. Follow-ups from the fixes

- [x] Prove the tests for the SQL Server server-rollback guard and the PostgreSQL pool liveness check fail without their fixes. The pool test may pass anyway, because the client can already report `is_closed` after `pg_terminate_backend`. Make it simulate a silent network drop instead. Done: the guard test fails with the prefix removed; the pool test now drops traffic through a TCP proxy, and fails without the probe.
- [x] Named parameters: `arr[:n]` (a colon right after `[`) is still read as a parameter in PostgreSQL. Kept on purpose (indexing by a parameter is common) and documented; `arr[:2]`, `arr[:]` and `arr[f(x):n]` are slices.
- [x] PostgreSQL: apply the failed-transaction check to `RELEASE SAVEPOINT` as well as `COMMIT`, or document why it isn't needed. Not needed: PostgreSQL rejects `RELEASE` in a failed transaction (25P02). Documented in `batch` and tested.
- [x] Add typed-NULL integration assertions for PostgreSQL and SQLite. Today they are only compile-checked.
- [x] Decide whether `ColumnIndex::describe` / `ColumnIndex::missing` should be public, or hidden or sealed. Sealed: they moved to a private supertrait.
- [x] Document the breaking changes in the README or a CHANGELOG (in `CHANGELOG.md`):
  - [x] `Value::TypedNull`
  - [x] the `ValueType` bound on `Option<T>`
  - [x] the new `Error::Conversion` fields

## 3. Lesser issues

- [x] **SQL Server isolation restore:** after a transaction with an isolation level, the session is reset to READ COMMITTED, which overwrites a level set through `init_sql`. Restore the level the session had before, or document the behaviour. Restored via `SESSION_CONTEXT` (SQL Server 2016+).
- [x] **SQL Server `IsolationLevel::Snapshot`:** add it.
- [x] **SQLite `BEGIN IMMEDIATE`:** document that only `IsolationLevel::Serializable` gives you `BEGIN IMMEDIATE`, since a plain deferred `BEGIN` fails with `SQLITE_BUSY` on lock upgrade. Alternatively, add an explicit option for it. Documented on `IsolationLevel`.

## 4. Performance

- [x] **PostgreSQL statement cache:** add a per-connection LRU cache of prepared statements, to remove the extra Parse round trip on every query. sqlx keeps 100 by default. Done: `PostgresConnection` keeps 100 prepared statements keyed by SQL text (`with_statement_cache_capacity`, also on `PostgresManager`, 0 disables); a stale-plan error evicts the entry and is retried once outside a transaction.
- [x] **SQLite statement cache:** use `prepare_cached` instead of `prepare`. Done: 100 statements per connection. Column names are now read after the first step, since SQLite re-prepares a cached `select *` there after a schema change.
- [x] **SQL Server strings as `varchar`:** add an option to bind strings as `varchar` instead of `nvarchar`, so indexed `varchar` columns get seeks. This is the equivalent of JDBC's `sendStringParametersAsUnicode=false`. Done: `with_unicode_strings(false)` on `SqlServerConnection` / `SqlServerManager`; tiberius cannot send `varchar`, so text placeholders are rewritten to `CAST(@Pn AS varchar(8000|max))`, which rules them out as stored procedure arguments.
- [x] **Pool health check:** make the check on every checkout configurable. On SQL Server it costs a `SELECT 1` round trip per `get`. Done: `PoolBuilder::test_on_check_out(bool)` (default true) and `check_after_idle(Duration)`, which checks only connections idle that long.
- [x] **`FromRow` column lookup:** resolve each field's column index once per query instead of searching by name on every row. Done: the derive resolves column positions once per result set via a `ColumnPlan` that `Query` keeps per stream (`FromRow::from_row_planned`); errors are unchanged.

## 5. Missing features

- [x] **Structured database errors:** expose the SQLSTATE or error number and the constraint name. Add `is_unique_violation()`, `is_foreign_key_violation()`, `is_serialization_failure()` and `is_deadlock()`. Done: server errors are `Error::Database(Box<DatabaseError>)` (code, number, constraint, table, column, `DatabaseErrorKind`, driver error as source) with the four `is_*` helpers; `Error::Driver` is kept for I/O and client-side failures.
- [x] **Multi-statement scripts:** add a public way to run one, such as exposing `batch` as `execute_script`. Done: `Executor::execute_script(sql)` flushes a pending rollback, then runs the script through a hidden provided `script_batch` (defaults to `batch`; SQL Server adds the `@@TRANCOUNT` guard inside a transaction, which `batch` itself cannot carry).
- [x] **Choosing the database at runtime:** add an `AnyConnection` / `AnyPool` (an enum over the backends), so the database can come from config.
  - Done: `sql-rs/src/any.rs` has `AnyConnection`, `AnyManager` and `AnyPool`, chosen by URL scheme (`postgres://`, `sqlite:`, `sqlserver://`); new `Error::InvalidUrl`; tests in `sql-rs/tests/any.rs`.
- [x] **Migrations:** add versioned migration files with a history table, or at least document a pattern. Done: `Migrator` in `sql-core/src/migrate.rs` (Flyway-style `V<int>__name.sql`, history table, checksums, per-migration transactions, advisory/app locks, `GO` splitting on SQL Server, no-transaction marker, `status`).
- [x] **Logging and `tracing`:** log statements with timings and warn on slow statements. Done: one `sql_rs` event per statement (`debug!`, or `warn!` from `set_slow_statement_threshold`, default 1s) with kind, rewritten SQL, parameter count (never values), rows, elapsed and error; streams are logged when they end or are dropped.
- [x] **Large `in` lists:** SQL Server allows 2,100 parameters and PostgreSQL 65,535.
  - [x] Detect when a statement would exceed the limit and return a clear error. Done: `Dialect::max_parameters()` (PostgreSQL 65,535, SQL Server 2,098, SQLite 32,766) is checked at the end of `rewrite_named_parameters`, so every statement path including `execute_batch` fails with `Error::TooManyParameters { count, limit }` before anything is sent; the SQL Server figure assumes tiberius' `@stmt` and `@params` use two of the 2,100 and is checked by the ignored `sqlserver_limits` test.
  - [x] PostgreSQL: support array parameters, so `= any(:ids)` works. Done: `Array(vec)` converts to `Value::Array`, which binds as one placeholder and is adapted to the server's inferred array type in `PgParam`; SQL Server and SQLite return `Error::UnsupportedType`. Reading array columns is still section 6.
- [x] **Pool:** make `close()` awaitable, and add hooks before a connection is handed out and after it is returned. Done: `Pool::close_and_wait()` (`close()` stays non-blocking, so nothing breaks) waits for borrowed connections, their rollbacks and `after_release`; `PoolBuilder::before_acquire` / `after_release` hooks return `Result<bool>`, the first runs last in the checkout validation, the second in the spawned drop task after the rollback.

## 6. Types

- [x] **Integers:** add `u64`, `u8`, `i8` and `usize`. Done: all read with range checks; `i8`/`u64`/`usize` (and `u16`) bind (`u64` as `I64`, or a lossless `Decimal` above `i64::MAX`); no `From<u8>` (it would break `Vec<u8>` → bytes), bind `i16::from(x)`.
- [x] **Date-times:** add `DateTime<FixedOffset>` and support for the `time` crate. Done: `Value::DateTimeOffset` (SQL Server `datetimeoffset`, SQLite RFC 3339, PostgreSQL `timestamptz` as the instant); feature `time` converts `Date`/`Time`/`PrimitiveDateTime`/`OffsetDateTime` to the chrono variants.
- [x] **JSON:** add a `serde_json::Value` / `Json<T>` wrapper. Today JSON is read and bound as text. Done: feature `json`; JSON stays `Value::Text` (no new variant, backends unchanged), `serde_json::Value` converts both ways, `Json<T>` reads and binds via the fallible `Json::to_value()`.
- [x] **PostgreSQL types:** add intervals, `inet`/`cidr` and arrays. Done: array columns read as `Value::Array` (read them into `Array<T>`; multi-dimensional nests), `Interval` / `IpNetwork` types plus `Value::Interval` / `Value::Inet` use the binary wire formats on PostgreSQL, `IpAddr` converts, SQLite and SQL Server keep `inet` as text and reject intervals.
- [x] **SQL Server `money`:** read it as `Decimal` instead of `f64`. Done: read as `Decimal` (scale 4) via the column type; exact below ~225 billion units, nearest-`f64` above because tiberius decodes through `f64`.
- [x] **SQL Server `xml`:** read it. Done: read as `Value::Text`.
- [x] **Custom types:** add a derive for newtype and enum columns (text or integer), like sqlx's `#[derive(Type)]`. Done: `#[derive(SqlType)]` for one-field tuple structs and unit-variant enums (text with `rename` / `rename_all`, or integer via `repr`), including a typed NULL for `Option<T>` and a PostgreSQL native enum test.
- [x] **`FromRow` derive attributes:** add `rename_all`, `default`, `flatten` and `try_from`. Done: `default` covers a missing column only; `flatten` reads the nested `FromRow` from the same row through a `ColumnPlan` sub-plan; `try_from` maps failures to a conversion error naming the column; `IntoParams` honours `rename_all` and `flatten`.

## 7. SQL Server connections

- [x] **Azure SQL:** follow the routing redirect (`tiberius::error::Error::Routing`). Done: `connect_with` (so the manager too) reconnects to the host/port of a `Routing` error, at most twice; the loop is unit-tested with a fake connector.
- [x] **Named instances:** support them through SQL Browser. Done: tiberius `sql-browser-tokio` is always on and `connect_named` is used for the first attempt (UDP 1434); not testable against the Linux image.
- [ ] **Authentication:** support Windows and Azure AD. Done for Azure AD (`with_aad_token_provider`, `connect_with_aad_token`), Windows on Windows (`winauth`) and Kerberos on Unix (`integrated-auth-gssapi`, checked to compile on macOS). Left open: NTLM on Unix (`sspi-rs`), whose `crypto-common` pin cannot resolve alongside tokio-postgres 0.7.19 in this workspace.
- [x] **Managers:** add a `SqlServerManager` that takes a `tiberius::Config`, not only an ADO string. Done: `SqlServerManager::from_config` (the config is cloned per connection); `AnyManager::from(manager)` covers the URL case.

## 8. Project hygiene

- [x] **CI:** restore a CI workflow that runs fmt, clippy (`-D warnings`) and tests, plus the Docker PostgreSQL tests.
  Done: `.github/workflows/ci.yml` runs fmt, clippy (also `--all-features`), tests, docs (`-D warnings`), a feature matrix and the Docker PostgreSQL tests.
- [x] **MSRV:** declare `rust-version`. Edition 2024 and let-chains need Rust 1.88 or later.
  Done: `rust-version = "1.89"` (rusqlite 0.44 needs 1.89; 1.88 fails to resolve), inherited by every crate, checked in CI and documented in the README.
- [x] **SQL Server tests:** find a way to run them regularly, such as an amd64 CI runner.
  Done: the `sqlserver` CI job runs the `#[ignore]`d tests on ubuntu-latest (amd64); the workflow is manual-only (`workflow_dispatch`) for now.

## Background: compared with sqlx

| | sql-rs | sqlx |
|---|---|---|
| Compile-time-checked SQL (`query!`) | ✗ (deliberately) | ✓ |
| `:name` parameters and `in` list expansion | ✓ | ✗ |
| SQL Server | ✓ | ✗ (dropped in 0.7) |
| MySQL | ✗ | ✓ |
| Migrations | ✓ (versioned, integer versions) | ✓ |
| Pick the database at runtime (`Any`) | ✓ | ✓ |
| Custom type derives | ✓ (`SqlType`) | ✓ |
| Structured database errors | ✗ | ✓ |
| Statement cache | ✗ | ✓ |
| PostgreSQL LISTEN/NOTIFY and COPY | through the raw client only | ✓ |
| Rollback on drop, savepoints | ✓ | ✓ |
| Yes/No boolean columns, lenient numeric conversion | ✓ | ✗ |
