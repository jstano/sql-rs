use crate::trace::Tracker;
use crate::transaction::flush;
use crate::{
    ColumnPlan, Dialect, Error, Executor, IntoParams, Params, Result, Row, Value,
    rewrite_named_parameters,
};
use futures_util::{Stream, TryStreamExt};
use std::borrow::Cow;

type Mapper<T> = Box<dyn FnMut(&mut Row, &mut ColumnPlan) -> Result<T> + Send>;

/// A `select` with named parameters. Nothing runs until one of the `fetch*` methods is
/// awaited.
#[must_use = "a query does nothing until a fetch method is awaited"]
pub struct Query<'e, E: Executor, T> {
    exec: &'e mut E,
    text: String,
    params: Params,
    mapper: Mapper<T>,
}

impl<'e, E: Executor, T: Send + 'static> Query<'e, E, T> {
    pub(crate) fn new(exec: &'e mut E, text: String, mapper: Mapper<T>) -> Self {
        Self {
            exec,
            text,
            params: Params::new(),
            mapper,
        }
    }

    /// Binds `:name`. `Option<T>` binds NULL for `None`; a `Vec` expands in `in (:name)`.
    pub fn param(mut self, name: impl Into<Cow<'static, str>>, value: impl Into<Value>) -> Self {
        self.params.insert(name, value);
        self
    }

    /// Binds every parameter of `params` (a [`Params`], pairs, or a `#[derive(IntoParams)]` struct).
    pub fn params(mut self, params: impl IntoParams) -> Self {
        self.params.extend(params.into_params());
        self
    }

    /// Streams the rows one by one without collecting them.
    pub fn fetch(self) -> impl Stream<Item = Result<T>> + Send + 'e {
        let Query {
            exec,
            text,
            mut params,
            mut mapper,
        } = self;
        async_stream::try_stream! {
            params.apply_boolean_mode(exec.boolean_mode());
            let (text, bound) = rewrite_named_parameters(&text, exec.dialect(), &params)?;
            flush(exec).await?;
            // Dropped with the stream, so an abandoned stream is logged as well.
            let mut tracker = Tracker::start("query", &text, bound.len());
            let mut rows = exec.stream_rows(text, bound);
            let mut plan = ColumnPlan::new();
            while let Some(mut row) = rows.try_next().await.inspect_err(|e| tracker.failed(e))? {
                tracker.row();
                yield mapper(&mut row, &mut plan).inspect_err(|e| tracker.failed(e))?;
            }
            tracker.done();
        }
    }

    pub async fn fetch_all(self) -> Result<Vec<T>> {
        self.fetch().try_collect().await
    }

    /// The only row, `None` for no rows, or [`Error::TooManyRows`].
    pub async fn fetch_optional(self) -> Result<Option<T>> {
        let stream = self.fetch();
        futures_util::pin_mut!(stream);
        let first = stream.try_next().await?;
        if first.is_some() && stream.try_next().await?.is_some() {
            return Err(Error::TooManyRows);
        }
        Ok(first)
    }

    /// Exactly one row, else [`Error::NoRows`] / [`Error::TooManyRows`].
    pub async fn fetch_one(self) -> Result<T> {
        self.fetch_optional().await?.ok_or(Error::NoRows)
    }
}

/// An `insert` / `update` / `delete` with named parameters.
///
/// To read the generated key of an insert, use
/// [`execute_returning_key`](Self::execute_returning_key).
#[must_use = "a statement does nothing until execute() is awaited"]
pub struct Update<'e, E: Executor> {
    exec: &'e mut E,
    text: String,
    params: Params,
}

impl<'e, E: Executor> Update<'e, E> {
    pub(crate) fn new(exec: &'e mut E, text: String) -> Self {
        Self {
            exec,
            text,
            params: Params::new(),
        }
    }

    pub fn param(mut self, name: impl Into<Cow<'static, str>>, value: impl Into<Value>) -> Self {
        self.params.insert(name, value);
        self
    }

