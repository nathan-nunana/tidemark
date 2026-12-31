//! `tm changes` and `tm causes`: quick checks from a terminal, printed as
//! text, or as the API's JSON with `--json`.

use std::fmt::Write as _;

use serde_json::Value;
use time::{OffsetDateTime, format_description::well_known::Rfc3339, macros::format_description};

use crate::{
    api::Api,
    mcp::{DAY, latest_alert, list, newest_first, present},
};

#[derive(Debug, Default, clap::Args)]
pub struct Changes {
    /// How far back to look, such as 30m, 2h or 7d, or an RFC 3339 time.
    #[arg(long, default_value = "2h")]
    pub since: String,
    /// The end of the window, as an RFC 3339 time. Defaults to now.
    #[arg(long)]
    pub until: Option<String>,
    /// Only this Kubernetes namespace.
    #[arg(long, visible_alias = "ns")]
    pub namespace: Option<String>,
    /// Only this cluster, as its agent names it.
    #[arg(long)]
    pub cluster: Option<String>,
    /// Only changes mapped to this service.
    #[arg(long)]
    pub service: Option<String>,
    /// Only this source: kubernetes, cloudtrail, gitlab, terraform or argocd.
    #[arg(long)]
    pub source: Option<String>,
    /// Only this AWS account ID.
    #[arg(long)]
    pub aws_account: Option<String>,
    /// Only changes to this resource, by name or ARN.
    #[arg(long)]
    pub resource: Option<String>,
    /// Only changes by this actor.
    #[arg(long)]
    pub actor: Option<String>,
    /// The most changes to list.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=1000))]
    pub limit: u32,
    /// Print the API's JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Default, clap::Args)]
pub struct Causes {
    /// An alert's id or name. With a name, the latest alert with it in the
    /// last 24 hours. Without one, lists those alerts.
    pub alert: Option<String>,
    /// Print the API's JSON.
    #[arg(long)]
    pub json: bool,
}

pub async fn changes(api: &Api, args: Changes) -> Result<String, String> {
    let query = [
        ("since", Some(args.since.clone())),
        ("until", args.until.clone()),
        ("source", args.source.clone()),
        ("cluster", args.cluster.clone()),
        ("namespace", args.namespace.clone()),
        ("service", args.service.clone()),
        ("aws_account", args.aws_account.clone()),
        ("resource", args.resource.clone()),
        ("actor", args.actor.clone()),
        ("limit", Some(args.limit.to_string())),
    ];
    let mut body = api.get("/v1/changes", &present(query)).await?;
    if args.json {
        return Ok(pretty(&body));
    }
    inert(&mut body);
    Ok(change_table(
        &args,
        &newest_first(list(&body, "changes").to_vec()),
    ))
}

pub async fn causes(api: &Api, args: Causes) -> Result<String, String> {
    let alert = args
        .alert
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty());
    let id = match alert {
        Some(id) if id.bytes().all(|b| b.is_ascii_digit()) => id.to_owned(),
        Some(name) => latest_alert(api, name).await?,
        None => {
            let mut body = api.get("/v1/alerts", &[("since", DAY.into())]).await?;
            return Ok(if args.json {
                pretty(&body)
            } else {
                inert(&mut body);
                alert_table(list(&body, "alerts"))
            });
        }
    };
    let mut body = api.get(&format!("/v1/alerts/{id}/causes"), &[]).await?;
    Ok(if args.json {
        pretty(&body)
    } else {
        inert(&mut body);
        cause_list(&body)
    })
}

/// The filters in words, as in "in namespace shop, by ama".
fn filters(args: &Changes) -> String {
    let named = [
        ("namespace", &args.namespace),
        ("cluster", &args.cluster),
        ("service", &args.service),
        ("source", &args.source),
        ("AWS account", &args.aws_account),
        ("resource", &args.resource),
    ];
    let mut parts: Vec<String> = named
        .iter()
        .filter_map(|(name, value)| Some(format!("{name} {}", value.as_deref()?)))
        .collect();
    if let Some(actor) = &args.actor {
        parts.push(format!("by {actor}"));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" in {}", parts.join(", "))
    }
}

