# Changelog

All notable changes to sql-rs are recorded here. The project is pre-1.0, so a minor
release may break the API; breaking changes are listed under **Breaking**.

## Unreleased

### Breaking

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

- `IsolationLevel::Snapshot`: `SNAPSHOT` on SQL Server (the database needs
  `ALLOW_SNAPSHOT_ISOLATION ON`), `REPEATABLE READ` on PostgreSQL, a plain `BEGIN` on
  SQLite.

### Fixed

- Named parameters on PostgreSQL: a `:` directly after `)` is part of an array slice
  (`arr[array_lower(arr, 1):n]`), not a parameter. `arr[:n]` is still read as the
  parameter `n`, on purpose.

See [REVIEW.md](REVIEW.md) section 1 for the bugs fixed in commit `1d47863`.
