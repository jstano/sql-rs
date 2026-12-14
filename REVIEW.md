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

- [ ] **Structured database errors:** expose the SQLSTATE or error number and the constraint name. Add `is_unique_violation()`, `is_foreign_key_violation()`, `is_serialization_failure()` and `is_deadlock()`.
- [ ] **Multi-statement scripts:** add a public way to run one, such as exposing `batch` as `execute_script`.
- [ ] **Choosing the database at runtime:** add an `AnyConnection` / `AnyPool` (an enum over the backends), so the database can come from config.
- [ ] **Migrations:** add versioned migration files with a history table, or at least document a pattern.
- [ ] **Logging and `tracing`:** log statements with timings and warn on slow statements.
- [ ] **Large `in` lists:** SQL Server allows 2,100 parameters and PostgreSQL 65,535.
  - [ ] Detect when a statement would exceed the limit and return a clear error.
  - [ ] PostgreSQL: support array parameters, so `= any(:ids)` works.
- [ ] **Bulk inserts:** add a multi-row insert helper (like sqlx's `QueryBuilder::push_values`) instead of one round trip per row.
- [ ] **Pool:** make `close()` awaitable, and add hooks before a connection is handed out and after it is returned.

## 6. Types

- [ ] **Integers:** add `u64`, `u8`, `i8` and `usize`.
- [ ] **Date-times:** add `DateTime<FixedOffset>` and support for the `time` crate.
- [ ] **JSON:** add a `serde_json::Value` / `Json<T>` wrapper. Today JSON is read and bound as text.
- [ ] **PostgreSQL types:** add intervals, `inet`/`cidr` and arrays.
- [ ] **SQL Server `money`:** read it as `Decimal` instead of `f64`.
- [ ] **SQL Server `xml`:** read it.
- [ ] **Custom types:** add a derive for newtype and enum columns (text or integer), like sqlx's `#[derive(Type)]`.
- [ ] **`FromRow` derive attributes:** add `rename_all`, `default`, `flatten` and `try_from`.

## 7. SQL Server connections

- [ ] **Azure SQL:** follow the routing redirect (`tiberius::error::Error::Routing`).
- [ ] **Named instances:** support them through SQL Browser.
- [ ] **Authentication:** support Windows and Azure AD.
- [ ] **Managers:** add a `SqlServerManager` that takes a `tiberius::Config`, not only an ADO string.

## 8. Project hygiene

- [ ] **CI:** restore a CI workflow that runs fmt, clippy (`-D warnings`) and tests, plus the Docker PostgreSQL tests.
- [ ] **MSRV:** declare `rust-version`. Edition 2024 and let-chains need Rust 1.88 or later.
- [ ] **SQL Server tests:** find a way to run them regularly, such as an amd64 CI runner.

## Background: compared with sqlx

| | sql-rs | sqlx |
|---|---|---|
| Compile-time-checked SQL (`query!`) | ✗ (deliberately) | ✓ |
| `:name` parameters and `in` list expansion | ✓ | ✗ |
| SQL Server | ✓ | ✗ (dropped in 0.7) |
| MySQL | ✗ | ✓ |
| Migrations | ✗ | ✓ |
| Pick the database at runtime (`Any`) | ✗ | ✓ |
| Custom type derives | ✗ | ✓ |
| Structured database errors | ✗ | ✓ |
| Statement cache | ✗ | ✓ |
| PostgreSQL LISTEN/NOTIFY and COPY | through the raw client only | ✓ |
| Rollback on drop, savepoints | ✓ | ✓ |
| Yes/No boolean columns, lenient numeric conversion | ✓ | ✗ |
