use crate::Value;
use std::collections::HashMap;

/// How Rust `bool`s are written to the database.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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

    pub(crate) fn apply(self, value: Value) -> Value {
        match value {
            Value::Bool(b) => self.convert(b),
            Value::List(items) => Value::List(items.into_iter().map(|v| self.apply(v)).collect()),
            other => other,
        }
    }
}

/// Named parameters bound to a statement.
#[derive(Debug, Clone, Default)]
pub struct Parameters {
    boolean_mode: BooleanMode,
    values: HashMap<String, Value>,
}

impl Parameters {
    pub fn new(boolean_mode: BooleanMode) -> Self {
        Self {
            boolean_mode,
            values: HashMap::new(),
        }
    }

    /// Binds `name`, converting booleans according to the [`BooleanMode`].
    pub fn set(&mut self, name: impl Into<String>, value: impl Into<Value>) {
        let value = self.boolean_mode.apply(value.into());
        self.values.insert(name.into(), value);
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.values.get(name)
    }

    pub fn as_map(&self) -> &HashMap<String, Value> {
        &self.values
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn booleans_follow_mode() {
        let mut p = Parameters::new(BooleanMode::YN);
        p.set("a", true);
        p.set("b", vec![true, false]);
        assert_eq!(p.get("a"), Some(&Value::Text("Y".into())));
        assert_eq!(
            p.get("b"),
            Some(&Value::List(vec![
                Value::Text("Y".into()),
                Value::Text("N".into())
            ]))
        );

        let mut p = Parameters::new(BooleanMode::YesNo);
        p.set("a", false);
        assert_eq!(p.get("a"), Some(&Value::Text("No".into())));

        let mut p = Parameters::default();
        p.set("a", true);
        assert_eq!(p.get("a"), Some(&Value::Bool(true)));
    }
}