fn window(args: &Changes) -> String {
    let since = &args.since;
    let relative = since.ends_with(['m', 'h', 'd']) && !since.contains('T');
    let mut text = if relative {
        format!("in the last {since}")
    } else {
        format!("since {}", when(since))
    };
    if let Some(until) = &args.until {
        let _ = write!(text, " until {}", when(until));
    }
    text
}

fn change_table(args: &Changes, changes: &[Value]) -> String {
    let scope = filters(args);
    let window = window(args);
    if changes.is_empty() {
        return format!("No changes{scope} {window}.\n");
    }
    let rows: Vec<[String; 4]> = changes
        .iter()
        .map(|change| {
            let mut summary = str_of(&change["summary"]).to_owned();
            if change["found_late"] == true {
                summary.push_str(" (found late)");
            }
            [
                when(str_of(&change["occurred_at"])),
                source_label(str_of(&change["source"])).to_owned(),
                clip(str_of(&change["actor"]), 32),
                summary,
            ]
        })
        .collect();
    let width = |column: usize| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .max()
            .unwrap_or_default()
    };
    let (time, source, actor) = (width(0), width(1), width(2));
    let mut out = format!("Changes{scope} {window}, newest first. Times are UTC.\n\n");
    for [at, from, by, summary] in rows {
        let _ = writeln!(out, "{at:<time$}  {from:<source$}  {by:<actor$}  {summary}");
    }
    if changes.len() == args.limit as usize {
        let _ = writeln!(
            out,
            "\nShowing the newest {}. Use --limit for more, or narrow the window.",
            args.limit
        );
    }
    out
}

fn alert_table(alerts: &[Value]) -> String {
    if alerts.is_empty() {
        return "No alerts in the last 24 hours.\n".into();
    }
    let mut alerts = alerts.to_vec();
    alerts.sort_by(|a, b| str_of(&b["started_at"]).cmp(str_of(&a["started_at"])));
    let mut out = String::from("Alerts in the last 24 hours, newest first. Times are UTC.\n\n");
    let id_width = alerts
        .iter()
        .map(|a| a["id"].to_string().len())
        .max()
        .unwrap_or_default();
    for alert in &alerts {
        let state = match alert["ended_at"].as_str() {
            Some(ended) => format!("ended {}", when(ended)),
            None => "firing".into(),
        };
        let _ = writeln!(
            out,
            "{:>id_width$}  {}  {}, {state}: {}",
            alert["id"].to_string(),
            when(str_of(&alert["started_at"])),
            str_of(&alert["name"]),
            str_of(&alert["summary"]),
        );
    }
    out.push_str("\nRun tm causes with an alert's id or name to see what changed before it.\n");
    out
}

fn cause_list(body: &Value) -> String {
    let alert = &body["alert"];
    let mut out = format!(
        "{} started {} UTC",
        str_of(&alert["name"]),
        when(str_of(&alert["started_at"]))
    );
    match alert["ended_at"].as_str() {
        Some(ended) => {
            let _ = write!(out, " and ended {}", when(ended));
        }
        None => out.push_str(" and is firing"),
    }
    let place: Vec<&str> = ["severity", "cluster", "namespace", "service"]
        .iter()
        .filter_map(|key| alert[*key].as_str())
        .collect();
    let summary = str_of(&alert["summary"]);
    let _ = writeln!(out, ".");
    if !place.is_empty() || !summary.is_empty() {
        let _ = writeln!(out, "{}: {summary}", place.join(", "));
    }
    let causes = list(body, "causes");
    if causes.is_empty() {
        let _ = writeln!(
            out,
            "\nNo changes were found from {} to {}.",
            when(str_of(&body["since"])),
            when(str_of(&body["until"]))
        );
        return out;
    }
    let _ = writeln!(
        out,
        "\nLikely causes among changes from {} to {}, best first:",
        when(str_of(&body["since"])),
        when(str_of(&body["until"]))
    );
    for (rank, cause) in causes.iter().enumerate() {
        let changes = list(cause, "changes");
        let first = changes.first().unwrap_or(&Value::Null);
        let more = match changes.len() {
            0 | 1 => String::new(),
            2 => " and 1 more change".into(),
            n => format!(" and {} more changes", n - 1),
        };
        // Timing rules score a set by its newest change, so that is the
        // time shown.
        let newest = changes
            .iter()
            .map(|change| str_of(&change["occurred_at"]))
            .max()
            .unwrap_or_default();
        let at = if changes.len() > 1 {
            format!(", last change at {}", when(newest))
        } else {
            format!(" at {}", when(newest))
        };
        let _ = writeln!(
            out,
            "\n{}. {}{more}\n   {} points. By {}{at}. Change set {}.",
            rank + 1,
            str_of(&first["summary"]),
            cause["score"],
            str_of(&first["actor"]),
            str_of(&cause["change_set_id"]),
        );
        for reason in list(cause, "reasons") {
            let _ = writeln!(out, "   +{} {}", reason["points"], str_of(&reason["text"]));
        }
        if cause["late"] == true {
            let _ = writeln!(out, "   Arrived after the alert started.");
        }
    }
    out
}

