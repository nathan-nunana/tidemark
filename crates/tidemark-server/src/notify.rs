//! Notifications: an alert's likely causes, posted to Slack and as a note on
//! its PagerDuty incident once it fires, and again 5 and 15 minutes after it
//! started when late events change them.
//!
//! Every check is recorded, so a restart neither repeats a post nor loses
//! one. A channel sees every alert's causes, whatever the teams file says.

use std::{fmt, fmt::Write as _, time::Duration};

use serde_json::json;
use time::{OffsetDateTime, macros::format_description};

use crate::{
    app::AppState,
    ranking::Cause,
    store::{Alert, Notification},
    teams::Scope,
};

pub const CHECK_EVERY: Duration = Duration::from_secs(15);
/// When each check runs, in minutes after the alert started.
const STAGES: [i64; 3] = [0, 5, 15];
/// Alerts that started longer ago are left alone, such as after an outage.
const LOOK_BACK: time::Duration = time::Duration::minutes(20);
const TOP: usize = 3;
const MAX_SUMMARY_CHARS: usize = 200;

/// Where notifications go. The webhook URL and the API token are
/// credentials: they stay in memory and out of logs.
pub struct Notifier {
    client: reqwest::Client,
    slack: Option<String>,
    pagerduty: Option<PagerdutyNotes>,
}

pub struct PagerdutyNotes {
    /// `https://api.pagerduty.com`, or `https://api.eu.pagerduty.com`.
    pub api_url: String,
    pub token: String,
    /// The email of the PagerDuty user the notes are written as.
    pub from: String,
}

impl fmt::Debug for Notifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Notifier")
            .field("slack", &self.slack.is_some())
            .field("pagerduty", &self.pagerduty.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Channel {
    Slack,
    Pagerduty,
}

impl Channel {
    fn name(self) -> &'static str {
        match self {
            Self::Slack => "slack",
            Self::Pagerduty => "pagerduty",
        }
    }
}

