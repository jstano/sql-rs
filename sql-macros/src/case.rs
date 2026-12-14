//! `rename_all` case conversions (serde's set, with the same rules).

/// Splits an identifier into words: on `_` / `-`, at a lower-to-upper step, and before
/// the last capital of an acronym run (`HTTPServer` -> `HTTP`, `Server`).
fn words(s: &str) -> Vec<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if c == '_' || c == '-' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if c.is_uppercase() && !cur.is_empty() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            if prev.is_lowercase() || prev.is_ascii_digit() || (prev.is_uppercase() && next_lower) {
                out.push(std::mem::take(&mut cur));
            }
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn capitalize(w: &str) -> String {
    let mut it = w.chars();
    match it.next() {
        Some(f) => f.to_uppercase().collect::<String>() + &it.as_str().to_lowercase(),
        None => String::new(),
    }
}

pub const RULES: &str = "lowercase, UPPERCASE, snake_case, SCREAMING_SNAKE_CASE, camelCase, \
                         PascalCase, kebab-case, SCREAMING-KEBAB-CASE";

/// Applies the rule; `None` for an unknown rule name. `lowercase` / `UPPERCASE` only
/// change the case of the identifier (they keep its underscores), as in serde.
pub fn apply(rule: &str, name: &str) -> Option<String> {
    let lower = |sep: &str| {
        words(name)
            .iter()
            .map(|w| w.to_lowercase())
            .collect::<Vec<_>>()
            .join(sep)
    };
    Some(match rule {
        "lowercase" => name.to_lowercase(),
        "UPPERCASE" => name.to_uppercase(),
        "snake_case" => lower("_"),
        "SCREAMING_SNAKE_CASE" => lower("_").to_uppercase(),
        "kebab-case" => lower("-"),
        "SCREAMING-KEBAB-CASE" => lower("-").to_uppercase(),
        "PascalCase" => words(name).iter().map(|w| capitalize(w)).collect(),
        "camelCase" => {
            let pascal: String = words(name).iter().map(|w| capitalize(w)).collect();
            let mut it = pascal.chars();
            match it.next() {
                Some(f) => f.to_lowercase().collect::<String>() + it.as_str(),
                None => String::new(),
            }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::apply;

    #[test]
    fn converts_variants_and_fields() {
        let cases = [
            ("snake_case", "InProgress", "in_progress"),
            ("snake_case", "HTTPServer", "http_server"),
            ("SCREAMING_SNAKE_CASE", "InProgress", "IN_PROGRESS"),
            ("kebab-case", "InProgress", "in-progress"),
            ("camelCase", "InProgress", "inProgress"),
            ("camelCase", "first_name", "firstName"),
            ("PascalCase", "first_name", "FirstName"),
            ("lowercase", "InProgress", "inprogress"),
            ("lowercase", "first_name", "first_name"),
            ("UPPERCASE", "first_name", "FIRST_NAME"),
            ("snake_case", "first_name", "first_name"),
        ];
        for (rule, input, want) in cases {
            assert_eq!(apply(rule, input).unwrap(), want, "{rule} {input}");
        }
        assert!(apply("nope", "x").is_none());
    }
}
