use crate::{Error, Result, Value};
use std::sync::Arc;

/// A result row: column names plus backend-agnostic [`Value`]s.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    columns: Arc<[String]>,
    values: Vec<Value>,
}

impl Row {
    pub fn new(columns: Arc<[String]>, values: Vec<Value>) -> Self {
        debug_assert_eq!(columns.len(), values.len());
        Self { columns, values }
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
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
        T::try_from(self.values[i].clone())
    }

    /// Moves a column out of the row without cloning, leaving `NULL` behind. Reading
    /// the same column twice with `take` yields `NULL` the second time.
    pub fn take<T>(&mut self, index: impl ColumnIndex) -> Result<T>
    where
        T: TryFrom<Value, Error = Error>,
    {
        let i = index.resolve(self)?;
        T::try_from(std::mem::replace(&mut self.values[i], Value::Null))
    }

    pub fn value(&self, index: impl ColumnIndex) -> Result<&Value> {
        Ok(&self.values[index.resolve(self)?])
    }
}

/// A column position or name.
pub trait ColumnIndex {
    fn resolve(&self, row: &Row) -> Result<usize>;
}

impl ColumnIndex for usize {
    fn resolve(&self, row: &Row) -> Result<usize> {
        if *self < row.len() {
            Ok(*self)
        } else {
            Err(Error::NoSuchColumn(format!("#{self}")))
        }
    }
}

impl ColumnIndex for &str {
    fn resolve(&self, row: &Row) -> Result<usize> {
        row.columns
            .iter()
            .position(|c| c.eq_ignore_ascii_case(self))
            .ok_or_else(|| Error::NoSuchColumn((*self).to_string()))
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
    fn take_moves_value_out() {
        let mut row = row();
        assert_eq!(row.take::<String>("name").unwrap(), "x");
        assert_eq!(row.take::<Option<String>>("name").unwrap(), None);
    }
}
