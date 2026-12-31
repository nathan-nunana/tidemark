//! Queues changes and posts them to the server in batches, retrying with
//! backoff. The server stores a resent change once, so retrying is safe.

use std::{
    collections::VecDeque,
    future::Future,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use reqwest::{StatusCode, header};
use serde_json::Value;
use tidemark_core::IncomingChange;

use crate::{audit::Attribution, health::HealthReport};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::Notify;

/// Changes held while the server is unreachable. Past this, new changes are
/// dropped and counted.
const CAPACITY: usize = 10_000;
/// The most changes in one request; the server takes up to 1000.
const MAX_BATCH: usize = 500;
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LONGEST_RETRY: Duration = Duration::from_mins(1);

/// Items waiting to be sent: changes, or actors read from audit logs.
#[derive(Debug)]
pub struct Buffer<T = IncomingChange> {
    inner: Arc<Inner<T>>,
}

impl<T> Clone for Buffer<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> Default for Buffer<T> {
    fn default() -> Self {
        Self {
            inner: Arc::new(Inner {
                queue: Mutex::new(Queue {
                    items: VecDeque::new(),
                    dropped: 0,
                }),
                ready: Notify::new(),
            }),
        }
    }
}

#[derive(Debug)]
struct Inner<T> {
    queue: Mutex<Queue<T>>,
    ready: Notify,
}

#[derive(Debug)]
struct Queue<T> {
    items: VecDeque<T>,
    dropped: u64,
}

impl<T> Buffer<T> {
    pub fn push(&self, item: T) {
        let mut queue = self
            .inner
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if queue.items.len() >= CAPACITY {
            queue.dropped += 1;
            if queue.dropped == 1 || queue.dropped.is_multiple_of(1000) {
                tracing::warn!(
                    dropped = queue.dropped,
                    "the buffer is full because the server is unreachable; dropping new items"
                );
            }
            return;
        }
        queue.items.push_back(item);
        drop(queue);
        self.inner.ready.notify_one();
    }

    /// Waits until at least one item is queued, then takes up to `max`.
    async fn next_batch(&self, max: usize) -> Vec<T> {
        loop {
            {
                let mut queue = self
                    .inner
                    .queue
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if !queue.items.is_empty() {
                    let take = queue.items.len().min(max);
                    return queue.items.drain(..take).collect();
                }
            }
            self.inner.ready.notified().await;
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.inner.queue.lock().unwrap().items.len()
    }
}

/// Why a batch wasn't stored.
#[derive(Debug)]
pub enum SendError {
    /// The server or network failed; the same batch is sent again.
    Retry(String),
    /// The server refused the batch as invalid; sending it again won't help.
    Rejected(String),
}

pub fn next_retry(delay: Duration) -> Duration {
    (delay * 2).min(LONGEST_RETRY)
}

/// Sends batches until the process stops. A batch that fails is resent whole
/// after a wait that doubles each time, up to a minute. The server refuses a
/// whole batch for one invalid item, so a refused batch is split and resent
/// in halves until only the invalid item is dropped.
pub async fn run<T, F, Fut>(buffer: Buffer<T>, mut send: F)
where
    T: Clone,
    F: FnMut(Vec<T>) -> Fut,
    Fut: Future<Output = Result<(), SendError>>,
{
    let mut delay = FIRST_RETRY;
    loop {
        let mut todo = vec![buffer.next_batch(MAX_BATCH).await];
        while let Some(mut batch) = todo.pop() {
            loop {
                match send(batch.clone()).await {
                    Ok(()) => {
                        tracing::debug!(items = batch.len(), "pushed");
                        delay = FIRST_RETRY;
                        break;
                    }
                    Err(SendError::Rejected(reason)) if batch.len() > 1 => {
                        tracing::debug!(items = batch.len(), reason, "batch refused; splitting it");
                        let second = batch.split_off(batch.len() / 2);
                        todo.push(second);
                        todo.push(batch);
                        break;
                    }
                    Err(SendError::Rejected(reason)) => {
                        tracing::error!(reason, "the server refused an item; dropping it");
                        break;
                    }
                    Err(SendError::Retry(reason)) => {
                        tracing::warn!(retry_in = ?delay, reason, "could not push to the server");
                        tokio::time::sleep(delay).await;
                        delay = next_retry(delay);
                    }
                }
            }
        }
    }
}

/// What every heartbeat says about this agent.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Beat {
    pub cluster: String,
    /// The audit log readers that are on, so the server can say whether
    /// this cluster's changes name who made them.
    pub audit: Vec<&'static str>,
    /// What the agent may do beyond reading what it watches, such as
    /// `patch deployments.apps`, or `None` when it couldn't check.
    pub extra_permissions: Option<Vec<String>>,
}

/// Talks to the server: posts batches of changes and heartbeats.
#[derive(Clone)]
pub struct Server {
    client: reqwest::Client,
    base_url: String,
    token: Arc<str>,
}

// Written by hand so the ingest token never reaches a log line.
impl std::fmt::Debug for Server {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Server")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

/// Whether the token may cross to `url` without TLS: to this pod, or to a
/// Service in the same cluster, named `<service>.<namespace>.svc`.
fn plain_http_allowed(url: &reqwest::Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return ip.is_loopback();
    }
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    // <service>.<namespace>.svc, with or without the default cluster domain. A
    // custom cluster domain could be a public name, so it needs https://.
    let labels: Vec<&str> = name.split('.').collect();
    name == "localhost"
        || matches!(
            labels.as_slice(),
            [service, namespace, "svc"] | [service, namespace, "svc", "cluster", "local"]
                if !service.is_empty() && !namespace.is_empty()
        )
}

impl Server {
    pub fn new(base_url: &str, token: &str) -> anyhow::Result<Self> {
        let base_url = base_url.trim().trim_end_matches('/');
        let url = reqwest::Url::parse(base_url)
            .map_err(|err| anyhow::anyhow!("the server URL {base_url} is not a URL: {err}"))?;
        match url.scheme() {
            "https" => {}
            // The token would cross the network in the clear.
            "http" => anyhow::ensure!(
                plain_http_allowed(&url),
                "the server URL {base_url} sends the ingest token without TLS; use https://, \
                 or a Service in this cluster such as http://tidemark.tidemark.svc:7801"
            ),
            _ => anyhow::bail!("the server URL must start with https://"),
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("tidemark-agent/", env!("CARGO_PKG_VERSION")))
            // A redirect could send the token to another host, or over plain HTTP.
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self {
            client,
            base_url: base_url.to_owned(),
            token: token.into(),
        })
    }

    pub async fn send(&self, batch: Vec<IncomingChange>) -> Result<(), SendError> {
        self.post("/v1/events", &batch).await.map(drop)
    }

    /// Sends workload health transitions.
    pub async fn report_health(&self, batch: Vec<HealthReport>) -> Result<(), SendError> {
        self.post("/v1/health-reports", &batch).await.map(drop)
    }

    /// Names who made changes sent earlier.
    pub async fn attribute(&self, batch: Vec<Attribution>) -> Result<(), SendError> {
        self.post("/v1/actors", &batch).await.map(drop)
    }

    /// Tells the server this agent is running, and returns when it last
    /// heard from it before this.
    pub async fn heartbeat(&self, beat: &Beat) -> Result<Option<OffsetDateTime>, SendError> {
        let reply = self.post("/v1/heartbeat", beat).await?;
        let invalid = || SendError::Retry(format!("unexpected heartbeat reply: {reply}"));
        match &reply["previous"] {
            Value::Null => Ok(None),
            Value::String(previous) => OffsetDateTime::parse(previous, &Rfc3339)
                .map(Some)
                .map_err(|_| invalid()),
            _ => Err(invalid()),
        }
    }

    async fn post<T: serde::Serialize + ?Sized>(
        &self,
        path: &str,
        body: &T,
    ) -> Result<Value, SendError> {
        let url = format!("{}{path}", self.base_url);
        let response = self
            .client
            .post(&url)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .json(body)
            .send()
            .await
            .map_err(|err| SendError::Retry(format!("no response from {url}: {err}")))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if status.is_success() {
            return Ok(serde_json::from_str(&text).unwrap_or(Value::Null));
        }
        match status {
            StatusCode::BAD_REQUEST
            | StatusCode::UNPROCESSABLE_ENTITY
            | StatusCode::PAYLOAD_TOO_LARGE => {
                Err(SendError::Rejected(format!("{status}: {text}")))
            }
            // A wrong token or ingest switched off is fixed on the server, so
            // keep the changes and try again.
            _ => Err(SendError::Retry(format!("{status}: {text}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use tidemark_core::{Kind, Risk, Source, Target};
    use time::macros::datetime;

    use super::*;

    fn change(n: usize) -> IncomingChange {
        IncomingChange {
            occurred_at: datetime!(2026-12-30 02:00 UTC),
            source: Source::Kubernetes,
            kind: Kind::Deploy,
            action: "update".into(),
            actor: "unknown".into(),
            target: Target::default(),
            service: None,
            summary: format!("change {n}"),
            diff: None,
            risk: Risk::try_from(40).unwrap(),
            links: Vec::new(),
            raw_ref: format!("k8s:test/{n}"),
            revisions: Vec::new(),
            found_late: false,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn failed_batch_is_retried_whole() {
        let buffer = Buffer::default();
        buffer.push(change(1));
        buffer.push(change(2));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = sent.clone();
        let task = tokio::spawn(run(buffer.clone(), move |batch: Vec<IncomingChange>| {
            let log = log.clone();
            async move {
                let mut log = log.lock().unwrap();
                log.push(batch.iter().map(|c| c.raw_ref.clone()).collect::<Vec<_>>());
                if log.len() == 1 {
                    Err(SendError::Retry("server down".into()))
                } else {
                    Ok(())
                }
            }
        }));
        tokio::time::sleep(Duration::from_secs(5)).await;
        task.abort();
        let sent = sent.lock().unwrap();
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert_eq!(sent[0], sent[1]);
        assert_eq!(sent[0], ["k8s:test/1", "k8s:test/2"]);
        assert_eq!(buffer.len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn refused_batch_loses_only_the_invalid_item() {
        let buffer = Buffer::default();
        for n in 1..=5 {
            buffer.push(change(n));
        }
        let stored = Arc::new(Mutex::new(Vec::new()));
        let log = stored.clone();
        let task = tokio::spawn(run(buffer.clone(), move |batch: Vec<IncomingChange>| {
            let log = log.clone();
            async move {
                if batch.iter().any(|c| c.raw_ref == "k8s:test/3") {
                    return Err(SendError::Rejected(
                        "raw_ref looks like a credential".into(),
                    ));
                }
                log.lock()
                    .unwrap()
                    .extend(batch.into_iter().map(|c| c.raw_ref));
                Ok(())
            }
        }));
        tokio::time::sleep(Duration::from_secs(1)).await;
        task.abort();
        assert_eq!(
            *stored.lock().unwrap(),
            ["k8s:test/1", "k8s:test/2", "k8s:test/4", "k8s:test/5"]
        );
    }

    #[test]
    fn backoff_doubles_to_a_minute() {
        let mut delay = FIRST_RETRY;
        let mut seen = Vec::new();
        for _ in 0..8 {
            seen.push(delay.as_secs());
            delay = next_retry(delay);
        }
        assert_eq!(seen, [1, 2, 4, 8, 16, 32, 60, 60]);
    }

    #[test]
    fn full_buffer_drops_newest() {
        let buffer = Buffer::<IncomingChange>::default();
        for n in 0..=CAPACITY {
            buffer.push(change(n));
        }
        assert_eq!(buffer.len(), CAPACITY);
        let queue = buffer.inner.queue.lock().unwrap();
        assert_eq!(queue.dropped, 1);
        assert_eq!(
            queue.items.back().unwrap().raw_ref,
            format!("k8s:test/{}", CAPACITY - 1)
        );
    }

    #[test]
    fn plain_http_is_for_this_pod_and_cluster_services_only() {
        for ok in [
            "https://intake.tidemark.example.com",
            "http://127.0.0.1:7801",
            "http://[::1]:7801/",
            "http://localhost:7801",
            "http://tidemark.tidemark.svc:7801",
            "http://tidemark.tidemark.svc.cluster.local:7801",
        ] {
            assert!(Server::new(ok, "t").is_ok(), "{ok}");
        }
        for refused in [
            "http://10.0.0.5:7801",
            "http://tidemark.tidemark:7801",
            "http://intake.tidemark.example.com",
            "http://svc.example.com",
            "http://intake.svc.example.com",
            "http://intake.prod.svc.example.com",
            "http://a.b.c.svc.example.com",
            "http://a.b.c.svc",
            "http://.tidemark.svc",
            "ftp://intake.tidemark.example.com",
            "intake.tidemark.example.com",
        ] {
            assert!(Server::new(refused, "t").is_err(), "{refused}");
        }
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let hits = Arc::new(AtomicUsize::new(0));
        let elsewhere = {
            let hits = Arc::clone(&hits);
            axum::Router::new().fallback(move || {
                hits.fetch_add(1, Ordering::SeqCst);
                async { "ok" }
            })
        };
        let other = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other_url = format!("http://{}/v1/events", other.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(other, elsewhere).await });
        let redirector = axum::Router::new().fallback(move || {
            let to = other_url.clone();
            async move { axum::response::Redirect::temporary(&to) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, redirector).await });

        let server = Server::new(&url, "t").unwrap();
        let outcome = server.send(vec![change(1)]).await;
        assert!(matches!(outcome, Err(SendError::Retry(_))), "{outcome:?}");
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn server_debug_hides_token() {
        let server = Server::new("http://127.0.0.1:7800/", "s3cr3t-token").unwrap();
        let debug = format!("{server:?}");
        assert!(!debug.contains("s3cr3t"), "{debug}");
        assert!(debug.contains("http://127.0.0.1:7800"), "{debug}");
    }
}
