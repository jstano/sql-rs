//! Multi-row inserts: one statement per chunk of rows instead of one per row.

use crate::transaction::flush;
use crate::{Dialect, Error, Executor, IntoParams, Params, Result, Value};
use std::borrow::Cow;

/// SQL Server rejects a `values` list of more than 1,000 rows.
const SQLSERVER_MAX_ROWS: usize = 1_000;

impl Dialect {
    /// The most rows one `values` list holds.
    fn max_rows(self) -> usize {
        match self {
            Dialect::SqlServer => SQLSERVER_MAX_ROWS,
            _ => usize::MAX,
        }
    }
}

/// How many rows of `columns` columns go into one statement.
fn rows_per_chunk(dialect: Dialect, columns: usize, max_parameters: usize) -> usize {
    (max_parameters / columns).min(dialect.max_rows())
}

/// `insert into t (a, b) values ($1, $2), ($3, $4)` and its values, in column order.
fn build_chunk(
    dialect: Dialect,
    table: &str,
    columns: &[Cow<'static, str>],
    rows: &[Params],
) -> Result<(String, Vec<Value>)> {
    let mut sql = format!("insert into {table} ({}) values ", columns.join(", "));
    let mut values = Vec::with_capacity(rows.len() * columns.len());
    for (r, row) in rows.iter().enumerate() {
        sql.push_str(if r == 0 { "(" } else { ", (" });
        for (c, column) in columns.iter().enumerate() {
            let value = row
                .get(column)
                .ok_or_else(|| Error::MissingParameter(column.to_string()))?;
            if matches!(value, Value::List(_)) {
                return Err(Error::InvalidBulkInsert(
                    "a row value must be a single value, not a list",
                ));
            }
            values.push(value.clone());
            if c > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&dialect.placeholder(values.len()));
        }
        sql.push(')');
    }
    Ok((sql, values))
}

/// An `insert` of many rows, sent as multi-row `values` statements. Create it with
/// [`Executor::bulk_insert`]. Nothing runs until [`execute`](Self::execute) is awaited.
///
/// ```ignore
/// let inserted = db
///     .bulk_insert("users")
///     .columns(["id", "name"])
///     .rows(users) // anything `IntoParams`, such as a `#[derive(IntoParams)]` struct
///     .execute()
///     .await?;
/// ```
///
/// Rows are split into statements that stay under the database's limits (parameters per
/// statement, rows per `values` list on SQL Server), so a large input costs one round
/// trip per chunk rather than per row.
///
/// When the rows need more than one statement, they run inside a transaction (a
/// savepoint when the executor already is in one), so the insert is all or nothing. A
/// single statement is atomic on its own.
///
/// The table and column names are put into the SQL as written, not quoted or escaped:
/// pass trusted identifiers only. Values are always bound as parameters.
#[must_use = "a bulk insert does nothing until `execute` is awaited"]
pub struct BulkInsert<'e, E: Executor> {
    exec: &'e mut E,
    table: String,
    columns: Vec<Cow<'static, str>>,
    rows: Vec<Params>,
    max_parameters: Option<usize>,
}

impl<'e, E: Executor> BulkInsert<'e, E> {
    pub(crate) fn new(exec: &'e mut E, table: String) -> Self {
        Self {
            exec,
            table,
            columns: Vec::new(),
            rows: Vec::new(),
            max_parameters: None,
        }
    }

