use crate::{Dialect, Error, Params, Result, Value};
use std::collections::HashMap;

/// Rewrites `:name` parameters to the dialect's positional placeholders.
///
/// * a name used several times is bound once and the placeholder reused;
/// * a [`Value::List`] expands to a comma-separated placeholder list;
/// * on PostgreSQL, dollar-quoted strings (`$$..$$`, `$tag$..$tag$`) and `E'..'` escape
///   strings are copied verbatim, and a `:` directly after an identifier character or
///   digit (an array slice such as `a[1:n]`) is not a parameter;
/// * string literals, quoted identifiers, comments, `::` casts, (SQL Server, SQLite)
///   `[bracketed]` and (SQLite) backtick identifiers are left untouched.
pub fn rewrite_named_parameters(
    sql: &str,
    dialect: Dialect,
    params: &Params,
) -> Result<(String, Vec<Value>)> {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut bound: Vec<Value> = Vec::new();
    let mut scalar_index: HashMap<String, usize> = HashMap::new();
    let postgres = dialect == Dialect::Postgres;
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        match c {
            '$' if postgres && !prev_is_ident(&chars, i) => match dollar_tag_len(&chars, i) {
                Some(len) => i = copy_dollar_quoted(&chars, i, len, &mut out),
                None => {
                    out.push(c);
                    i += 1;
                }
            },
            'e' | 'E'
                if postgres && chars.get(i + 1) == Some(&'\'') && !prev_is_ident(&chars, i) =>
            {
                out.push(c);
                i = copy_escape_string(&chars, i + 1, &mut out);
            }
            '\'' | '"' => i = copy_quoted(&chars, i, c, &mut out),
            '[' if matches!(dialect, Dialect::SqlServer | Dialect::Sqlite) => {
                i = copy_quoted(&chars, i, ']', &mut out)
            }
            '`' if dialect == Dialect::Sqlite => i = copy_quoted(&chars, i, '`', &mut out),
            '-' if chars.get(i + 1) == Some(&'-') => {
                while i < chars.len() && chars[i] != '\n' {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                out.push_str("/*");
                i += 2;
                while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                    out.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() {
                    out.push_str("*/");
                    i += 2;
                }
            }
            ':' if chars.get(i + 1) == Some(&':') => {
                out.push_str("::");
                i += 2;
            }
            ':' if chars
                .get(i + 1)
                .is_some_and(|n| n.is_alphabetic() || *n == '_')
                && !(postgres && prev_is_ident(&chars, i)) =>
            {
                let start = i + 1;
                let mut end = start;
                while end < chars.len() && (chars[end].is_alphanumeric() || chars[end] == '_') {
                    end += 1;
                }
                let name: String = chars[start..end].iter().collect();
                let value = params
                    .get(&name)
                    .ok_or_else(|| Error::MissingParameter(name.clone()))?;

                match value {
                    Value::List(items) => {
                        if items.is_empty() {
                            return Err(Error::EmptyCollection(name));
                        }
                        let placeholders: Vec<String> = items
                            .iter()
                            .map(|item| {
                                bound.push(item.clone());
                                dialect.placeholder(bound.len())
                            })
                            .collect();
                        out.push_str(&placeholders.join(", "));
                    }
                    scalar => {
                        let index = *scalar_index.entry(name).or_insert_with(|| {
                            bound.push(scalar.clone());
                            bound.len()
                        });
                        out.push_str(&dialect.placeholder(index));
                    }
                }
                i = end;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }

    Ok((out, bound))
}

fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn prev_is_ident(chars: &[char], i: usize) -> bool {
    i > 0 && is_ident_char(chars[i - 1])
}

/// If a dollar-quote tag (`$$` or `$tag$`) starts at `start`, returns its length
/// including both `$`. A tag is an identifier not starting with a digit, so `$1` is not one.
fn dollar_tag_len(chars: &[char], start: usize) -> Option<usize> {
    let mut end = start + 1;
    match chars.get(end) {
        Some('$') => return Some(2),
        Some(c) if c.is_alphabetic() || *c == '_' => end += 1,
        _ => return None,
    }
    while chars
        .get(end)
        .is_some_and(|c| c.is_alphanumeric() || *c == '_')
    {
        end += 1;
    }
    (chars.get(end) == Some(&'$')).then(|| end + 1 - start)
}

/// Copies a dollar-quoted string whose opening tag (`tag_len` chars) starts at `start`,
/// through the matching closing tag, or to the end of input if unterminated.
fn copy_dollar_quoted(chars: &[char], start: usize, tag_len: usize, out: &mut String) -> usize {
    let tag = &chars[start..start + tag_len];
    let mut i = start + tag_len;
    out.extend(tag);
    while i < chars.len() {
        if chars[i..].starts_with(tag) {
            out.extend(tag);
            return i + tag_len;
        }
        out.push(chars[i]);
        i += 1;
    }
    i
}

/// Copies an `E'...'` body starting at the opening quote: a backslash escapes the next
/// character, and a doubled quote is an escaped quote. Returns the next index.
fn copy_escape_string(chars: &[char], start: usize, out: &mut String) -> usize {
    out.push('\'');
    let mut i = start + 1;
    while i < chars.len() {
        let c = chars[i];
        out.push(c);
        i += 1;
        match c {
            '\\' => {
                if let Some(&next) = chars.get(i) {
                    out.push(next);
                    i += 1;
                }
            }
            '\'' => {
                if chars.get(i) == Some(&'\'') {
                    out.push('\'');
                    i += 1;
                } else {
                    return i;
                }
            }
            _ => {}
        }
    }
    i
}

/// Copies a quoted run starting at `start` (opening quote) through its closing
/// `close` character; a doubled closing character is an escape. Returns the next index.
fn copy_quoted(chars: &[char], start: usize, close: char, out: &mut String) -> usize {
    out.push(chars[start]);
    let mut i = start + 1;
    while i < chars.len() {
        out.push(chars[i]);
        if chars[i] == close {
            if chars.get(i + 1) == Some(&close) {
                out.push(close);
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, Value)]) -> Params {
        let mut params = Params::new();
        for (k, v) in pairs {
            params.insert(k.to_string(), v.clone());
        }
        params
    }

    #[test]
    fn postgres_placeholders_and_reuse() {
        let p = params(&[("a", Value::I32(1)), ("b", Value::I32(2))]);
        let (sql, bound) =
            rewrite_named_parameters("select :a, :b, :a", Dialect::Postgres, &p).unwrap();
        assert_eq!(sql, "select $1, $2, $1");
        assert_eq!(bound, vec![Value::I32(1), Value::I32(2)]);
    }

    #[test]
    fn sqlserver_placeholders() {
        let p = params(&[("a", Value::I32(1))]);
        let (sql, _) = rewrite_named_parameters("where x = :a", Dialect::SqlServer, &p).unwrap();
        assert_eq!(sql, "where x = @P1");
    }

    #[test]
    fn lists_expand() {
        let p = params(&[
            ("s", Value::Text("x".into())),
            (
                "ids",
                Value::List(vec![Value::I64(1), Value::I64(2), Value::I64(3)]),
            ),
        ]);
        let (sql, bound) =
            rewrite_named_parameters("where s = :s and id in (:ids)", Dialect::Postgres, &p)
                .unwrap();
        assert_eq!(sql, "where s = $1 and id in ($2, $3, $4)");
        assert_eq!(bound.len(), 4);
    }

    #[test]
    fn empty_list_is_an_error() {
        let p = params(&[("ids", Value::List(vec![]))]);
        assert!(matches!(
            rewrite_named_parameters("id in (:ids)", Dialect::Postgres, &p),
            Err(Error::EmptyCollection(_))
        ));
    }

    #[test]
    fn missing_parameter_is_an_error() {
        assert!(matches!(
            rewrite_named_parameters("select :nope", Dialect::Postgres, &Params::new()),
            Err(Error::MissingParameter(n)) if n == "nope"
        ));
    }

    #[test]
    fn leaves_literals_comments_casts_and_identifiers_alone() {
        let p = params(&[("a", Value::I32(1))]);
        let sql =
            "select ':no', \":no\", x::int, 'it''s :no' -- :no\n/* :no */ from t where y = :a";
        let (out, bound) = rewrite_named_parameters(sql, Dialect::Postgres, &p).unwrap();
        assert_eq!(
            out,
            "select ':no', \":no\", x::int, 'it''s :no' -- :no\n/* :no */ from t where y = $1"
        );
        assert_eq!(bound.len(), 1);

        let (out, _) =
            rewrite_named_parameters("select [a:b] where y = :a", Dialect::SqlServer, &p).unwrap();
        assert_eq!(out, "select [a:b] where y = @P1");
    }

    #[test]
    fn sqlite_placeholders_and_identifiers() {
        let p = params(&[("a", Value::I32(1))]);
        let (out, _) =
            rewrite_named_parameters("select [:x], `:y`, :a, :a", Dialect::Sqlite, &p).unwrap();
        assert_eq!(out, "select [:x], `:y`, ?1, ?1");
    }

    #[test]
    fn array_slices_are_not_parameters() {
        let (out, _) =
            rewrite_named_parameters("select a[1:2]", Dialect::Postgres, &Params::new()).unwrap();
        assert_eq!(out, "select a[1:2]");
    }

    fn pg(sql: &str, pairs: &[(&str, Value)]) -> (String, Vec<Value>) {
        rewrite_named_parameters(sql, Dialect::Postgres, &params(pairs)).unwrap()
    }

    #[test]
    fn dollar_quoted_strings_are_verbatim() {
        let a = [("a", Value::I32(1))];
        let (out, bound) = pg("select $$ :a 'x $$, :a", &a);
        assert_eq!(out, "select $$ :a 'x $$, $1");
        assert_eq!(bound.len(), 1);
        let (out, _) = pg("select $fn$ :a $$ $fn$, :a", &a);
        assert_eq!(out, "select $fn$ :a $$ $fn$, $1");
        let (out, _) = pg("select $a$ x $b$ :a $b$ y $a$ :a", &a);
        assert_eq!(out, "select $a$ x $b$ :a $b$ y $a$ $1");
    }

    #[test]
    fn unterminated_dollar_quote_copies_to_end() {
        let (out, bound) = pg("select $$ :a", &[]);
        assert_eq!(out, "select $$ :a");
        assert!(bound.is_empty());
    }

    #[test]
    fn typed_null_binds_once_and_keeps_its_type() {
        use crate::NullKind;
        let null = Value::TypedNull(NullKind::Bytes);
        let (out, bound) = pg("select :a, :a", &[("a", null.clone())]);
        assert_eq!(out, "select $1, $1");
        assert_eq!(bound, vec![null]);
    }

    #[test]
    fn dollar_placeholders_are_left_alone() {
        let (out, _) = pg("select $1, $2 where x = :a", &[("a", Value::I32(1))]);
        assert_eq!(out, "select $1, $2 where x = $1");
    }

    #[test]
    fn dollar_quotes_only_apply_to_postgres() {
        let p = params(&[("a", Value::I32(1))]);
        let (out, _) = rewrite_named_parameters("select $$ :a $$", Dialect::Sqlite, &p).unwrap();
        assert_eq!(out, "select $$ ?1 $$");
    }

    #[test]
    fn escape_strings() {
        let a = [("a", Value::I32(1))];
        let (out, _) = pg(r"select E'it\'s :a', e'x\\', :a", &a);
        assert_eq!(out, r"select E'it\'s :a', e'x\\', $1");
        let (out, _) = pg("select E'it''s :a', :a", &a);
        assert_eq!(out, "select E'it''s :a', $1");
    }

    #[test]
    fn e_at_end_of_identifier_is_not_an_escape_prefix() {
        // `some'\\'` is an identifier followed by an ordinary string `'\\'`.
        let (out, _) = pg(r"select some'\' , :a", &[("a", Value::I32(1))]);
        assert_eq!(out, r"select some'\' , $1");
    }

    #[test]
    fn colon_after_identifier_or_digit_is_not_a_parameter() {
        let a = [("a", Value::I32(1))];
        let (out, bound) = pg("select arr[1:n], arr[i:n] where x in (:a)", &a);
        assert_eq!(out, "select arr[1:n], arr[i:n] where x in ($1)");
        assert_eq!(bound.len(), 1);
        for sql in ["(:a)", "x=:a", "x,:a", "x :a", "x\n:a"] {
            let (out, bound) = pg(sql, &a);
            assert!(out.contains("$1"), "{sql}");
            assert_eq!(bound.len(), 1);
        }
    }
}