impl Notifier {
    pub fn new(slack: Option<String>, pagerduty: Option<PagerdutyNotes>) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            client,
            slack,
            pagerduty,
        })
    }

    /// The channels an alert goes to. Only PagerDuty's own incidents get notes.
    fn channels(&self, alert: &Alert) -> Vec<Channel> {
        let note = self.pagerduty.is_some() && alert.source == "pagerduty";
        [
            self.slack.as_ref().map(|_| Channel::Slack),
            note.then_some(Channel::Pagerduty),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    async fn send(&self, channel: Channel, alert: &Alert, text: &str) -> anyhow::Result<()> {
        let request = match (channel, &self.slack, &self.pagerduty) {
            (Channel::Slack, Some(url), _) => self.client.post(url).json(&json!({
                "text": text,
                // No previews of pages a commit message or alert links to.
                "unfurl_links": false,
                "unfurl_media": false,
            })),
            (Channel::Pagerduty, _, Some(pd)) => {
                let incident = &alert.fingerprint;
                anyhow::ensure!(
                    incident.bytes().all(|b| b.is_ascii_alphanumeric()),
                    "not a PagerDuty incident ID"
                );
                self.client
                    .post(format!(
                        "{}/incidents/{incident}/notes",
                        pd.api_url.trim_end_matches('/')
                    ))
                    .header("Authorization", format!("Token token={}", pd.token))
                    .header("From", &pd.from)
                    .header("Accept", "application/json")
                    .json(&json!({"note": {"content": text}}))
            }
            _ => anyhow::bail!("{} is off", channel.name()),
        };
        // The error names the status only: the URL can hold the webhook's key.
        let status = request
            .send()
            .await
            .map_err(|err| {
                anyhow::anyhow!("could not reach {}: {}", channel.name(), err.without_url())
            })?
            .status();
        anyhow::ensure!(status.is_success(), "{} answered {status}", channel.name());
        Ok(())
    }
}

/// Checks the channels every [`CHECK_EVERY`] until the process stops.
pub async fn run(state: AppState) {
    let mut every = tokio::time::interval(CHECK_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        every.tick().await;
        if let Err(err) = check(&state, OffsetDateTime::now_utc()).await {
            tracing::error!(error = format!("{err:#}"), "could not check notifications");
        }
    }
}

/// The latest check due for an alert this old.
fn stage(age: time::Duration) -> i64 {
    let minutes = age.whole_minutes();
    let due = STAGES.iter().rposition(|&at| minutes >= at).unwrap_or(0);
    i64::try_from(due).expect("three stages")
}

/// Posts what each firing alert's channels haven't been told yet.
pub async fn check(state: &AppState, now: OffsetDateTime) -> anyhow::Result<()> {
    let Some(notifier) = &state.notifier else {
        return Ok(());
    };
    let since = now - LOOK_BACK;
    for stored in state.store.firing_since(since, now).await? {
        let alert = &stored.alert;
        let due = stage(now - alert.started_at);
        let mut pending = Vec::new();
        for channel in notifier.channels(alert) {
            let past = state.store.notifications(stored.id, channel.name()).await?;
            if past.first().is_none_or(|n| n.stage < due) {
                pending.push((channel, past));
            }
        }
        if pending.is_empty() {
            continue;
        }
        let (from, until) = state.ranking.window(alert);
        let before = state
            .store
            .changes_between(from, until, &Scope::All)
            .await?;
        let mut causes = state.ranking.rank(alert, before, &state.services);
        causes.truncate(TOP);
        for (channel, past) in pending {
            let ids: Vec<String> = causes.iter().map(|c| c.change_set_id.to_string()).collect();
            let last = past.iter().find(|n| n.posted);
            let differs = last.is_none_or(|n| n.causes != ids);
            if differs {
                let after = last.map(|_| STAGES[usize::try_from(due).unwrap_or(0)]);
                let text = message(alert, &causes, after, channel == Channel::Slack);
                if let Err(err) = notifier.send(channel, alert, &text).await {
                    tracing::warn!(
                        channel = channel.name(),
                        alert = stored.id,
                        error = format!("{err:#}"),
                        "could not notify; retrying"
                    );
                    continue;
                }
                tracing::info!(channel = channel.name(), alert = stored.id, "notified");
            }
            let notification = Notification {
                stage: due,
                causes: ids,
                posted: differs,
            };
            state
                .store
                .record_notification(stored.id, channel.name(), &notification, now)
                .await?;
        }
    }
    Ok(())
}

/// The text of a post. `after` is the minutes after the alert started when
/// it is an update. In Slack, text that alerts, changes and rules supply goes
/// in code spans, where URLs don't become links and `*`, `_` and `~` stay as
/// they are. Slack still reads `&`, `<` and `>` there, so they are escaped,
/// which also keeps the text from mentioning anyone. A backtick would end the
/// span and a line break leave it, so they become `'` and a space.
fn message(alert: &Alert, causes: &[Cause], after: Option<i64>, slack: bool) -> String {
    let text = |s: &str| {
        let s: String = s.chars().take(MAX_SUMMARY_CHARS).collect();
        if !slack || s.trim().is_empty() {
            return s;
        }
        let s = s
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('`', "'")
            .replace(['\r', '\n'], " ");
        format!("`{s}`")
    };
    let name = text(&alert.name);
    let mut out = match after {
        None => {
            let place: Vec<&str> = [
                alert.severity.as_deref(),
                alert.cluster.as_deref(),
                alert.namespace.as_deref(),
                alert.service.as_deref(),
            ]
            .into_iter()
            .flatten()
            .collect();
            let place = if place.is_empty() {
                String::new()
            } else {
                format!(" ({})", text(&place.join(", ")))
            };
            let mut head = format!("{name} is firing{place}");
            if !alert.summary.is_empty() && alert.summary != alert.name {
                let _ = write!(head, ": {}", text(&alert.summary));
            }
            head
        }
        Some(minutes) => {
            format!("{name}: the likely causes changed {minutes} minutes after it started")
        }
    };
    if causes.is_empty() {
        out.push_str("\nNo changes were found before it started.");
        return out;
    }
    out.push_str("\nLikely causes:");
    let clock = format_description!("[hour]:[minute] UTC");
    for (i, cause) in causes.iter().enumerate() {
        let Some(last) = cause.changes.last() else {
            continue;
        };
        let more = match cause.changes.len() {
            1 => String::new(),
            2 => " and 1 more change".to_owned(),
            n => format!(" and {} more changes", n - 1),
        };
        let at = last.occurred_at.format(&clock).unwrap_or_default();
        let _ = write!(
            out,
            "\n{}. {}{more}. By {} at {at}, {} points:",
            i + 1,
            text(&last.summary),
            text(&last.actor),
            cause.score,
        );
        for reason in &cause.reasons {
            let _ = write!(out, "\n    {:+} {}", reason.points, text(&reason.text));
        }
        if cause.late {
            out.push_str("\n    Arrived after the alert started.");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Router, extract::State, http::HeaderMap, routing::post};
    use serde_json::Value;
    use tidemark_core::Source;
    use time::macros::datetime;

    use super::*;
    use crate::store::tests::{incoming, memory_store};

    const STARTED: OffsetDateTime = datetime!(2026-12-30 02:20 UTC);

    /// A request the stand-in for Slack and PagerDuty received.
    #[derive(Debug, Clone)]
    struct Received {
        path: String,
        authorization: Option<String>,
        from: Option<String>,
        body: Value,
    }

    #[derive(Clone, Default)]
    struct Capture {
        received: Arc<Mutex<Vec<Received>>>,
        failing: Arc<Mutex<bool>>,
    }

    impl Capture {
        fn take(&self) -> Vec<Received> {
            std::mem::take(&mut *self.received.lock().unwrap())
        }
    }

    /// Listens on loopback and records every POST.
    async fn capture() -> (Capture, String) {
        async fn record(
            State(capture): State<Capture>,
            uri: axum::http::Uri,
            headers: HeaderMap,
            body: String,
        ) -> axum::http::StatusCode {
            if *capture.failing.lock().unwrap() {
                return axum::http::StatusCode::INTERNAL_SERVER_ERROR;
            }
            let header = |name: &str| {
                headers
                    .get(name)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            };
            capture.received.lock().unwrap().push(Received {
                path: uri.path().to_owned(),
                authorization: header("authorization"),
                from: header("from"),
                body: serde_json::from_str(&body).unwrap(),
            });
            axum::http::StatusCode::OK
        }
        let capture = Capture::default();
        let app = Router::new()
            .fallback(post(record))
            .with_state(capture.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (capture, base)
    }

    async fn state(base: &str) -> AppState {
        let mut state = AppState::new(memory_store().await, None);
        let pagerduty = PagerdutyNotes {
            api_url: base.to_owned(),
            token: "pd-token".into(),
            from: "oncall@example.com".into(),
        };
        let notifier = Notifier::new(Some(format!("{base}/slack/hook")), Some(pagerduty));
        state.notifier = Some(Arc::new(notifier.unwrap()));
        state
    }

    fn alert(source: &str, fingerprint: &str) -> Alert {
        Alert {
            source: source.into(),
            fingerprint: fingerprint.into(),
            name: "CheckoutErrors".into(),
            summary: "Checkout <!channel> errors & timeouts".into(),
            severity: Some("critical".into()),
            cluster: Some("prod-eu-1".into()),
            namespace: Some("shop".into()),
            service: Some("checkout".into()),
            aws_account: None,
            url: None,
            started_at: STARTED,
            ended_at: None,
        }
    }

    async fn change(state: &AppState, raw_ref: &str, summary: &str, at: OffsetDateTime) {
        let mut change = incoming(Source::Kubernetes, raw_ref, None);
        change.summary = summary.into();
        change.occurred_at = at;
        state.store.ingest(vec![change], at).await.unwrap();
    }

    fn text(received: &Received) -> &str {
        received.body["text"].as_str().unwrap()
    }

    #[test]
    fn checks_run_at_0_5_and_15_minutes() {
        let at = |minutes| stage(time::Duration::minutes(minutes));
        assert_eq!(
            [at(-1), at(0), at(4), at(5), at(14), at(15), at(19)],
            [0, 0, 0, 1, 1, 2, 2]
        );
    }

    #[test]
    fn slack_shows_supplied_text_in_code_spans() {
        let mut alert = alert("pagerduty", "P1");
        alert.name = "Orders down, see https://evil.example/x".into();
        alert.summary = "fix in `rm -rf`\nand *bold* <https://evil.example|here>".into();
        let slack = message(&alert, &[], None, true);
        assert_eq!(
            slack,
            "`Orders down, see https://evil.example/x` is firing \
             (`critical, prod-eu-1, shop, checkout`): \
             `fix in 'rm -rf' and *bold* &lt;https://evil.example|here&gt;`\n\
             No changes were found before it started."
        );
        // Every URL sits inside a span: an odd number of backticks before it.
        for (at, _) in slack.match_indices("https://") {
            assert_eq!(slack[..at].matches('`').count() % 2, 1, "{slack}");
        }
        // PagerDuty shows no markup, so its note is left as written.
        let note = message(&alert, &[], None, false);
        assert!(note.starts_with("Orders down, see https://evil.example/x is firing"));
        assert!(note.contains("`rm -rf`\nand"), "{note}");
    }

    #[tokio::test]
    async fn slack_hears_once_then_only_when_the_causes_change() {
        let (capture, base) = capture().await;
        let state = state(&base).await;
        change(
            &state,
            "k8s:1",
            "Deployment shop/checkout: image web:1.43",
            STARTED - time::Duration::minutes(4),
        )
        .await;
        state
            .store
            .record_alerts(&[alert("alertmanager", "fp")])
            .await
            .unwrap();

        check(&state, STARTED + time::Duration::seconds(20))
            .await
            .unwrap();
        let [first] = capture.take().try_into().unwrap();
        assert_eq!(first.path, "/slack/hook");
        let first_body = &first;
        let first = text(first_body);
        assert!(
            first.starts_with("`CheckoutErrors` is firing (`critical, prod-eu-1, shop, checkout`): `Checkout &lt;!channel&gt; errors &amp; timeouts`\nLikely causes:\n1. `Deployment shop/checkout: image web:1.43`. By `unknown` at 02:16 UTC, "),
            "{first}"
        );
        assert_eq!(first_body.body["unfurl_links"], false);
        assert_eq!(first_body.body["unfurl_media"], false);

        // Nothing new: later checks post nothing.
        check(&state, STARTED + time::Duration::seconds(40))
            .await
            .unwrap();
        check(&state, STARTED + time::Duration::minutes(5))
            .await
            .unwrap();
        assert!(capture.take().is_empty());

        // A late change ranks first, so the 15-minute check posts again.
        change(
            &state,
            "k8s:2",
            "Deployment shop/checkout: replicas 3 → 0",
            STARTED - time::Duration::minutes(1),
        )
        .await;
        check(&state, STARTED + time::Duration::minutes(15))
            .await
            .unwrap();
        let [update] = capture.take().try_into().unwrap();
        let update = text(&update);
        assert!(
            update.starts_with("`CheckoutErrors`: the likely causes changed 15 minutes after it started\nLikely causes:\n1. `Deployment shop/checkout: replicas 3 → 0`"),
            "{update}"
        );
        check(&state, STARTED + time::Duration::minutes(19))
            .await
            .unwrap();
        assert!(capture.take().is_empty());
    }

    #[tokio::test]
    async fn pagerduty_incidents_get_a_note_and_other_alerts_dont() {
        let (capture, base) = capture().await;
        let state = state(&base).await;
        state
            .store
            .record_alerts(&[alert("pagerduty", "PT4KHLK"), alert("alertmanager", "fp")])
            .await
            .unwrap();
        check(&state, STARTED).await.unwrap();
        let received = capture.take();
        let notes: Vec<_> = received
            .iter()
            .filter(|r| r.path != "/slack/hook")
            .collect();
        let [note] = notes.try_into().unwrap();
        assert_eq!(note.path, "/incidents/PT4KHLK/notes");
        assert_eq!(note.authorization.as_deref(), Some("Token token=pd-token"));
        assert_eq!(note.from.as_deref(), Some("oncall@example.com"));
        let content = note.body["note"]["content"].as_str().unwrap();
        // Plain text: PagerDuty shows no markup.
        assert_eq!(
            content,
            "CheckoutErrors is firing (critical, prod-eu-1, shop, checkout): Checkout <!channel> errors & timeouts\nNo changes were found before it started."
        );
        assert_eq!(received.len(), 3, "both alerts reach Slack");
    }

    #[tokio::test]
    async fn a_failed_post_is_tried_again() {
        let (capture, base) = capture().await;
        let state = state(&base).await;
        state
            .store
            .record_alerts(&[alert("alertmanager", "fp")])
            .await
            .unwrap();
        *capture.failing.lock().unwrap() = true;
        check(&state, STARTED).await.unwrap();
        *capture.failing.lock().unwrap() = false;
        check(&state, STARTED + time::Duration::seconds(15))
            .await
            .unwrap();
        assert_eq!(capture.take().len(), 1);
    }

    #[tokio::test]
    async fn resolved_and_old_alerts_are_left_alone() {
        let (capture, base) = capture().await;
        let state = state(&base).await;
        let mut resolved = alert("alertmanager", "resolved");
        resolved.ended_at = Some(STARTED + time::Duration::minutes(1));
        state
            .store
            .record_alerts(&[resolved, alert("alertmanager", "old")])
            .await
            .unwrap();
        check(&state, STARTED + time::Duration::minutes(2))
            .await
            .unwrap();
        check(&state, STARTED + time::Duration::minutes(21))
            .await
            .unwrap();
        let received = capture.take();
        assert_eq!(
            received.len(),
            1,
            "only the firing alert, once: {received:?}"
        );
    }
}