/// Replaces control characters and bidirectional overrides in every
/// string, so text from watched systems can't move the cursor, clear lines
/// or reorder what the terminal shows.
fn inert(value: &mut Value) {
    inert_with(value, &clean);
}

/// Runs `clean` over every string in `value`, keys included. Two keys that
/// clean to the same text are both kept, the later ones numbered (`a\u{FFFD}2`).
pub fn inert_with(value: &mut Value, clean: &impl Fn(&str) -> String) {
    match value {
        Value::String(text) => *text = clean(text),
        Value::Array(items) => items.iter_mut().for_each(|item| inert_with(item, clean)),
        Value::Object(fields) => {
            let mut last: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            for (key, mut item) in std::mem::take(fields) {
                inert_with(&mut item, clean);
                let mut key = clean(&key);
                if fields.contains_key(&key) {
                    let n = last.entry(key.clone()).or_insert(1);
                    key = loop {
                        *n += 1;
                        let numbered = format!("{key}\u{FFFD}{n}");
                        if !fields.contains_key(&numbered) {
                            break numbered;
                        }
                    };
                }
                fields.insert(key, item);
            }
        }
        _ => {}
    }
}

pub fn clean(text: &str) -> String {
    clean_keeping(text, |_| false)
}

/// Replaces each character that `hides`, unless `keep` allows it. One U+FE0F
/// right after a visible non-ASCII character stays, so an emoji keeps its
/// colour; a run of variation selectors, which can carry hidden bytes, doesn't.
pub fn clean_keeping(text: &str, keep: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous: Option<char> = None;
    for c in text.chars() {
        let emoji_style = c == '\u{FE0F}' && previous.is_some_and(|p| !p.is_ascii() && !hides(p));
        out.push(if hides(c) && !keep(c) && !emoji_style {
            '\u{FFFD}'
        } else {
            c
        });
        previous = Some(c);
    }
    out
}

/// Control characters (C0 and C1), and every character Unicode calls default
/// ignorable or a format character: bidi marks, embeddings, overrides and
/// isolates, which reorder text, and the ones a reader can't see but a model
/// reads, such as soft hyphens, zero-width spaces and joiners, fillers,
/// variation selectors, byte-order marks, interlinear annotations and tags.
pub fn hides(c: char) -> bool {
    let invisible = matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1345F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    );
    c.is_control() || invisible
}

