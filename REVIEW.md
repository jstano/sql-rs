# sql-rs review

Reviewed 2026-12-13. `cargo test --workspace` passes: 36 unit tests, with the Docker-backed tests skipped because `RUN_DOCKER_TESTS` isn't set. The dependency behaviour relied on below was checked against the tiberius 0.13 and tokio-postgres 0.7.19 sources. No failing tests have been written to prove the bugs yet.

Overall the core is unusually careful. The transaction bookkeeping (lazy rollback, safety when a `begin` is cancelled, pool reset) is better thought through than most hand-rolled layers, and it has tests. Most of the real bugs are in the backends' edge cases, not in the core.

## Bugs, most serious first

**Status:** bugs 1 to 9 are fixed in the working tree (bug 1 with `Value::TypedNull(NullKind)`; see AGENTS.md). Each has a regression test, the Docker-backed ones in `sql-rs/tests`. The descriptions below are as originally written.

**1. SQL Server: binding NULL to a `varbinary` column fails.** In `sql-sqlserver/src/convert.rs:8`, every NULL is bound as an `nvarchar` NULL. SQL Server converts that to most column types but not to binary ones. So `.param("data", None::<Vec<u8>>)` against a `varbinary` column fails with "Implicit conversion from data type nvarchar to varbinary(max) is not allowed". No test covers a nullable binary column.

**2. SQL Server: after an error that ends the transaction, later statements commit on their own.** A deadlock (error 1205), `XACT_ABORT ON` or a doomed transaction makes the server roll back and set `@@TRANCOUNT` to 0. `TxState` still thinks it is inside the transaction. If the caller catches the error and carries on (for example, retrying after a deadlock), each statement commits immediately. `commit()` then fails with error 3902, but that work is already saved. SQLite has a guard for exactly this case (`ensure_in_transaction`); SQL Server has none.

- Cheap fix: inside a transaction, put `IF @@TRANCOUNT = 0 THROW 50000, '...', 1;` in front of each statement. It costs no extra round trip.

**3. PostgreSQL: `commit()` reports success when the transaction had already failed.** If any statement in the transaction failed and the error was swallowed, PostgreSQL treats `COMMIT` as a `ROLLBACK` without raising an error. `batch_execute` (`sql-core/src/transaction.rs:227`) ignores the reply, so `commit()` returns `Ok` and the data is silently gone.

- Fix: send it with `simple_query` and return an error if the reply is `ROLLBACK`.

**4. SQL Server: `execute()` overcounts affected rows.** `ExecuteResult::total()` (`sql-sqlserver/src/lib.rs:130`) adds up every row count the server reports. That includes counts from triggers that don't set `NOCOUNT`, and from every statement in a batch. Rows are counted twice, and that breaks optimistic-locking checks of the form `== 1`.

**5. SQL Server: multiple result sets get the wrong column names, and can panic.** `into_row_stream()` returns rows from every result set, not just the first; AGENTS.md says "first result set only", which is wrong. `stream_rows` caches the column names from the first row (`sql-sqlserver/src/lib.rs:117`), so rows from a later result set are labelled with the first set's names.

- If the later set has fewer columns, `Row::try_get("name")` finds a position past the end of `values` and panics in release builds. `Row::new` only checks the lengths with a `debug_assert`.
- A stored procedure that returns two selects is enough to trigger it.

**6. Conversion errors leak data and leave out the column.** `Error::conversion` (`sql-core/src/error.rs:62`) writes the entire value into the message with `{:?}`. A mistyped 10 MB blob becomes a 10 MB error string, and personal data ends up in logs. The message also doesn't say which column failed.

- Fix: report the column name and the value's variant, not its contents.

**7. The named-parameter rewriter doesn't recognise some PostgreSQL string syntax** (`sql-core/src/named.rs`).

- Dollar-quoted strings (`$$…$$`, `$tag$…$tag$`): `:x` inside a function body gets rewritten. A single apostrophe inside `$$ it's $$` swallows the rest of the SQL, so parameters after it are never bound.
- `E'\''` (backslash escapes) is misread the same way.
- `arr[1:n]` is read as a parameter named `n`.

This matters for anyone running DDL through `update()`.

**8. PostgreSQL: some types can be bound but not read.** `PgParam` handles enums, domains and `json`, but `read_value` (`sql-postgres/src/convert.rs:106`) rejects all three. Selecting the `mood` or `positive` columns that the integration test inserts returns `UnsupportedType`. `jsonb` can't be bound from text either, because its binary format starts with a version byte.

