use crate::{ColumnPlan, Error, Result, Value};
use std::sync::Arc;

/// A result row: column names plus backend-agnostic [`Value`]s.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    columns: Arc<[String]>,
    values: Vec<Value>,
}

impl Row {
    pub fn new(columns: Arc<[String]>, values: Vec<Value>) -> Self {
        debug_assert_eq!(
            columns.len(),
            values.len(),
            "row has {} column names but {} values",
            columns.len(),
            values.len()
        );
        Self { columns, values }
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    #[doc(hidden)]
    pub fn columns_arc(&self) -> &Arc<[String]> {
        &self.columns
    }

    /// The position of the first column named `name` (case-insensitive) that has a value.
    pub(crate) fn position(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.eq_ignore_ascii_case(name))
            .filter(|i| *i < self.values.len())
    }

    /// [`take`](Self::take) for a field of a derived `FromRow`, by the position `plan`
    /// resolved for it. Errors name the column `name`, as `take(name)` does.
    #[doc(hidden)]
    pub fn take_planned<T>(&mut self, plan: &ColumnPlan, field: usize, name: &str) -> Result<T>
    where
        T: TryFrom<Value, Error = Error>,
    {
        let missing = || Error::NoSuchColumn(name.to_string());
        let i = plan.index(field).ok_or_else(missing)?;
        let slot = self.values.get_mut(i).ok_or_else(missing)?;
        let value = std::mem::replace(slot, Value::Null);
        T::try_from(value).map_err(|e| e.in_column(|| name.to_string()))
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Reads a column by position or (case-insensitive) name, cloning the value.
    pub fn try_get<T>(&self, index: impl ColumnIndex) -> Result<T>
    where
        T: TryFrom<Value, Error = Error>,
    {
        let i = index.resolve(self)?;
        let value = self.values.get(i).ok_or_else(|| index.missing())?;
        T::try_from(value.clone()).map_err(|e| e.in_column(|| index.describe(self, i)))
    }

    /// Moves a column out of the row without cloning, leaving `NULL` behind. Reading
    /// the same column twice with `take` yields `NULL` the second time.
    pub fn take<T>(&mut self, index: impl ColumnIndex) -> Result<T>
    where
        T: TryFrom<Value, Error = Error>,
    {
        let i = index.resolve(self)?;
        let slot = self.values.get_mut(i).ok_or_else(|| index.missing())?;
        let value = std::mem::replace(slot, Value::Null);
        T::try_from(value).map_err(|e| e.in_column(|| index.describe(self, i)))
    }

    pub fn value(&self, index: impl ColumnIndex) -> Result<&Value> {
        let i = index.resolve(self)?;
        self.values.get(i).ok_or_else(|| index.missing())
    }
}

/// A column position (`usize`) or case-insensitive name (`&str`), accepted by
/// [`Row::try_get`], [`Row::take`] and [`Row::value`].
///
/// This trait is sealed: it cannot be implemented outside sql-rs, and its lookup
/// methods are private, so they can change without breaking callers.
pub trait ColumnIndex: sealed::Lookup {}

impl ColumnIndex for usize {}
impl ColumnIndex for &str {}

mod sealed {
    use super::{Error, Result, Row};

    /// The lookup behind [`ColumnIndex`](super::ColumnIndex). Public in a private
    /// module, so nothing outside this crate can name, implement or call it.
    pub trait Lookup {
        /// Resolves to a position in the row's values.
        fn resolve(&self, row: &Row) -> Result<usize>;

        /// How this index is named in errors; `i` is the resolved position.
        fn describe(&self, _row: &Row, i: usize) -> String {
            format!("#{i}")
        }

        /// The error for an index that resolved but has no value.
        fn missing(&self) -> Error {
            Error::NoSuchColumn("column has no value".to_string())
        }
    }
}

use sealed::Lookup;

impl Lookup for usize {
    fn resolve(&self, row: &Row) -> Result<usize> {
        if *self < row.len() {
            Ok(*self)
        } else {
            Err(Error::NoSuchColumn(format!("#{self}")))
        }
    }

    fn missing(&self) -> Error {
        Error::NoSuchColumn(format!("#{self}"))
    }
}

impl Lookup for &str {
    fn resolve(&self, row: &Row) -> Result<usize> {
        row.position(self)
            .ok_or_else(|| Error::NoSuchColumn((*self).to_string()))
    }

    fn describe(&self, _row: &Row, _i: usize) -> String {
        (*self).to_string()
    }

    fn missing(&self) -> Error {
        Error::NoSuchColumn((*self).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row() -> Row {
        Row::new(
            vec!["Id".to_string(), "name".to_string()].into(),
            vec![Value::I32(7), Value::Text("x".into())],
        )
    }

    #[test]
    fn get_by_name_and_index() {
        let row = row();
        assert_eq!(row.try_get::<i64>("id").unwrap(), 7);
        assert_eq!(row.try_get::<String>(1).unwrap(), "x");
        assert!(row.try_get::<String>("nope").is_err());
        assert!(row.try_get::<String>(2).is_err());
    }

    #[test]
    fn conversion_errors_name_the_column() {
        let mut row = row();
        let err = row.try_get::<i64>("name").unwrap_err();
        assert_eq!(
            err.to_string(),
            "cannot convert column \"name\" (Text) to i64"
        );
        let err = row.take::<i64>(1).unwrap_err();
        assert_eq!(err.to_string(), "cannot convert column #1 (Text) to i64");
    }

    #[test]
    fn mismatched_row_never_panics() {
        // Bypass `Row::new` (its debug assert) to model a release-build mismatch.
        let mut row = Row {
            columns: vec!["a".to_string(), "b".to_string()].into(),
            values: vec![Value::I32(1)],
        };
        assert_eq!(row.try_get::<i32>("a").unwrap(), 1);
        assert!(matches!(
            row.try_get::<i32>("b"),
            Err(Error::NoSuchColumn(_))
        ));
        assert!(matches!(row.take::<i32>("b"), Err(Error::NoSuchColumn(_))));
        assert!(matches!(row.value("b"), Err(Error::NoSuchColumn(_))));
        assert!(matches!(row.value(1), Err(Error::NoSuchColumn(_))));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "column names")]
    fn new_rejects_mismatched_lengths_in_debug() {
        Row::new(vec!["a".to_string()].into(), vec![]);
    }

    #[test]
    fn take_moves_value_out() {
        let mut row = row();
        assert_eq!(row.take::<String>("name").unwrap(), "x");
        assert_eq!(row.take::<Option<String>>("name").unwrap(), None);
    }
}
