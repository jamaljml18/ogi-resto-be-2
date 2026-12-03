use regex::Regex;
use std::sync::OnceLock;

fn ws_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").expect("valid ws regex"))
}

fn pt_bmt_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^pt\.? (?:bmt|bright mobile (?:telecommunication|telecommuncation|telecommunications))$",
        )
        .expect("valid pt bmt regex")
    })
}

pub fn normalize_company(value: &str) -> String {
    let trimmed = value.trim();
    let collapsed = ws_regex().replace_all(trimmed, " ");
    if pt_bmt_regex().is_match(&collapsed) {
        "PT BMT".to_string()
    } else {
        collapsed.into_owned()
    }
}

pub fn identity_part(value: &str) -> String {
    value.trim().to_lowercase()
}

/// Anchored, escaped literal regex avoids LIKE wildcard aliases in company/division values.
pub fn exact_identity_pattern(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 4);
    out.push('^');
    for ch in value.trim().chars() {
        if matches!(
            ch,
            '\\' | '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('$');
    out
}
