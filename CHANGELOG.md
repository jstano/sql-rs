# Changelog

All notable changes to sql-rs are recorded here. The project is pre-1.0, so a minor
release may break the API; breaking changes are listed under **Breaking**.

## Unreleased

### Breaking

- **Server errors are `Error::Database`, not `Error::Driver`.** An error the database
  server reports (constraint violation, deadlock, syntax error, ...) is now
  `Error::Database(Box<DatabaseError>)`, which carries the SQLSTATE or error number
  (`code()`, `number()`), `constraint()`, `table()`, `column()` and a
  backend-agnostic `kind()`. `Error::is_unique_violation()`,
  `is_foreign_key_violation()`, `is_serialization_failure()` and `is_deadlock()` test
  it. `Error::Driver` remains for failures that did not come from the server (I/O,
  configuration, parameter binding). Code that matched `Error::Driver(_)` for a server
  error must match `Error::Database(_)` as well. `Display` is unchanged
  (`database error: <message>`) and the driver error is still the `source()`.
- **`Value::Array(Vec<Value>)` and `NullKind::Array`.** `Value` has another new variant, so
  a `match` on it needs an arm for `Value::Array(_)` (or a wildcard). It is built with the
  new `sql_rs::Array<T>(pub Vec<T>)` wrapper and binds as one parameter (see Added).
- **`Error::TooManyParameters { count, limit }`.** A statement with more placeholders
  than `Dialect::max_parameters()` now fails before it is sent (`Error` is
  `#[non_exhaustive]`, so this only matters to a `match` that is exhaustive by wildcard
  intent).

- **`Value::TypedNull(NullKind)`.** `Value` has a new variant: a NULL that remembers its
  SQL type. `None::<T>` now binds as `Value::TypedNull`, so that SQL Server accepts a
  NULL for `varbinary` and other columns that reject an `nvarchar` NULL. Result rows
  still contain the untyped `Value::Null`.
  - `Value` is not `#[non_exhaustive]`, so a `match` on it must add an arm for
    `Value::TypedNull(_)` (or a wildcard).
  - To test for NULL, use `Value::is_null()`, which is true for both `Value::Null` and
    every `Value::TypedNull`, instead of `matches!(v, Value::Null)`.
- **`Option<T>` requires `T: ValueType`.** `impl From<Option<T>> for Value` now needs
  `T: ValueType`, the trait that supplies `None`'s typed NULL. Every type that converts
  into `Value` in sql-rs implements it. A user type that has only
  `impl From<MyType> for Value` must add `impl ValueType for MyType {}` to bind
  `Option<MyType>`; it then binds `None` as the untyped `Value::Null`.
- **`Error::Conversion` fields.** The variant is now
  `Conversion { column: Option<String>, from: String, to: &'static str }`.
  - `column` is new: the column name, or `#index` when it was read by position, and
    `None` for a conversion outside a row.
  - `from` now holds only the value's kind (such as `Text` or `Null(Bytes)`), not the
    whole value printed with `Debug`, so values no longer end up in logs.
  - Code that builds the variant must supply `column`; patterns must name it or use `..`.
- **`ColumnIndex` is sealed.** It is still the bound on `Row::try_get`, `Row::take` and
  `Row::value`, implemented for `usize` and `&str`. Its methods moved to a private
  supertrait, so it can no longer be implemented or its methods called outside sql-rs.
- **SQL Server restores the session's isolation level.** After a transaction that set an
  isolation level, the session goes back to the level it had before, such as one set
  through the pool's `init_sql`, instead of always READ COMMITTED. This uses
  `SESSION_CONTEXT`, so it needs SQL Server 2016 or later.

### Added

- `Executor::bulk_insert(table)`: inserts many rows with multi-row `values` statements,
  chunked to each database's parameter limit (and SQL Server's 1,000-row limit), in one
  transaction when more than one statement is needed. Returns the rows inserted. New
  `Error::InvalidBulkInsert`.
- `Pool::close_and_wait()`: closes the pool and waits until every borrowed connection
  has come back (rollbacks and `after_release` included). `Pool::close()` is unchanged:
  it still returns at once.
- `PoolBuilder::before_acquire` and `PoolBuilder::after_release`: hooks returning
  `Result<bool>` that run when a connection is about to be handed out and when it is
  dropped; `Ok(false)` or an error discards the connection. New
  `Error::ConnectionRejected`. With an `after_release` hook, a dropped connection now
  returns to the pool from a spawned task, so it is briefly not idle.
- `IsolationLevel::Snapshot`: `SNAPSHOT` on SQL Server (the database needs
  `ALLOW_SNAPSHOT_ISOLATION ON`), `REPEATABLE READ` on PostgreSQL, a plain `BEGIN` on
  SQLite.
- `Array<T>`: binds a collection as ONE parameter on PostgreSQL, so `= any(:ids)` works
  with any number of elements (an empty array is valid). Elements are converted to the
  array type the server inferred (`int[]`, `bigint[]`, `text[]`, `uuid[]`, ...), and NULL
  elements are allowed. SQL Server and SQLite return `Error::UnsupportedType`. Reading
  array columns is not supported yet.
- `Dialect::max_parameters()` (PostgreSQL 65,535, SQL Server 2,098, SQLite 32,766) and
  `Error::TooManyParameters`, whose message points to arrays, temp tables and
  table-valued parameters.

### Fixed

- Named parameters on PostgreSQL: a `:` directly after `)` is part of an array slice
  (`arr[array_lower(arr, 1):n]`), not a parameter. `arr[:n]` is still read as the
  parameter `n`, on purpose.

See [REVIEW.md](REVIEW.md) section 1 for the bugs fixed in commit `1d47863`.