**9. PostgreSQL: the pool hands out dead connections.** `check` (`sql-postgres/src/pool.rs:81`) only calls `is_closed()`. After a network drop or failover with no clean close, a dead connection is handed out and the caller's first query fails. sqlx pings before handing a connection out by default.

**Lesser issues:**

- SQL Server: ending a transaction always resets the isolation level to READ COMMITTED, which overwrites any level set through `init_sql`.
- SQL Server: `IsolationLevel` has no `Snapshot`.
- SQLite: plain `BEGIN` (deferred) fails straight away with `SQLITE_BUSY` when it tries to upgrade to a write lock, and only asking for `Serializable` gives you `BEGIN IMMEDIATE`. Nothing in the docs explains that mapping.

## Gaps and performance

- **No prepared-statement cache.** tokio-postgres prepares a `&str` query on every call, so every PostgreSQL query costs two round trips; sqlx keeps an LRU cache (100 statements by default). SQLite uses `prepare` rather than `prepare_cached`, which is a one-line fix.
- **SQL Server strings are sent as `nvarchar`.** Comparing that with an indexed `varchar` column forces an implicit conversion and a scan instead of a seek. That's the classic problem with legacy schemas, which is this library's stated audience; JDBC offers `sendStringParametersAsUnicode=false` for it. An option to send strings as `varchar` would help.
- **No way to run a multi-statement script.** PostgreSQL's prepared protocol and SQLite's `prepare` both reject more than one statement. `batch` would do it, but it's `#[doc(hidden)]`.
- **Errors carry no structure.** There's no SQLSTATE or error number, no constraint name, and no `is_unique_violation()` or `is_serialization_failure()`. Retry-on-deadlock and upsert fallbacks have to downcast the driver errors by hand.
- **Large `in (:ids)` lists hit server limits.** SQL Server allows 2,100 parameters and PostgreSQL 65,535. PostgreSQL arrays aren't supported, so `= any(:ids)` isn't available as a workaround.
- **No logging or `tracing` of statements.**
- **SQL Server connections:** no Azure routing redirect (`Error::Routing`), no named instances (SQL Browser), and no Windows or Azure AD authentication.
- **Missing types:** `u64`, `u8`, `i8`, `DateTime<FixedOffset>`, the `time` crate, JSON, intervals, inet, arrays. `money` is read as `f64`.
- **The `FromRow` derive** has no `rename_all`, `default`, `flatten` or `try_from`. Every field is looked up by a case-insensitive linear name search on every row.
- **Pool:** the health check on every checkout can't be turned off (that's a `SELECT 1` round trip per `get` on SQL Server), and `close()` can't be awaited.
- **Project hygiene:** the CI workflow was just removed, so clippy, fmt and tests aren't enforced. No `rust-version` is declared, although edition 2024 and let-chains need Rust 1.88 or later.

## Compared with sqlx

| | sql-rs | sqlx |
|---|---|---|
| Compile-time-checked SQL (`query!`) | ✗ (deliberately) | ✓ (its main feature) |
| `:name` parameters and `in` list expansion | ✓ | ✗ (positional only) |
| SQL Server | ✓ | ✗ (dropped in 0.7) |
| MySQL | ✗ | ✓ |
| Migrations | ✗ | ✓ (`migrate!`, CLI) |
| Pick the database at runtime (`Any`) | ✗ (the trait can't be used as `dyn`) | ✓ |
| Custom types (enum/newtype/composite derives) | closed `Value` enum | `Encode`/`Decode` traits plus derives |
| Bulk inserts | one round trip per row | `QueryBuilder::push_values` |
| Structured database errors | ✗ | ✓ |
| Statement cache | ✗ | ✓ |
| PostgreSQL LISTEN/NOTIFY and COPY | through the raw client only | ✓ |
| Rollback on drop, savepoints | ✓ (well tested) | ✓ |
| Yes/No boolean columns, lenient numeric conversion | ✓ | ✗ |

Where sql-rs wins: SQL Server, named parameters, and the forgiving conversions that suit a port from JDBC. What it most lacks for production use, in order:

1. Fix bugs 1–5.
2. A statement cache.
3. Structured database errors.
4. An `Any`/enum connection, so the database can be chosen from config.
5. Migrations, or at least a public way to run a script.