fn str_of(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// A time as "Dec 30 23:19" in UTC, or as given if it isn't RFC 3339.
fn when(text: &str) -> String {
    let format = format_description!("[month repr:short] [day padding:none] [hour]:[minute]");
    OffsetDateTime::parse(text, &Rfc3339)
        .ok()
        .and_then(|at| at.to_offset(time::UtcOffset::UTC).format(format).ok())
        .unwrap_or_else(|| text.to_owned())
}

fn source_label(source: &str) -> &str {
    match source {
        "kubernetes" => "Kubernetes",
        "cloudtrail" => "AWS",
        "gitlab" => "GitLab",
        "github" => "GitHub",
        "terraform" => "Terraform",
        "argocd" => "Argo CD",
        "flux" => "Flux",
        "helm" => "Helm",
        other => other,
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_owned()
    } else {
        let kept: String = text.chars().take(max - 1).collect();
        format!("{kept}…")
    }
}

fn pretty(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_default();
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn change(at: &str, source: &str, actor: &str, summary: &str) -> Value {
        json!({"occurred_at": at, "source": source, "actor": actor, "summary": summary})
    }

    #[test]
    fn changes_print_as_aligned_rows_newest_first() {
        let args = Changes {
            since: "2h".into(),
            namespace: Some("payments".into()),
            limit: 2,
            ..Changes::default()
        };
        let changes = newest_first(vec![
            change(
                "2026-12-30T10:00:00Z",
                "argocd",
                "argocd",
                "Synced payments to 8f14e45f",
            ),
            {
                let mut late = change(
                    "2026-12-30T11:05:07.5Z",
                    "kubernetes",
                    "system:serviceaccount:kube-system:deployment-controller",
                    "Deployment payments/api: image 1.36 → 1.37",
                );
                late["found_late"] = json!(true);
                late
            },
        ]);
        assert_eq!(
            change_table(&args, &changes),
            "Changes in namespace payments in the last 2h, newest first. Times are UTC.\n\n\
             Dec 30 11:05  Kubernetes  system:serviceaccount:kube-syst…  Deployment payments/api: image 1.36 → 1.37 (found late)\n\
             Dec 30 10:00  Argo CD     argocd                            Synced payments to 8f14e45f\n\
             \nShowing the newest 2. Use --limit for more, or narrow the window.\n"
        );
    }

    #[test]
    fn hidden_characters_are_replaced_but_an_emoji_keeps_its_colour() {
        let tags = "ok\u{E0069}\u{E0067}\u{E006E}";
        assert_eq!(clean(tags), "ok\u{FFFD}\u{FFFD}\u{FFFD}");
        // Selectors can smuggle bytes, so only one after an emoji stays.
        assert_eq!(clean("\u{2764}\u{FE0F} ship"), "\u{2764}\u{FE0F} ship");
        assert_eq!(
            clean("\u{2764}\u{FE0F}\u{FE0F}\u{FE01}"),
            "\u{2764}\u{FE0F}\u{FFFD}\u{FFFD}"
        );
        assert_eq!(clean("a\u{FE0F}"), "a\u{FFFD}");
        for hidden in ['\u{034F}', '\u{115F}', '\u{3164}', '\u{FFA0}', '\u{1D173}'] {
            assert_eq!(clean(&format!("x{hidden}")), "x\u{FFFD}", "{hidden:?}");
        }
    }

    #[test]
    fn keys_that_clean_alike_are_numbered_not_grown() {
        // A thousand keys that differ only in a hidden tag all clean to "k\u{FFFD}".
        let fields: serde_json::Map<String, Value> = (0..1000)
            .map(|n| {
                let tag = char::from_u32(0xE0000 + n).unwrap();
                (format!("k{tag}"), json!(n))
            })
            .collect();
        let mut body = Value::Object(fields);
        inert(&mut body);
        let fields = body.as_object().unwrap();
        assert_eq!(fields.len(), 1000, "every entry is kept");
        assert!(fields.contains_key("k\u{FFFD}"));
        assert!(fields.contains_key("k\u{FFFD}\u{FFFD}1000"));
        assert!(fields.keys().all(|k| k.chars().count() <= 7));
    }

    #[test]
    fn escape_codes_from_the_server_print_inert() {
        let mut body = json!({"changes": [change(
            "2026-12-30T10:00:00Z",
            "kubernetes",
            "ama\u{202E}nimda",
            "ConfigMap a\u{1b}[2K\nforged row",
        )]});
        inert(&mut body);
        let args = Changes {
            since: "2h".into(),
            limit: 50,
            ..Changes::default()
        };
        let table = change_table(&args, list(&body, "changes"));
        assert_eq!(table.lines().count(), 3, "{table}");
        assert!(
            !table.contains('\u{1b}') && !table.contains('\u{202E}'),
            "{table}"
        );
        assert!(
            table.ends_with("ama\u{FFFD}nimda  ConfigMap a\u{FFFD}[2K\u{FFFD}forged row\n"),
            "{table}"
        );
    }

    #[test]
    fn no_changes_says_where_and_when_it_looked() {
        let args = Changes {
            since: "2026-12-30T09:00:00Z".into(),
            until: Some("2026-12-30T10:00:00Z".into()),
            actor: Some("ama".into()),
            cluster: Some("prod".into()),
            limit: 50,
            ..Changes::default()
        };
        assert_eq!(
            change_table(&args, &[]),
            "No changes in cluster prod, by ama since Dec 30 09:00 until Dec 30 10:00.\n"
        );
    }

    #[test]
    fn causes_print_with_points_and_reasons() {
        let body = json!({
            "alert": {"name": "CheckoutErrors", "started_at": "2026-12-30T23:19:27Z",
                      "severity": "critical", "cluster": "prod", "service": "checkout",
                      "summary": "Checkout error rate above 5%"},
            "since": "2026-12-30T22:19:27Z", "until": "2026-12-30T23:19:27Z",
            "causes": [{
                "change_set_id": "01SET", "score": 94, "late": true,
                "reasons": [{"points": 50, "text": "Changed checkout, the service that alerted"},
                            {"points": 15, "text": "A config change"}],
                "changes": [
                    change("2026-12-30T23:18:50Z", "kubernetes", "unknown", "ConfigMap shop/checkout: PAYMENT_TIMEOUT_MS changed"),
                    change("2026-12-30T23:18:55Z", "kubernetes", "unknown", "Deployment shop/checkout restarted"),
                ],
            }],
        });
        assert_eq!(
            cause_list(&body),
            "CheckoutErrors started Dec 30 23:19 UTC and is firing.\n\
             critical, prod, checkout: Checkout error rate above 5%\n\
             \nLikely causes among changes from Dec 30 22:19 to Dec 30 23:19, best first:\n\
             \n1. ConfigMap shop/checkout: PAYMENT_TIMEOUT_MS changed and 1 more change\n   \
             94 points. By unknown, last change at Dec 30 23:18. Change set 01SET.\n   \
             +50 Changed checkout, the service that alerted\n   \
             +15 A config change\n   \
             Arrived after the alert started.\n"
        );
        let none = json!({"alert": {"name": "Quiet", "started_at": "2026-12-30T01:00:00Z",
            "ended_at": "2026-12-30T01:30:00Z"}, "since": "2026-12-30T00:00:00Z",
            "until": "2026-12-30T01:00:00Z", "causes": []});
        assert_eq!(
            cause_list(&none),
            "Quiet started Dec 30 01:00 UTC and ended Dec 30 01:30.\n\
             \nNo changes were found from Dec 30 00:00 to Dec 30 01:00.\n"
        );
    }

    #[test]
    fn alerts_list_newest_first_with_how_to_go_on() {
        let alerts = [
            json!({"id": 3, "name": "OrdersDown", "summary": "No ready pods",
                   "started_at": "2026-12-30T09:00:00Z", "ended_at": "2026-12-30T09:10:00Z"}),
            json!({"id": 12, "name": "CheckoutErrors", "summary": "Error rate above 5%",
                   "started_at": "2026-12-30T11:05:00Z"}),
        ];
        assert_eq!(
            alert_table(&alerts),
            "Alerts in the last 24 hours, newest first. Times are UTC.\n\n\
             12  Dec 30 11:05  CheckoutErrors, firing: Error rate above 5%\n \
             3  Dec 30 09:00  OrdersDown, ended Dec 30 09:10: No ready pods\n\
             \nRun tm causes with an alert's id or name to see what changed before it.\n"
        );
        assert_eq!(alert_table(&[]), "No alerts in the last 24 hours.\n");
    }
}
