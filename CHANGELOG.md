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
- **`Value::Interval`, `Value::Inet`, `NullKind::Interval` and `NullKind::Inet`.** More new
  variants: a `match` on `Value` needs arms for them (or a wildcard). They carry the new
  `sql_rs::Interval` and `sql_rs::IpNetwork` types (see Added). A PostgreSQL `interval`,
  `inet`, `cidr` or array column used to fail with `Error::UnsupportedType` and now reads.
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

- **`Value::DateTimeOffset(DateTime<FixedOffset>)` and `NullKind::DateTimeOffset`.** A
  `match` on `Value` needs an arm for it (or a wildcard). SQL Server `datetimeoffset`
  columns are now read as `DateTimeOffset` (they keep their offset) instead of
  `DateTimeUtc`; `DateTime<Utc>` still reads them (converted to UTC), so only code that
  matches on the `Value` is affected.

### Added

- **SQL Server connections.** Azure SQL routing redirects are followed (at most twice).
  Named instances (`Server=host\\INSTANCE`, `Config::instance_name`) are resolved through
  SQL Browser (UDP 1434). `SqlServerManager::from_config(Config)` builds a pool from a
  tiberius `Config`. Azure AD: `SqlServerManager::with_aad_token_provider` fetches a
  fresh token for every new connection, and `SqlServerConnection::connect_with_aad_token`
  takes a static one. New opt-in features `winauth` and `integrated-auth-gssapi` on
  `sql-sqlserver` (`sqlserver-winauth`, `sqlserver-gssapi` on `sql-rs`) enable Windows
  and Kerberos authentication.

- SQL Server `xml` columns are read as `Value::Text` (they used to fail with
  `UnsupportedType`).
- Integers: `u64` and `usize` (`I64` when they fit, else a lossless `Decimal`; there is no
  unsigned 64-bit column type), `i8` and `u16` bind; `i8`, `u8`, `u16`, `u64` and `usize`
  read with range checks (negative or too large is an error). There is still no
  `From<u8> for Value` (it would turn `Vec<u8>` into a list): bind a byte as
  `i16::from(x)`. `None::<T>` is a typed NULL for all of them.
- `DateTime<FixedOffset>`: binds to PostgreSQL `timestamptz` (the instant), SQL Server
  `datetimeoffset` and SQLite RFC 3339 text, and reads from `DateTimeOffset`,
  `DateTimeUtc` (offset zero) or text.
- Feature `time` (sql-core and sql-rs): `time::Date`, `Time`, `PrimitiveDateTime` and
  `OffsetDateTime` bind and read through the chrono variants, exactly (nanoseconds
  included) and with an error when out of range.
- Feature `json` (sql-core and sql-rs): `serde_json::Value` binds and reads, and `Json<T>`
  reads any `DeserializeOwned` type and binds with `Json::to_value()` (or
  `Value::try_from(Json(x))`), which returns the serialisation error. JSON is still
  `Value::Text` under the hood, so `json`/`jsonb` columns keep reading as text and as
  `String`.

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
  elements are allowed. SQL Server and SQLite return `Error::UnsupportedType`.
- PostgreSQL array columns read as `Value::Array`, so `Array<T>` is also the type to read
  them into (`Array<i32>`, `Array<Option<String>>`, `Option<Array<Uuid>>`, a `FromRow`
  field). A multi-dimensional array reads as `Array<Array<T>>`. `Array<T>` derefs to
  `Vec<T>` and converts to and from it. It is not `Vec<T>` because `Vec<u8>` reads `bytea`.
- `Interval { months, days, microseconds }` for PostgreSQL's `interval` (binary wire
  format, bound and read). `TryFrom<Interval> for chrono::Duration` works when `months`
  is 0 (a day counts as 24 hours); `TryFrom<chrono::Duration> for Interval` fills
  `microseconds`. SQL Server and SQLite return `Error::UnsupportedType` on binding.
- `IpNetwork` (an `IpAddr` plus prefix length) for `inet` and `cidr`; `std::net::IpAddr`
  binds as an `inet` and reads back from one without a netmask. Text still binds to
  `inet` / `cidr`. SQL Server and SQLite store both as text and parse it back.
- `Dialect::max_parameters()` (PostgreSQL 65,535, SQL Server 2,098, SQLite 32,766) and
  `Error::TooManyParameters`, whose message points to arrays, temp tables and
  table-valued parameters.

### Fixed

- Named parameters on PostgreSQL: a `:` directly after `)` is part of an array slice
  (`arr[array_lower(arr, 1):n]`), not a parameter. `arr[:n]` is still read as the
  parameter `n`, on purpose.

See [REVIEW.md](REVIEW.md) section 1 for the bugs fixed in commit `1d47863`.