    /// The columns to fill, in the order written in the statement. Each row must supply
    /// a parameter of the same name for every one; other parameters of a row are ignored.
    pub fn columns<I, S>(mut self, columns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<Cow<'static, str>>,
    {
        self.columns = columns.into_iter().map(Into::into).collect();
        self
    }

    /// Adds one row.
    pub fn row(mut self, row: impl IntoParams) -> Self {
        self.rows.push(row.into_params());
        self
    }

    /// Adds many rows.
    pub fn rows<I>(mut self, rows: I) -> Self
    where
        I: IntoIterator,
        I::Item: IntoParams,
    {
        self.rows
            .extend(rows.into_iter().map(IntoParams::into_params));
        self
    }

    /// Lowers the number of bind parameters per statement below the database's limit
    /// (PostgreSQL 65,535, SQLite 32,766, SQL Server 2,000). A higher value has no effect.
    pub fn max_parameters(mut self, max: usize) -> Self {
        self.max_parameters = Some(max);
        self
    }

    /// Runs the insert and returns the total number of rows inserted. No rows means no
    /// statement. Fails with [`Error::InvalidBulkInsert`] without sending anything when
    /// no columns were given or a single row has more columns than a statement can bind.
    pub async fn execute(self) -> Result<u64> {
        let BulkInsert {
            exec,
            table,
            columns,
            mut rows,
            max_parameters,
        } = self;
        if columns.is_empty() {
            return Err(Error::InvalidBulkInsert("no columns given"));
        }
        if rows.is_empty() {
            return Ok(0);
        }
        let dialect = exec.dialect();
        // The same limit `rewrite_named_parameters` enforces for every other statement.
        let limit = max_parameters.map_or(dialect.max_parameters(), |m| {
            m.min(dialect.max_parameters())
        });
        let per_chunk = rows_per_chunk(dialect, columns.len(), limit);
        if per_chunk == 0 {
            return Err(Error::InvalidBulkInsert(
                "a row has more columns than a statement can bind",
            ));
        }
        let mode = exec.boolean_mode();
        rows.iter_mut().for_each(|row| row.apply_boolean_mode(mode));

        if rows.len() <= per_chunk {
            let (sql, values) = build_chunk(dialect, &table, &columns, &rows)?;
            flush(exec).await?;
            return exec.run(sql, values).await;
        }
        let mut tx = exec.begin().await?;
        let mut total = 0;
        for chunk in rows.chunks(per_chunk) {
            let (sql, values) = build_chunk(dialect, &table, &columns, chunk)?;
            flush(&mut tx).await?;
            total += tx.run(sql, values).await?;
        }
        tx.commit().await?;
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params;

    fn cols(names: &[&'static str]) -> Vec<Cow<'static, str>> {
        names.iter().map(|n| Cow::Borrowed(*n)).collect()
    }

    #[test]
    fn chunk_sizes_follow_the_dialect_limits() {
        assert_eq!(rows_per_chunk(Dialect::Postgres, 3, 65_535), 21_845);
        assert_eq!(rows_per_chunk(Dialect::Sqlite, 4, 32_766), 8_191);
        // 2000 / 2 = 1000, but 2000 / 1 = 2000 is cut to the 1000-row limit.
        assert_eq!(rows_per_chunk(Dialect::SqlServer, 1, 2_000), 1_000);
        assert_eq!(rows_per_chunk(Dialect::SqlServer, 3, 2_000), 666);
        assert_eq!(rows_per_chunk(Dialect::Postgres, 70_000, 65_535), 0);
    }

    #[test]
    fn sql_uses_the_dialect_placeholders_in_column_order() {
        // The row's own name order (b, a) does not matter.
        let rows = [
            params! { "b" => 2_i64, "a" => 1_i64 },
            params! { "a" => 3_i64, "b" => 4_i64, "ignored" => 9_i64 },
        ];
        let columns = cols(&["a", "b"]);
        let (sql, values) = build_chunk(Dialect::Postgres, "t", &columns, &rows).unwrap();
        assert_eq!(sql, "insert into t (a, b) values ($1, $2), ($3, $4)");
        assert_eq!(
            values,
            [1_i64, 2, 3, 4].map(Value::from).to_vec(),
            "values follow the columns"
        );
        let (sql, _) = build_chunk(Dialect::SqlServer, "t", &columns, &rows).unwrap();
        assert_eq!(sql, "insert into t (a, b) values (@P1, @P2), (@P3, @P4)");
        let (sql, _) = build_chunk(Dialect::Sqlite, "t", &columns, &rows[..1]).unwrap();
        assert_eq!(sql, "insert into t (a, b) values (?1, ?2)");
    }

    #[test]
    fn a_missing_column_or_a_list_is_an_error() {
        let columns = cols(&["a", "b"]);
        let rows = [params! { "a" => 1_i64 }];
        assert!(matches!(
            build_chunk(Dialect::Postgres, "t", &columns, &rows),
            Err(Error::MissingParameter(name)) if name == "b"
        ));
        let rows = [params! { "a" => 1_i64, "b" => vec![1_i64, 2] }];
        assert!(matches!(
            build_chunk(Dialect::Postgres, "t", &columns, &rows),
            Err(Error::InvalidBulkInsert(_))
        ));
    }
}
