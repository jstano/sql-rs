use crate::{NullKind, Value};
use std::borrow::Cow;

/// How Rust `bool`s are written to the database.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum BooleanMode {
    /// Native boolean / bit column.
    #[default]
    Native,
    /// `'Y'` / `'N'`.
    YN,
    /// `'Yes'` / `'No'`.
    YesNo,
}

impl BooleanMode {
    pub fn convert(self, value: bool) -> Value {
        match self {
            BooleanMode::Native => Value::Bool(value),
            BooleanMode::YN => Value::Text(if value { "Y" } else { "N" }.into()),
            BooleanMode::YesNo => Value::Text(if value { "Yes" } else { "No" }.into()),
        }
    }

    /// The NULL type a bool column has in this mode.
    fn null_kind(self) -> NullKind {
        match self {
            BooleanMode::Native => NullKind::Bool,
            BooleanMode::YN | BooleanMode::YesNo => NullKind::Text,
        }
    }

    fn apply(self, value: &mut Value) {
        match value {
            Value::Bool(b) => *value = self.convert(*b),
            Value::TypedNull(NullKind::Bool) => *value = Value::TypedNull(self.null_kind()),
            Value::List(items) | Value::Array(items) => {
                items.iter_mut().for_each(|v| self.apply(v))
            }
            _ => {}
        }
    }
}

/// A set of named parameters. Later bindings of the same name win.
///
/// Build one with [`params!`](crate::params), or derive [`IntoParams`] on a struct.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Params(Vec<(Cow<'static, str>, Value)>);

impl Params {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, name: impl Into<Cow<'static, str>>, value: impl Into<Value>) {
        self.0.push((name.into(), value.into()));
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.iter().rev().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    pub fn extend(&mut self, other: Params) {
        self.0.extend(other.0);
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn apply_boolean_mode(&mut self, mode: BooleanMode) {
        if mode != BooleanMode::Native {
            self.0.iter_mut().for_each(|(_, v)| mode.apply(v));
        }
    }
}

/// Anything that can supply named parameters (a [`Params`], pairs, or a derived struct).
pub trait IntoParams {
    fn into_params(self) -> Params;
}

impl IntoParams for Params {
    fn into_params(self) -> Params {
        self
    }
}

impl<K, V, const N: usize> IntoParams for [(K, V); N]
where
    K: Into<Cow<'static, str>>,
    V: Into<Value>,
{
    fn into_params(self) -> Params {
        let mut params = Params::new();
        for (k, v) in self {
            params.insert(k, v);
        }
        params
    }
}

impl<K, V> IntoParams for Vec<(K, V)>
where
    K: Into<Cow<'static, str>>,
    V: Into<Value>,
{
    fn into_params(self) -> Params {
        let mut params = Params::new();
        for (k, v) in self {
            params.insert(k, v);
        }
        params
    }
}

/// Builds [`Params`]: `params! { "id" => 1_i64, "name" => "x" }`.
#[macro_export]
macro_rules! params {
    ($($name:expr => $value:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut params = $crate::Params::new();
        $( params.insert($name, $value); )*
        params
    }};
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bool_nulls_follow_mode() {
        let build =
            || params! { "a" => None::<bool>, "b" => vec![None::<bool>], "c" => None::<i32> };
        let mut p = build();
        p.apply_boolean_mode(BooleanMode::YN);
        assert_eq!(p.get("a"), Some(&Value::TypedNull(NullKind::Text)));
        assert_eq!(
            p.get("b"),
            Some(&Value::List(vec![Value::TypedNull(NullKind::Text)]))
        );
        assert_eq!(p.get("c"), Some(&Value::TypedNull(NullKind::I32)));
        let mut p = build();
        p.apply_boolean_mode(BooleanMode::YesNo);
        assert_eq!(p.get("a"), Some(&Value::TypedNull(NullKind::Text)));
        let mut p = build();
        p.apply_boolean_mode(BooleanMode::Native);
        assert_eq!(p.get("a"), Some(&Value::TypedNull(NullKind::Bool)));
    }

    #[test]
    fn booleans_follow_mode() {
        let mut p = params! { "a" => true, "b" => vec![true, false] };
        p.apply_boolean_mode(BooleanMode::YN);
        assert_eq!(p.get("a"), Some(&Value::Text("Y".into())));
        assert_eq!(
            p.get("b"),
            Some(&Value::List(vec![
                Value::Text("Y".into()),
                Value::Text("N".into())
            ]))
        );

        let mut p = params! { "a" => false };
        p.apply_boolean_mode(BooleanMode::YesNo);
        assert_eq!(p.get("a"), Some(&Value::Text("No".into())));

        let mut p = params! { "a" => true };
        p.apply_boolean_mode(BooleanMode::Native);
        assert_eq!(p.get("a"), Some(&Value::Bool(true)));
    }

    #[test]
    fn boolean_mode_applies_to_array_elements() {
        let mut p = params! { "a" => crate::Array(vec![true, false]) };
        p.apply_boolean_mode(BooleanMode::YN);
        assert_eq!(
            p.get("a"),
            Some(&Value::Array(vec![
                Value::Text("Y".into()),
                Value::Text("N".into())
            ]))
        );
    }

    #[test]
    fn later_binding_wins() {
        let mut p = params! { "a" => 1_i32 };
        p.insert("a", 2_i32);
        assert_eq!(p.get("a"), Some(&Value::I32(2)));
        assert_eq!([("x", 1_i32)].into_params().get("x"), Some(&Value::I32(1)));
    }
}
