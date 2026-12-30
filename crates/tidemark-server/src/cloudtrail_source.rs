//! Reads CloudTrail events from Tidemark's SQS queue. The queue is the only
//! AWS resource Tidemark touches: it receives messages and deletes the ones
//! it has handled.

use std::{sync::Arc, time::Duration};

use aws_sdk_sqs::error::DisplayErrorContext;
use tidemark_core::{Collector, Redactor};
use time::OffsetDateTime;

use crate::{
    cloudtrail::{Cloudtrail, Envelope},
    store::{IngestError, Store},
};

/// SQS returns at most 10 messages per receive.
const BATCH: i32 = 10;
/// Long polling: a receive waits up to this long for messages.
const WAIT_SECONDS: i32 = 20;
/// Pause after a failed receive, so a broken queue doesn't spin.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// What happened to one message.
#[derive(Debug, PartialEq, Eq)]
pub enum Handled {
    Stored,
    /// Read, but not a change, such as a read-only call.
    Ignored,
    /// Not an EventBridge event. Left for the dead-letter queue.
    Unreadable,
    /// The store refused it. Left for the dead-letter queue.
    Refused,
    /// The database failed. Left on the queue to be retried.
    Failed,
}

impl Handled {
    /// Whether the message is done with. The rest go back to the queue, and
    /// its redrive policy moves them to the dead-letter queue after 5 tries.
    pub fn delete(&self) -> bool {
        matches!(self, Handled::Stored | Handled::Ignored)
    }
}

/// Receives from `queue_url` until the process stops.
pub async fn poll(queue_url: String, store: Store, redactor: Arc<Redactor>) {
    let config = aws_config::load_from_env().await;
    let client = aws_sdk_sqs::Client::new(&config);
    tracing::info!(queue_url, "reading CloudTrail events from SQS");
    loop {
        let received = client
            .receive_message()
            .queue_url(&queue_url)
            .max_number_of_messages(BATCH)
            .wait_time_seconds(WAIT_SECONDS)
            .send()
            .await;
        let messages = match received {
            Ok(output) => output.messages.unwrap_or_default(),
            Err(err) => {
                tracing::warn!(error = %DisplayErrorContext(&err), "could not receive CloudTrail events");
                tokio::time::sleep(RETRY_AFTER).await;
                continue;
            }
        };
        for message in messages {
            let Some(receipt) = message.receipt_handle() else {
                continue;
            };
            let handled = handle(
                message.body().unwrap_or_default(),
                &store,
                &redactor,
                OffsetDateTime::now_utc(),
            )
            .await;
            if !handled.delete() {
                tracing::warn!(outcome = ?handled, id = message.message_id(), "left a CloudTrail event on the queue");
                continue;
            }
            if let Err(err) = client
                .delete_message()
                .queue_url(&queue_url)
                .receipt_handle(receipt)
                .send()
                .await
            {
                // It comes back and is stored once, since raw_ref dedupes it.
                tracing::warn!(error = %DisplayErrorContext(&err), "could not delete a CloudTrail event");
            }
        }
    }
}

pub async fn handle(
    body: &str,
    store: &Store,
    redactor: &Redactor,
    now: OffsetDateTime,
) -> Handled {
    let Ok(envelope) = serde_json::from_str::<Envelope>(body) else {
        return Handled::Unreadable;
    };
    handle_envelope(envelope, store, redactor, now).await
}

/// Collects, redacts and stores one event, whatever it was read from.
pub async fn handle_envelope(
    envelope: Envelope,
    store: &Store,
    redactor: &Redactor,
    now: OffsetDateTime,
) -> Handled {
    let mut changes = Cloudtrail.collect(envelope, now);
    if changes.is_empty() {
        return Handled::Ignored;
    }
    for change in &mut changes {
        if let Err(err) = redactor.redact(change) {
            tracing::warn!(error = %err, "refused a CloudTrail event");
            return Handled::Refused;
        }
    }
    match store.ingest(changes, now).await {
        Ok(_) => Handled::Stored,
        Err(IngestError::Invalid(message)) => {
            tracing::warn!(error = message, "refused a CloudTrail event");
            Handled::Refused
        }
        Err(IngestError::Database(err)) => {
            tracing::error!(error = %err, "could not store a CloudTrail event");
            Handled::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use time::macros::datetime;

    use super::*;
    use crate::{
        cloudtrail::tests::security_group_edit,
        store::tests::{memory_store, stored_by_ref},
    };

    const NOW: OffsetDateTime = datetime!(2026-12-30 09:20 UTC);
    const RAW_REF: &str = "cloudtrail:111122223333/eu-west-1/c5e1a7a2-4f0b-4d3c-9a77-0f2b1f3e4d5c";

    #[tokio::test]
    async fn stores_and_deletes_a_write_call() {
        let store = memory_store().await;
        let body = security_group_edit().to_string();
        let handled = handle(&body, &store, &Redactor::builtin(), NOW).await;
        assert_eq!(handled, Handled::Stored);
        assert!(handled.delete());
        let stored = stored_by_ref(&store, RAW_REF).await;
        assert_eq!(stored.observed_at, NOW);

        // A redelivered message is stored once and still deleted.
        let again = handle(&body, &store, &Redactor::builtin(), NOW).await;
        assert!(again.delete());
    }

    #[tokio::test]
    async fn ignored_events_are_deleted_and_unreadable_ones_kept() {
        let store = memory_store().await;
        let mut read = security_group_edit();
        read["detail"]["readOnly"] = json!(true);
        let handled = handle(&read.to_string(), &store, &Redactor::builtin(), NOW).await;
        assert_eq!(handled, Handled::Ignored);
        assert!(handled.delete());

        let handled = handle("not json", &store, &Redactor::builtin(), NOW).await;
        assert_eq!(handled, Handled::Unreadable);
        assert!(!handled.delete());
    }

    #[test]
    fn refused_and_failed_messages_stay_on_the_queue() {
        assert!(!Handled::Refused.delete());
        assert!(!Handled::Failed.delete());
    }

    #[tokio::test]
    async fn tokens_in_names_are_masked_before_storage() {
        let store = memory_store().await;
        let mut body = security_group_edit();
        body["detail"]["requestParameters"] = json!({"name": "deploy-glpat-aaaaaaaaaaaaaaaaaaaa"});
        let handled = handle(&body.to_string(), &store, &Redactor::builtin(), NOW).await;
        assert_eq!(handled, Handled::Stored);
        let stored = stored_by_ref(&store, RAW_REF).await;
        let stored = serde_json::to_string(&stored).unwrap();
        assert!(!stored.contains("glpat-"), "{stored}");
    }
}
