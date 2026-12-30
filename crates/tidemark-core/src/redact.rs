//! Masks credentials before a change reaches storage.
//!
//! Collectors redact what they know about, such as `ConfigMap` values. This is
//! the second line: pattern matching for tokens that slip into summaries,
//! diffs and links. It can miss things, so it is never the only safeguard.

use std::borrow::Cow;

use regex::Regex;
use serde_json::Value;

use crate::IncomingChange;

pub const REDACTED: &str = "[redacted]";

#[derive(Debug)]
pub struct Redactor {
    rules: Vec<(Regex, &'static str)>,
}

impl Redactor {
    /// # Panics
    ///
    /// Never in practice: the patterns are fixed and covered by tests.
    #[must_use]
    pub fn builtin() -> Self {
        let rules = [
            (r"\b(AKIA|ASIA)[0-9A-Z]{16}\b", REDACTED),
            (r"\bglpat-[0-9A-Za-z_-]{20,}", REDACTED),
            (r"\bgh[pousr]_[A-Za-z0-9]{36,}", REDACTED),
            (r"\bxox[abprs]-[0-9A-Za-z-]{10,}", REDACTED),
            (
                r"\beyJ[0-9A-Za-z_-]+\.eyJ[0-9A-Za-z_-]+\.[0-9A-Za-z_-]+",
                REDACTED,
            ),
            // No leading \b: in DB_PASSWORD the underscore is a word character.
            (
                r"(?i)(password|passwd|secret|token|api[_-]?key)(\s*[:=]\s*)[^\s&]+",
                "${1}${2}[redacted]",
            ),
            (r"://[^/\s:@]+:[^/\s@]+@", "://[redacted]@"),
        ];
        Self {
            rules: rules
                .into_iter()
                .map(|(pattern, replacement)| {
                    (
                        Regex::new(pattern).expect("built-in redaction pattern is valid"),
                        replacement,
                    )
                })
                .collect(),
        }
    }

    #[must_use]
    pub fn redact_str<'a>(&self, s: &'a str) -> Cow<'a, str> {
        let mut current = Cow::Borrowed(s);
        for (re, replacement) in &self.rules {
            let replaced = match re.replace_all(&current, *replacement) {
                Cow::Owned(owned) => Some(owned),
                Cow::Borrowed(_) => None,
            };
            if let Some(owned) = replaced {
                current = Cow::Owned(owned);
            }
        }
        current
    }

    pub fn redact(&self, change: &mut IncomingChange) {
        self.redact_in_place(&mut change.summary);
        for link in &mut change.links {
            self.redact_in_place(link);
        }
        if let Some(diff) = &mut change.diff {
            self.redact_value(diff);
        }
    }

    fn redact_in_place(&self, s: &mut String) {
        if let Cow::Owned(owned) = self.redact_str(s) {
            *s = owned;
        }
    }

    fn redact_value(&self, value: &mut Value) {
        match value {
            Value::String(s) => self.redact_in_place(s),
            Value::Array(items) => items.iter_mut().for_each(|v| self.redact_value(v)),
            Value::Object(map) => map.values_mut().for_each(|v| self.redact_value(v)),
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn redacts_each_builtin_pattern() {
        let cases = [
            ("key AKIAABCDEFGHIJKLMNOP used", "key [redacted] used"),
            ("session ASIAABCDEFGHIJKLMNOP", "session [redacted]"),
            (
                "clone with glpat-abcdefghij0123456789",
                "clone with [redacted]",
            ),
            (
                "token ghp_abcdefghijklmnopqrstuvwxyz0123456789 leaked",
                "token [redacted] leaked",
            ),
            ("bot xoxb-1234567890-abcdef", "bot [redacted]"),
            (
                "bearer eyJhbGciOi.eyJzdWIiOi.c2lnbmF0dXJl",
                "bearer [redacted]",
            ),
            ("DB_PASSWORD=hunter2", "DB_PASSWORD=[redacted]"),
            ("api_key: abc123 rest", "api_key: [redacted] rest"),
            (
                "postgres://app:s3cr3t@db.internal/orders",
                "postgres://[redacted]@db.internal/orders",
            ),
        ];
        let redactor = Redactor::builtin();
        for (input, expected) in cases {
            assert_eq!(redactor.redact_str(input), expected, "input: {input}");
        }
    }

    #[test]
    fn leaves_ordinary_text_alone() {
        let redactor = Redactor::builtin();
        let text = "image web:1.42 → web:1.43";
        assert!(matches!(redactor.redact_str(text), Cow::Borrowed(t) if t == text));
    }

    fn change_with(diff: &Value, links: &[&str]) -> IncomingChange {
        serde_json::from_value(json!({
            "occurred_at": "2026-12-30T02:14:07Z",
            "source": "kubernetes",
            "kind": "config",
            "action": "update",
            "actor": "unknown",
            "target": {},
            "summary": "env changed",
            "diff": diff,
            "links": links,
            "risk": 50,
            "raw_ref": "k8s:1",
        }))
        .unwrap()
    }

    #[test]
    fn redacts_nested_diff_strings() {
        let mut change = change_with(
            &json!({"spec": {"env": [{"name": "API_KEY", "value": "token: s3cr3t"}]}}),
            &[],
        );
        Redactor::builtin().redact(&mut change);
        assert_eq!(
            change.diff,
            Some(json!({"spec": {"env": [{"name": "API_KEY", "value": "token: [redacted]"}]}}))
        );
    }

    #[test]
    fn redacts_tokens_in_link_query() {
        let mut change = change_with(
            &Value::Null,
            &["https://ci.example.com/run?token=abc123&page=2"],
        );
        Redactor::builtin().redact(&mut change);
        assert_eq!(
            change.links,
            ["https://ci.example.com/run?token=[redacted]&page=2"]
        );
    }

    #[test]
    fn redacts_summary() {
        let mut change = change_with(&Value::Null, &[]);
        change.summary = "rotated glpat-abcdefghij0123456789".into();
        Redactor::builtin().redact(&mut change);
        assert_eq!(change.summary, "rotated [redacted]");
    }
}