    pub fn params(mut self, params: impl IntoParams) -> Self {
        self.params.extend(params.into_params());
        self
    }

    /// Executes the statement, returning the rows affected.
    pub async fn execute(self) -> Result<u64> {
        let Update {
            exec,
            text,
            mut params,
        } = self;
        params.apply_boolean_mode(exec.boolean_mode());
        let (text, bound) = rewrite_named_parameters(&text, exec.dialect(), &params)?;
        flush(exec).await?;
        let mut tracker = Tracker::start("update", &text, bound.len());
        let result = exec.run(text, bound).await;
        tracker.record_count(&result);
        result
    }

    /// Executes a single-row `insert` and returns the key the database generated.
    /// Write the statement without a `returning` or `output` clause.
    ///
    /// * PostgreSQL and SQLite append `returning column`. The name is SQL text, so never take it
    ///   from user input; quote it (`"\"Id\""`) if the column needs quoting.
    /// * SQL Server reads `SCOPE_IDENTITY()`, so `column` is ignored and only
    ///   `identity` columns work. For sequence or `newid()` keys, write a query with
    ///   `output`.
    ///
    /// Fails with [`Error::NoRows`] or [`Error::TooManyRows`] if the statement did not
    /// insert exactly one row. The statement has still run by then, so use a
    /// transaction if that must be undone.
    ///
    /// ```ignore
    /// let id: i64 = db
    ///     .update("insert into item (name) values (:name)")
    ///     .param("name", "apple")
    ///     .execute_returning_key("id")
    ///     .await?;
    /// ```
    pub async fn execute_returning_key<T>(self, column: &str) -> Result<T>
    where
        T: TryFrom<Value, Error = Error>,
    {
        let Update {
            exec,
            text,
            mut params,
        } = self;
        params.apply_boolean_mode(exec.boolean_mode());
        let dialect = exec.dialect();
        let (text, bound) = rewrite_named_parameters(&text, dialect, &params)?;
        let text = dialect.returning_key_sql(&text, column);
        flush(exec).await?;
        let mut tracker = Tracker::start("insert returning key", &text, bound.len());
        // Read to the end: an error can follow the rows.
        let rows: Result<Vec<Row>> = exec.stream_rows(text, bound).try_collect().await;
        let mut rows = match rows {
            Ok(rows) => {
                tracker.set_rows(rows.len() as u64);
                tracker.done();
                rows
            }
            Err(e) => {
                tracker.failed(&e);
                return Err(e);
            }
        };

        let inserted = match dialect {
            Dialect::Postgres | Dialect::Sqlite => rows.len() as i64,
            Dialect::SqlServer => rows.first_mut().ok_or(Error::NoRows)?.take::<i64>(0)?,
        };
        match inserted {
            0 => Err(Error::NoRows),
            1 => rows[0].take(match dialect {
                Dialect::Postgres | Dialect::Sqlite => 0,
                Dialect::SqlServer => 1,
            }),
            _ => Err(Error::TooManyRows),
        }
    }

    /// Executes the statement once per item, binding each item's parameters on top of
    /// any already set. Wrap it in a transaction to make the batch atomic. Returns the
    /// rows affected per item.
    pub async fn execute_batch<I>(self, batch: I) -> Result<Vec<u64>>
    where
        I: IntoIterator,
        I::Item: IntoParams,
    {
        let Update { exec, text, params } = self;
        let mode = exec.boolean_mode();
        let dialect = exec.dialect();
        let mut counts = Vec::new();
        for item in batch {
            let mut all = params.clone();
            all.extend(item.into_params());
            all.apply_boolean_mode(mode);
            let (text, bound) = rewrite_named_parameters(&text, dialect, &all)?;
            flush(exec).await?;
            let mut tracker = Tracker::start("update", &text, bound.len());
            let result = exec.run(text, bound).await;
            tracker.record_count(&result);
            counts.push(result?);
        }
        Ok(counts)
    }
}
