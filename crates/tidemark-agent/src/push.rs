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
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::Notify;

/// Changes held while the server is unreachable. Past this, new changes are
/// dropped and counted.
const CAPACITY: usize = 10_000;
/// The most changes in one request; the server takes up to 1000.
const MAX_BATCH: usize = 500;
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LONGEST_RETRY: Duration = Duration::from_mins(1);

#[derive(Debug, Clone, Default)]
pub struct Buffer {
    inner: Arc<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    queue: Mutex<Queue>,
    ready: Notify,
}

#[derive(Debug, Default)]
struct Queue {
    changes: VecDeque<IncomingChange>,
    dropped: u64,
}

impl Buffer {
    pub fn push(&self, change: IncomingChange) {
        let mut queue = self
            .inner
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if queue.changes.len() >= CAPACITY {
            queue.dropped += 1;
            if queue.dropped == 1 || queue.dropped.is_multiple_of(1000) {
                tracing::warn!(
                    dropped = queue.dropped,
                    "the change buffer is full because the server is unreachable; dropping new changes"
                );
            }
            return;
        }
        queue.changes.push_back(change);
        drop(queue);
        self.inner.ready.notify_one();
    }

    /// Waits until at least one change is queued, then takes up to `max`.
    async fn next_batch(&self, max: usize) -> Vec<IncomingChange> {
        loop {
            {
                let mut queue = self
                    .inner
                    .queue
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if !queue.changes.is_empty() {
                    let take = queue.changes.len().min(max);
                    return queue.changes.drain(..take).collect();
                }
            }
            self.inner.ready.notified().await;
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.inner.queue.lock().unwrap().changes.len()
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
/// after a wait that doubles each time, up to a minute.
pub async fn run<F, Fut>(buffer: Buffer, mut send: F)
where
    F: FnMut(Vec<IncomingChange>) -> Fut,
    Fut: Future<Output = Result<(), SendError>>,
{
    let mut delay = FIRST_RETRY;
    loop {
        let batch = buffer.next_batch(MAX_BATCH).await;
        loop {
            match send(batch.clone()).await {
                Ok(()) => {
                    tracing::debug!(changes = batch.len(), "pushed changes");
                    delay = FIRST_RETRY;
                    break;
                }
                Err(SendError::Rejected(reason)) => {
                    tracing::error!(
                        changes = batch.len(),
                        reason,
                        "the server rejected a batch; dropping it"
                    );
                    break;
                }
                Err(SendError::Retry(reason)) => {
                    tracing::warn!(retry_in = ?delay, reason, "could not push changes");
                    tokio::time::sleep(delay).await;
                    delay = next_retry(delay);
                }
            }
        }
    }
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

impl Server {
    pub fn new(base_url: &str, token: &str) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("tidemark-agent/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            client,
            base_url: base_url.trim_end_matches('/').to_owned(),
            token: token.into(),
        })
    }

    pub async fn send(&self, batch: Vec<IncomingChange>) -> Result<(), SendError> {
        self.post("/v1/events", &batch).await.map(drop)
    }

    /// Tells the server this agent is running, and returns when it last
    /// heard from it before this.
    pub async fn heartbeat(&self, cluster: &str) -> Result<Option<OffsetDateTime>, SendError> {
        let reply = self
            .post("/v1/heartbeat", &serde_json::json!({ "cluster": cluster }))
            .await?;
        let invalid = || SendError::Retry(format!("unexpected heartbeat reply: {reply}"));
        match &reply["previous"] {
            Value::Null => Ok(None),
            Value::String(previous) => OffsetDateTime::parse(previous, &Rfc3339)
                .map(Some)
                .map_err(|_| invalid()),
            _ => Err(invalid()),
        }
    }

    async fn post<T: k8s_openapi::serde::Serialize + ?Sized>(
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
            revision: None,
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
        let buffer = Buffer::default();
        for n in 0..=CAPACITY {
            buffer.push(change(n));
        }
        assert_eq!(buffer.len(), CAPACITY);
        let queue = buffer.inner.queue.lock().unwrap();
        assert_eq!(queue.dropped, 1);
        assert_eq!(
            queue.changes.back().unwrap().raw_ref,
            format!("k8s:test/{}", CAPACITY - 1)
        );
    }

    #[test]
    fn server_debug_hides_token() {
        let server = Server::new("http://127.0.0.1:7800/", "s3cr3t-token").unwrap();
        let debug = format!("{server:?}");
        assert!(!debug.contains("s3cr3t"), "{debug}");
        assert!(debug.contains("http://127.0.0.1:7800"), "{debug}");
    }
}
