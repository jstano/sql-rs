use crate::{Error, Result, Row, Value};
use std::sync::Arc;

/// Builds a value from a result row. Derive it with `#[derive(FromRow)]`, implement
/// it by hand, or use the tuple implementations (columns are read by position).
pub trait FromRow: Sized {
    fn from_row(row: &mut Row) -> Result<Self>;

    /// Like [`from_row`](Self::from_row), but may keep the resolved column positions in
    /// `plan` between rows of one result set. Used by `Query`; the derive overrides it.
    #[doc(hidden)]
    fn from_row_planned(row: &mut Row, plan: &mut ColumnPlan) -> Result<Self> {
        let _ = plan;
        Self::from_row(row)
    }
}

/// The column positions a derived `FromRow` resolved for one result set, reused for
/// every row of it. Opaque; only the derive and `Query` use it.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct ColumnPlan {
    columns: Option<Arc<[String]>>,
    indices: Vec<Option<usize>>,
    builds: usize,
    /// One sub-plan per `#[sql(flatten)]` field, in field order.
    children: Vec<ColumnPlan>,
}

impl ColumnPlan {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many times the plan was (re)built.
    pub fn builds(&self) -> usize {
        self.builds
    }

    /// Resolves `names` against the row's columns unless the plan was already built
    /// for this very column list (`Arc` identity; a new result set has a new `Arc`).
    pub fn prepare(&mut self, row: &Row, names: &[&str]) {
        if let Some(columns) = &self.columns
            && Arc::ptr_eq(columns, row.columns_arc())
            && self.indices.len() == names.len()
        {
            return;
        }
        self.indices.clear();
        self.indices
            .extend(names.iter().map(|name| row.position(name)));
        self.columns = Some(Arc::clone(row.columns_arc()));
        self.builds += 1;
    }

    /// The plan of the `n`th `#[sql(flatten)]` field. The nested type resolves its own
    /// columns against the row, so it rebuilds exactly when the row's columns change.
    pub fn child(&mut self, n: usize) -> &mut ColumnPlan {
        if self.children.len() <= n {
            self.children.resize_with(n + 1, ColumnPlan::default);
        }
        &mut self.children[n]
    }

    pub(crate) fn index(&self, field: usize) -> Option<usize> {
        self.indices.get(field).copied().flatten()
    }
}

macro_rules! impl_from_row_tuple {
    ($($name:ident : $idx:tt),+) => {
        impl<$($name),+> FromRow for ($($name,)+)
        where
            $($name: TryFrom<Value, Error = Error>),+
        {
            fn from_row(row: &mut Row) -> Result<Self> {
                Ok(($(row.take::<$name>($idx)?,)+))
            }
        }
    };
}

impl_from_row_tuple!(A: 0);
impl_from_row_tuple!(A: 0, B: 1);
impl_from_row_tuple!(A: 0, B: 1, C: 2);
impl_from_row_tuple!(A: 0, B: 1, C: 2, D: 3);
impl_from_row_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4);
impl_from_row_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5);

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    struct Person {
        id: i64,
        name: String,
    }

    impl FromRow for Person {
        fn from_row(row: &mut Row) -> Result<Self> {
            Ok(Person {
                id: row.take("id")?,
                name: row.take("name")?,
            })
        }

        fn from_row_planned(row: &mut Row, plan: &mut ColumnPlan) -> Result<Self> {
            plan.prepare(row, &["id", "name"]);
            Ok(Person {
                id: row.take_planned(plan, 0, "id")?,
                name: row.take_planned(plan, 1, "name")?,
            })
        }
    }

    fn row(columns: &Arc<[String]>, values: Vec<Value>) -> Row {
        Row::new(Arc::clone(columns), values)
    }

    fn cols(names: &[&str]) -> Arc<[String]> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn plan_is_built_once_and_reused() {
        let columns = cols(&["NAME", "Id"]);
        let mut plan = ColumnPlan::new();
        for n in 0..3 {
            let mut r = row(&columns, vec![Value::Text("a".into()), Value::I32(n)]);
            let p = Person::from_row_planned(&mut r, &mut plan).unwrap();
            assert_eq!(
                p,
                Person {
                    id: n as i64,
                    name: "a".into()
                }
            );
        }
        assert_eq!(plan.builds(), 1);
    }

    #[test]
    fn plan_is_rebuilt_when_the_columns_change() {
        let mut plan = ColumnPlan::new();
        let first = cols(&["id", "name"]);
        let second = cols(&["name", "id"]);
        let mut r = row(&first, vec![Value::I32(1), Value::Text("a".into())]);
        Person::from_row_planned(&mut r, &mut plan).unwrap();
        let mut r = row(&second, vec![Value::Text("b".into()), Value::I32(2)]);
        let p = Person::from_row_planned(&mut r, &mut plan).unwrap();
        assert_eq!(
            p,
            Person {
                id: 2,
                name: "b".into()
            }
        );
        assert_eq!(plan.builds(), 2);
    }

    #[test]
    fn missing_column_names_it() {
        let columns = cols(&["id"]);
        let mut plan = ColumnPlan::new();
        let mut r = row(&columns, vec![Value::I32(1)]);
        let err = Person::from_row_planned(&mut r, &mut plan).unwrap_err();
        assert!(
            matches!(err, Error::NoSuchColumn(ref n) if n == "name"),
            "{err}"
        );
    }

    #[test]
    fn conversion_error_names_the_column() {
        let columns = cols(&["id", "name"]);
        let mut plan = ColumnPlan::new();
        let mut r = row(
            &columns,
            vec![Value::Text("x".into()), Value::Text("a".into())],
        );
        let err = Person::from_row_planned(&mut r, &mut plan).unwrap_err();
        assert_eq!(
            err.to_string(),
            "cannot convert column \"id\" (Text) to i64"
        );
    }
}
