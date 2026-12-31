//! Masks credentials before a change reaches storage.
//!
//! Collectors redact what they know about, such as `ConfigMap` values. This is
//! the second line: pattern matching for tokens that slip into summaries,
//! diffs and links. It can miss things, so it is never the only safeguard.

use std::{borrow::Cow, fmt};

use regex::Regex;
use serde_json::Value;

use crate::IncomingChange;

pub const REDACTED: &str = "[redacted]";

/// Words that mark a key or setting as holding a credential. Both the key
/// check and the `NAME=value` pattern are built from this one list.
///
/// `_KEY` at the end of a name (`STRIPE_KEY`, `signing-key`) counts too.
///
/// `auth` only counts as a word of its own (`AUTH`, `BASIC_AUTH`, `AUTH_KEY`,
/// `x-auth`) or a camelCase part (`basicAuth`), so `author` and `oauth2Proxy`
/// are left alone.
const SENSITIVE_WORDS: &str = r"password|passwd|passphrase|pwd|secret|token|api[_-]?key|[a-z0-9][_-]key\b|credential|private[_-]?key|authorization|cookie|(?:^|[^a-z0-9])auth(?:\b|_)|(?-i:[a-z]Auth)(?:\b|_|[A-Z])";

/// Keys that, next to a `value` key, name what that value is, as in a
/// Kubernetes env entry `{"name": "API_KEY", "value": "..."}`.
const NAMING_KEYS: [&str; 3] = ["name", "key", "path"];

/// `raw_ref` or a revision looks like it carries a credential. Those fields
/// identify a change, so masking could merge two different changes; the
/// change is rejected instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialInField(pub &'static str);

impl fmt::Display for CredentialInField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} looks like it contains a credential; send a reference without it",
            self.0
        )
    }
}

impl std::error::Error for CredentialInField {}

#[derive(Debug)]
pub struct Redactor {
    /// For free text: summaries, actions, links and diff values.
    rules: Vec<(Regex, &'static str)>,
    /// For fields that name things: target fields, service, `raw_ref`, revisions.
    identifier_rules: Vec<(Regex, &'static str)>,
    sensitive_name: Regex,
    /// A diff op's path to a Kubernetes env value, such as
    /// `/template/spec/containers/0/env/3/value`, whose name the path lacks.
    env_value: Regex,
}

impl Redactor {
    /// # Panics
    ///
    /// Never in practice: the patterns are fixed and covered by tests.
    #[must_use]
    pub fn builtin() -> Self {
        // Values: quoted ones are masked whole, honouring escaped quotes (an
        // escape may be a newline, hence the s flag) and a trailing backslash,
        // and run to the end if the quote never closes. A `Bearer` or `Basic`
        // scheme is masked with its credential. Unquoted values run to
        // whitespace or `&`: masking too much is the safe direction.
        const VALUE: &str = r#"(?:"(?:\\.|[^"\\])*(?:"|\\)?|'(?:\\.|[^'\\])*(?:'|\\)?|(?:bearer|basic)\s+[^\s&'"]+|[^\s&]+)"#;

        // A setting such as DB_PASSWORD=..., password:..., "api_key": "..." or
        // ?token=... in free text. No leading \b, because in DB_PASSWORD the
        // underscore is a word character. A keyword straight after a colon is
        // skipped, so arn:aws:secretsmanager:... in a summary stays whole.
        let free_text_setting = (
            format!(
                r#"(?is)(^|[^:])((?:{SENSITIVE_WORDS})[\w-]*(?:\s*[:=]\s*|["']\s*:\s*)){VALUE}"#
            ),
            "${1}${2}[redacted]",
        );
        // Fields that name things (ARNs, refs, resource names) are full of
        // colons, so there a bare colon never starts a value.
        let identifier_setting = (
            format!(r#"(?is)((?:{SENSITIVE_WORDS})[\w-]*(?:\s*=\s*|\s*:\s+|["']\s*:\s*)){VALUE}"#),
            "${1}[redacted]",
        );

        let compile = |setting: (String, &'static str)| -> Vec<(Regex, &'static str)> {
            [
                (r"\b(AKIA|ASIA)[0-9A-Z]{16}\b".to_owned(), REDACTED),
                (r"\bglpat-[0-9A-Za-z_-]{20,}".to_owned(), REDACTED),
                (r"\bgh[pousr]_[A-Za-z0-9]{36,}".to_owned(), REDACTED),
                (r"\bgithub_pat_[A-Za-z0-9_]{20,}".to_owned(), REDACTED),
                (r"\bxox[abprs]-[0-9A-Za-z-]{10,}".to_owned(), REDACTED),
                (r"\bsk_(?:live|test)_[0-9A-Za-z]{10,}".to_owned(), REDACTED),
                // A PEM private key, whole, or to the end if it never closes.
                (
                    r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)"
                        .to_owned(),
                    REDACTED,
                ),
                (
                    r"\beyJ[0-9A-Za-z_-]+\.eyJ[0-9A-Za-z_-]+\.[0-9A-Za-z_-]+".to_owned(),
                    REDACTED,
                ),
                setting,
                (
                    r"(?i)\b(bearer\s+)[A-Za-z0-9._~+/=-]+".to_owned(),
                    "${1}[redacted]",
                ),
                (
                    r"(https://hooks\.slack\.com/services/)[A-Za-z0-9/_-]+".to_owned(),
                    "${1}[redacted]",
                ),
                // user:password@ in a URL, where the password may hold ? or #.
                (r"://[^/\s:@]*:[^/\s]*@".to_owned(), "://[redacted]@"),
                // Any other userinfo, such as a bare token, up to the last @.
                (r"://[^/\s?#]*@".to_owned(), "://[redacted]@"),
            ]
            .into_iter()
            .map(|(pattern, replacement)| {
                (
                    Regex::new(&pattern).expect("built-in redaction pattern is valid"),
                    replacement,
                )
            })
            .collect()
        };

        Self {
            rules: compile(free_text_setting),
            identifier_rules: compile(identifier_setting),
            sensitive_name: Regex::new(&format!("(?i)({SENSITIVE_WORDS})"))
                .expect("sensitive name pattern is valid"),
            env_value: Regex::new(r"/env/\d+/value$").expect("env value pattern is valid"),
        }
    }

    /// Masks credentials in free text.
    #[must_use]
    pub fn redact_str<'a>(&self, s: &'a str) -> Cow<'a, str> {
        apply(&self.rules, s)
    }

