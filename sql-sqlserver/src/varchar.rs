//! Binding strings as `varchar`.
//!
//! tiberius only knows `ColumnData::String`, which `sp_executesql` always
//! declares as `nvarchar(4000)` / `nvarchar(max)`; there is no way to send a
//! `varchar` RPC parameter. Comparing an indexed `varchar` column with an
//! `nvarchar` parameter makes SQL Server convert the column (`CONVERT_IMPLICIT`)
//! and scan. So the option is implemented in the SQL text: every placeholder
//! whose bound value is a non-null `Value::Text` becomes `CAST(@Pn AS varchar(..))`.

use sql_core::Value;

/// Rewrites `@Pn` placeholders bound to text into `CAST(@Pn AS varchar(..))`.
/// Placeholders inside strings, quoted identifiers and comments are untouched.
pub(crate) fn cast_text_params(sql: &str, params: &[Value]) -> String {
    if !params.iter().any(|p| matches!(p, Value::Text(_))) {
        return sql.to_string();
    }
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len() + 32);
    let mut i = 0;
    let mut copied = 0; // start of the text not yet pushed to `out`
    while i < bytes.len() {
        match bytes[i] {
            b'\'' => i = skip_quoted(bytes, i, b'\''),
            b'"' => i = skip_quoted(bytes, i, b'"'),
            b'[' => i = skip_quoted(bytes, i, b']'),
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i = sql[i..].find('\n').map_or(bytes.len(), |n| i + n + 1);
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = skip_block_comment(bytes, i),
            b'@' => {
                let is_placeholder = matches!(bytes.get(i + 1), Some(b'P' | b'p'))
                    && (i == 0 || !is_ident(bytes[i - 1]) && bytes[i - 1] != b'@');
                let digits_start = i + 2;
                let mut end = digits_start;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                if !is_placeholder
                    || end == digits_start
                    || bytes.get(end).is_some_and(|b| is_ident(*b))
                {
                    i += 1;
                    continue;
                }
                let n: usize = sql[digits_start..end].parse().unwrap_or(0);
                if let Some(Value::Text(text)) = n.checked_sub(1).and_then(|n| params.get(n)) {
                    let ty = if text.len() > 8000 { "max" } else { "8000" };
                    out.push_str(&sql[copied..i]);
                    out.push_str(&format!("CAST({} AS varchar({ty}))", &sql[i..end]));
                    copied = end;
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    out.push_str(&sql[copied..]);
    out
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'#' || b == b'$' || b >= 0x80
}

/// Skips a quoted run starting at `start`; a doubled closing character is an
/// escape. Returns the index after it (or the end for an unterminated run).
fn skip_quoted(bytes: &[u8], start: usize, close: u8) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == close {
            if bytes.get(i + 1) == Some(&close) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

/// SQL Server block comments nest.
fn skip_block_comment(bytes: &[u8], start: usize) -> usize {
    let mut depth = 0;
    let mut i = start;
    while i + 1 < bytes.len() {
        match (bytes[i], bytes[i + 1]) {
            (b'/', b'*') => {
                depth += 1;
                i += 2;
            }
            (b'*', b'/') => {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return i;
                }
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Value {
        Value::Text(s.into())
    }

    #[test]
    fn casts_text_placeholders_only() {
        let p = [t("a"), Value::I32(1), Value::Null, t("b")];
        assert_eq!(
            cast_text_params(
                "select * from x where a = @P1 and b = @P2 and c = @P3 and d = @p4",
                &p
            ),
            "select * from x where a = CAST(@P1 AS varchar(8000)) and b = @P2 and c = @P3 and d = CAST(@p4 AS varchar(8000))"
        );
    }

    #[test]
    fn p1_is_not_matched_inside_p10() {
        let mut p = vec![Value::I32(0); 10];
        p[0] = t("a");
        assert_eq!(
            cast_text_params("@P10, @P1", &p),
            "@P10, CAST(@P1 AS varchar(8000))"
        );
        p[0] = Value::I32(0);
        p[9] = t("z");
        assert_eq!(
            cast_text_params("@P10, @P1", &p),
            "CAST(@P10 AS varchar(8000)), @P1"
        );
    }

    #[test]
    fn skips_strings_identifiers_and_comments() {
        let p = [t("a")];
        let sql =
            "select '@P1', 'it''s @P1', \"@P1\", [@P1]]x], 1 -- @P1\n/* @P1 /* @P1 */ @P1 */ , @P1";
        assert_eq!(
            cast_text_params(sql, &p),
            "select '@P1', 'it''s @P1', \"@P1\", [@P1]]x], 1 -- @P1\n/* @P1 /* @P1 */ @P1 */ , CAST(@P1 AS varchar(8000))"
        );
    }

    #[test]
    fn long_strings_use_varchar_max() {
        assert_eq!(
            cast_text_params("@P1 @P2", &[t(&"x".repeat(8000)), t(&"x".repeat(8001))]),
            "CAST(@P1 AS varchar(8000)) CAST(@P2 AS varchar(max))"
        );
    }

    #[test]
    fn untouched_without_text_and_ignores_other_variables() {
        assert_eq!(
            cast_text_params("select @P1", &[Value::I32(1)]),
            "select @P1"
        );
        let p = [t("a")];
        assert_eq!(
            cast_text_params("@@P1 @Px @P @P0 @P2", &p),
            "@@P1 @Px @P @P0 @P2"
        );
    }

    #[test]
    fn composes_with_the_transaction_guard() {
        let sql = crate::guard_sql(cast_text_params("select @P1", &[t("a")]), true);
        assert!(sql.starts_with("IF @@TRANCOUNT = 0 THROW"));
        assert!(sql.ends_with("select CAST(@P1 AS varchar(8000))"));
    }
}