    /// Whether a key or setting name, such as `DB_PASSWORD` or `--token`,
    /// says its value is a credential.
    #[must_use]
    pub fn names_credential(&self, name: &str) -> bool {
        self.sensitive_name.is_match(name)
    }

    /// Masks credentials in a name, such as a change's target, with rules
    /// that leave ordinary names alone.
    #[must_use]
    pub fn redact_identifier<'a>(&self, s: &'a str) -> Cow<'a, str> {
        apply(&self.identifier_rules, s)
    }

    /// Refuses a field that identifies a change, such as `raw_ref`, if it
    /// looks like it carries a credential.
    pub fn check_identity(
        &self,
        field: &'static str,
        value: &str,
    ) -> Result<(), CredentialInField> {
        match self.redact_identifier(value) {
            Cow::Borrowed(_) => Ok(()),
            Cow::Owned(_) => Err(CredentialInField(field)),
        }
    }

    /// Masks credentials in a change's free-text fields and diff, and in its
    /// names, the actor included, with the rules that leave ordinary names
    /// alone.
    pub fn redact(&self, change: &mut IncomingChange) -> Result<(), CredentialInField> {
        self.check_identity("raw_ref", &change.raw_ref)?;
        for revision in &change.revisions {
            self.check_identity("revision", revision)?;
        }
        self.redact_in_place(&mut change.summary);
        self.redact_in_place(&mut change.action);
        let target = &mut change.target;
        if let Cow::Owned(owned) = self.redact_identifier(&change.actor) {
            change.actor = owned;
        }
        for field in [
            &mut change.service,
            &mut target.cluster,
            &mut target.namespace,
            &mut target.resource_type,
            &mut target.name,
            &mut target.aws_account,
            &mut target.region,
            &mut target.arn,
        ]
        .into_iter()
        .flatten()
        {
            if let Cow::Owned(owned) = self.redact_identifier(field) {
                *field = owned;
            }
        }
        for link in &mut change.links {
            self.redact_in_place(link);
        }
        if let Some(diff) = &mut change.diff {
            self.redact_value(diff);
        }
        Ok(())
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
            Value::Object(map) => {
                let value_is_named_sensitive = NAMING_KEYS.iter().any(|k| {
                    map.get(*k)
                        .and_then(Value::as_str)
                        .is_some_and(|name| self.sensitive_name.is_match(name))
                }) || map
                    .get("path")
                    .and_then(Value::as_str)
                    .is_some_and(|path| self.env_value.is_match(path));
                for (key, v) in map.iter_mut() {
                    if self.sensitive_name.is_match(key)
                        || (value_is_named_sensitive && key == "value")
                    {
                        *v = Value::String(REDACTED.to_owned());
                    } else {
                        self.redact_value(v);
                    }
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
}

fn apply<'a>(rules: &[(Regex, &'static str)], s: &'a str) -> Cow<'a, str> {
    let mut current = Cow::Borrowed(s);
    for (pattern, replacement) in rules {
        if let Cow::Owned(owned) = pattern.replace_all(&current, *replacement) {
            current = Cow::Owned(owned);
        }
    }
    current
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
            (
                "https://:tok3n@git.example.com/x",
                "https://[redacted]@git.example.com/x",
            ),
            (
                "https://ghtok@github.com/a/b",
                "https://[redacted]@github.com/a/b",
            ),
            (
                "https://u:p@ss@host.example/x",
                "https://[redacted]@host.example/x",
            ),
            (
                "AWS_SECRET_ACCESS_KEY=abc/def+ghi",
                "AWS_SECRET_ACCESS_KEY=[redacted]",
            ),
            (
                r#"{"password": "two words"}"#,
                r#"{"password": [redacted]}"#,
            ),
            (
                "db_password='p@ss w0rd' host=db",
                "db_password=[redacted] host=db",
            ),
            (
                "use github_pat_11ABCDEFG0123456789_abcdefghijklmnop",
                "use [redacted]",
            ),
            (
                "https://u:p#ss?x@host.example/y",
                "https://[redacted]@host.example/y",
            ),
            (r#"token="a,b;c}d" next"#, "token=[redacted] next"),
            (
                r#"{"secret": "say \"hi\", ok"}"#,
                r#"{"secret": [redacted]}"#,
            ),
            (r#"password="unterminated value"#, "password=[redacted]"),
            ("token=abc,def;ghi} more", "token=[redacted] more"),
            ("CREDENTIALS=abc", "CREDENTIALS=[redacted]"),
            ("token=\"ab\\\ncd\" next", "token=[redacted] next"),
            ("secret='ab\\\ncd' next", "secret=[redacted] next"),
            ("password=\"trailing\\", "password=[redacted]"),
            ("private_key: abc", "private_key: [redacted]"),
            ("privatekey=abc", "privatekey=[redacted]"),
            (
                "Authorization: Bearer abc.def-ghi",
                "Authorization: [redacted]",
            ),
            ("password:hunter2", "password:[redacted]"),
            ("X-Api-Key:abc123 next", "X-Api-Key:[redacted] next"),
            (
                "Authorization:Basic dXNlcjpwYXNz",
                "Authorization:[redacted]",
            ),
            ("token:abc", "token:[redacted]"),
            (r#"api_key:"abc""#, "api_key:[redacted]"),
            ("AUTH_KEY=abc", "AUTH_KEY=[redacted]"),
            ("AUTH_HEADER: abc", "AUTH_HEADER: [redacted]"),
            ("basicAuth=abc", "basicAuth=[redacted]"),
            (
                "curl -H 'X: Bearer abc.def'",
                "curl -H 'X: Bearer [redacted]'",
            ),
            ("BASIC_AUTH=user:pass", "BASIC_AUTH=[redacted]"),
            ("set auth=xyz now", "set auth=[redacted] now"),
            ("passphrase: hunter2", "passphrase: [redacted]"),
            ("DB_PWD=hunter2", "DB_PWD=[redacted]"),
            ("Cookie: session=abc", "Cookie: [redacted]"),
            (
                "notify https://hooks.slack.com/services/T000/B000/XXXXXXXX done",
                "notify https://hooks.slack.com/services/[redacted] done",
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
        Redactor::builtin().redact(&mut change).unwrap();
        assert_eq!(
            change.diff,
            Some(json!({"spec": {"env": [{"name": "API_KEY", "value": "[redacted]"}]}}))
        );
    }

    #[test]
    fn redacts_tokens_in_link_query() {
        let mut change = change_with(
            &Value::Null,
            &["https://ci.example.com/run?token=abc123&page=2"],
        );
        Redactor::builtin().redact(&mut change).unwrap();
        assert_eq!(
            change.links,
            ["https://ci.example.com/run?token=[redacted]&page=2"]
        );
    }

    #[test]
    fn redacts_a_credential_in_the_actor_and_leaves_names_alone() {
        let mut change = change_with(&Value::Null, &[]);
        change.actor = "deploy glpat-abcdefghij0123456789".into();
        Redactor::builtin().redact(&mut change).unwrap();
        assert_eq!(change.actor, "deploy [redacted]");
        for actor in [
            "unknown",
            "alice@example.com",
            "system:serviceaccount:argocd:argocd-application-controller",
            "arn:aws:iam::123456789012:user/alice",
            "argocd",
        ] {
            let mut change = change_with(&Value::Null, &[]);
            change.actor = actor.into();
            Redactor::builtin().redact(&mut change).unwrap();
            assert_eq!(change.actor, actor);
        }
    }

    #[test]
    fn redacts_summary() {
        let mut change = change_with(&Value::Null, &[]);
        change.summary = "rotated glpat-abcdefghij0123456789".into();
        Redactor::builtin().redact(&mut change).unwrap();
        assert_eq!(change.summary, "rotated [redacted]");
    }

    #[test]
    fn redacts_values_under_sensitive_keys() {
        let mut change = change_with(
            &json!({"data": {"DB_PASSWORD": "plain", "port": 5432, "aws": {"secret_access_key": {"v": 1}}}}),
            &[],
        );
        Redactor::builtin().redact(&mut change).unwrap();
        assert_eq!(
            change.diff,
            Some(
                json!({"data": {"DB_PASSWORD": "[redacted]", "port": 5432, "aws": {"secret_access_key": "[redacted]"}}})
            )
        );
    }

    #[test]
    fn redacts_value_named_by_sibling() {
        let mut change = change_with(
            &json!([
                {"name": "API_KEY", "value": "plain"},
                {"key": "token", "value": 42},
                {"path": "/etc/app/secret", "value": "plain"},
                {"name": "LOG_LEVEL", "value": "debug"}
            ]),
            &[],
        );
        Redactor::builtin().redact(&mut change).unwrap();
        assert_eq!(
            change.diff,
            Some(json!([
                {"name": "API_KEY", "value": "[redacted]"},
                {"key": "token", "value": "[redacted]"},
                {"path": "/etc/app/secret", "value": "[redacted]"},
                {"name": "LOG_LEVEL", "value": "debug"}
            ]))
        );
    }

    #[test]
    fn redacts_action_and_service() {
        let mut change = change_with(&Value::Null, &[]);
        change.action = "rotate token=abc".into();
        change.service = Some("svc glpat-abcdefghij0123456789".into());
        Redactor::builtin().redact(&mut change).unwrap();
        assert_eq!(change.action, "rotate token=[redacted]");
        assert_eq!(change.service.as_deref(), Some("svc [redacted]"));
    }

    #[test]
    fn rejects_credentials_in_identity_fields() {
        let redactor = Redactor::builtin();
        let mut change = change_with(&Value::Null, &[]);
        change.raw_ref = "https://u:pw@ci.example.com/run/1".into();
        assert_eq!(
            redactor.redact(&mut change),
            Err(CredentialInField("raw_ref"))
        );

        let mut change = change_with(&Value::Null, &[]);
        change.revisions = vec!["token=abc".into()];
        let err = redactor.redact(&mut change).unwrap_err();
        assert_eq!(err, CredentialInField("revision"));
        assert!(
            err.to_string()
                .contains("revision looks like it contains a credential")
        );
    }

    #[test]
    fn redacts_target_fields() {
        let mut change = change_with(&Value::Null, &[]);
        change.target.name = Some("job token=abc".into());
        change.target.arn = Some("arn glpat-abcdefghij0123456789".into());
        Redactor::builtin().redact(&mut change).unwrap();
        assert_eq!(change.target.name.as_deref(), Some("job token=[redacted]"));
        assert_eq!(change.target.arn.as_deref(), Some("arn [redacted]"));
    }

    #[test]
    fn keeps_identifiers_that_contain_sensitive_words() {
        let redactor = Redactor::builtin();
        for text in [
            "arn:aws:secretsmanager:eu-west-1:123456789012:secret:db-AbCd",
            "rotated arn:aws:secretsmanager:eu-west-1:1:secret:db-AbCd",
            "author: dana",
            "oauth2-proxy restarted",
        ] {
            assert_eq!(redactor.redact_str(text), text);
        }

        for raw_ref in ["argocd:token-service:rev", "gitlab:org/secrets-operator:42"] {
            let mut change = change_with(&Value::Null, &[]);
            change.raw_ref = raw_ref.into();
            assert_eq!(redactor.redact(&mut change), Ok(()), "{raw_ref}");
        }

        let mut change = change_with(&json!({"author": "dana", "auth": "x"}), &[]);
        redactor.redact(&mut change).unwrap();
        assert_eq!(
            change.diff,
            Some(json!({"author": "dana", "auth": "[redacted]"}))
        );
    }

    #[test]
    fn redacts_authorization_headers_and_auth_env_entries() {
        let mut change = change_with(
            &json!({"headers": {"Authorization": "Bearer abc"}, "env": [{"name": "AUTH", "value": "x"}]}),
            &[],
        );
        Redactor::builtin().redact(&mut change).unwrap();
        assert_eq!(
            change.diff,
            Some(
                json!({"headers": {"Authorization": "[redacted]"}, "env": [{"name": "AUTH", "value": "[redacted]"}]})
            )
        );
    }

    #[test]
    fn redacts_env_values_a_diff_addresses_by_index() {
        let path = "/template/spec/containers/0/env/3/value";
        let mut change = change_with(
            &json!([
                {"op": "test", "path": path, "value": "old-marker"},
                {"op": "replace", "path": path, "value": "new-marker"},
                {"op": "replace", "path": "/template/spec/containers/0/image", "value": "payments:2"},
                {"op": "add", "path": "/template/spec/containers/0/env/4", "value": {"name": "STRIPE_KEY", "value": "x"}}
            ]),
            &[],
        );
        Redactor::builtin().redact(&mut change).unwrap();
        let diff = change.diff.unwrap();
        assert_eq!(diff[0]["value"], REDACTED);
        assert_eq!(diff[1]["value"], REDACTED);
        assert_eq!(diff[2]["value"], "payments:2");
        assert_eq!(diff[3]["value"]["value"], REDACTED);
    }

    #[test]
    fn redacts_private_keys_and_stripe_keys_in_text() {
        let redactor = Redactor::builtin();
        let pem =
            "cert: -----BEGIN RSA PRIVATE KEY-----\nMIIEow\n-----END RSA PRIVATE KEY----- done";
        assert_eq!(redactor.redact_str(pem), "cert: [redacted] done");
        let open = "-----BEGIN PRIVATE KEY-----\nMIIEow and the rest";
        assert_eq!(redactor.redact_str(open), REDACTED);
        let stripe = format!("key sk_live_{}", "a1".repeat(12));
        assert_eq!(redactor.redact_str(&stripe), "key [redacted]");
        assert_eq!(
            redactor.redact_str("SIGNING_KEY=abc def"),
            "SIGNING_KEY=[redacted] def"
        );
        // A public certificate is not a credential.
        let cert = "-----BEGIN CERTIFICATE-----\nMIIB";
        assert_eq!(redactor.redact_str(cert), cert);
        assert!(redactor.names_credential("--password"));
        assert!(!redactor.names_credential("--port"));
    }

    #[test]
    fn keeps_target_arns_whole() {
        let mut change = change_with(&Value::Null, &[]);
        let arn = "arn:aws:iam::123456789012:role/secret-reader:v2";
        change.target.arn = Some(arn.into());
        Redactor::builtin().redact(&mut change).unwrap();
        assert_eq!(change.target.arn.as_deref(), Some(arn));
    }

    #[test]
    fn redacts_auth_keys_with_suffix_or_camel_case() {
        let mut change = change_with(
            &json!({"AUTH_PASS": "a", "basicAuth": "b", "author_name": "dana", "oauth2Proxy": "on"}),
            &[],
        );
        Redactor::builtin().redact(&mut change).unwrap();
        assert_eq!(
            change.diff,
            Some(
                json!({"AUTH_PASS": "[redacted]", "basicAuth": "[redacted]", "author_name": "dana", "oauth2Proxy": "on"})
            )
        );
    }
}
