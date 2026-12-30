//! Loads CloudTrail write calls from before the queue existed, from the
//! 90-day event history that `LookupEvents` serves.
//!
//! `LookupEvents` allows 2 requests per second per account and region, so
//! requests are paced and regions run one after another. A finished region
//! records how far it got, so a later start only fetches what came since.

use std::{sync::Arc, time::Duration};

use aws_sdk_cloudtrail::{
    error::DisplayErrorContext,
    primitives::DateTime,
    types::{LookupAttribute, LookupAttributeKey},
};
use tidemark_core::Redactor;
use time::OffsetDateTime;

use crate::{
    cloudtrail::Envelope,
    cloudtrail_source::{Handled, handle_envelope},
    store::Store,
};

/// One request every 500 ms keeps to AWS's 2 per second.
const PACE: Duration = Duration::from_millis(500);
/// Events can take this long to reach `LookupEvents`, so a finished run
/// records its end this much earlier and the next run looks again.
const SETTLE: time::Duration = time::Duration::minutes(15);
/// The longest history CloudTrail keeps.
pub const MAX_DAYS: u16 = 90;

/// What a run loaded, for the log line at the end.
#[derive(Debug, Default, PartialEq, Eq)]
struct Tally {
    stored: u64,
    ignored: u64,
    skipped: u64,
}

impl Tally {
    fn add(&mut self, handled: &Handled) {
        match handled {
            Handled::Stored => self.stored += 1,
            Handled::Ignored => self.ignored += 1,
            Handled::Unreadable | Handled::Refused | Handled::Failed => self.skipped += 1,
        }
    }
}

/// Backfills each region in turn, then returns.
pub async fn run(regions: Vec<String>, days: u16, store: Store, redactor: Arc<Redactor>) {
    let config = aws_config::load_from_env().await;
    let mut throttle = tokio::time::interval(PACE);
    throttle.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    for region in regions {
        let scope = scope(&region);
        let started = OffsetDateTime::now_utc();
        let done = match store.backfilled_until(&scope).await {
            Ok(done) => done,
            Err(err) => {
                tracing::error!(
                    error = format!("{err:#}"),
                    region,
                    "could not read backfill progress"
                );
                continue;
            }
        };
        let from = window_start(done, started, days);
        let client = aws_sdk_cloudtrail::Client::from_conf(
            aws_sdk_cloudtrail::config::Builder::from(&config)
                .region(aws_sdk_cloudtrail::config::Region::new(region.clone()))
                .build(),
        );
        tracing::info!(region, from = %from, "loading CloudTrail history");
        match region_history(&client, from, started, &store, &redactor, &mut throttle).await {
            Ok(tally) => {
                if let Err(err) = store.set_backfilled_until(&scope, started - SETTLE).await {
                    tracing::error!(
                        error = format!("{err:#}"),
                        region,
                        "could not record backfill progress"
                    );
                }
                tracing::info!(
                    region,
                    stored = tally.stored,
                    ignored = tally.ignored,
                    skipped = tally.skipped,
                    "loaded CloudTrail history"
                );
            }
            Err(err) => tracing::warn!(
                error = err,
                region,
                "could not load CloudTrail history; it is tried again at the next start"
            ),
        }
    }
}

async fn region_history(
    client: &aws_sdk_cloudtrail::Client,
    from: OffsetDateTime,
    to: OffsetDateTime,
    store: &Store,
    redactor: &Redactor,
    throttle: &mut tokio::time::Interval,
) -> Result<Tally, String> {
    let writes = LookupAttribute::builder()
        .attribute_key(LookupAttributeKey::ReadOnly)
        .attribute_value("false")
        .build()
        .expect("key and value are set");
    let mut pages = client
        .lookup_events()
        .lookup_attributes(writes)
        .start_time(DateTime::from_secs(from.unix_timestamp()))
        .end_time(DateTime::from_secs(to.unix_timestamp()))
        .into_paginator()
        .send();
    let mut tally = Tally::default();
    loop {
        throttle.tick().await;
        let Some(page) = pages.next().await else {
            return Ok(tally);
        };
        let page = page.map_err(|err| DisplayErrorContext(&err).to_string())?;
        for event in page.events() {
            let handled = match event.cloud_trail_event().and_then(record) {
                Some(envelope) => {
                    handle_envelope(envelope, store, redactor, OffsetDateTime::now_utc()).await
                }
                None => Handled::Unreadable,
            };
            tally.add(&handled);
        }
    }
}

/// The scope a region's progress is kept under.
fn scope(region: &str) -> String {
    format!("cloudtrail:{region}")
}

/// Where a run starts: where the last one finished, but never further back
/// than `days`, which CloudTrail caps at 90.
fn window_start(done: Option<OffsetDateTime>, now: OffsetDateTime, days: u16) -> OffsetDateTime {
    let earliest = now - time::Duration::days(days.min(MAX_DAYS).into());
    done.map_or(earliest, |done| done.max(earliest))
}

/// `LookupEvents` gives each event's CloudTrail record as a JSON string, the
/// same record EventBridge puts in an event's `detail`.
fn record(json: &str) -> Option<Envelope> {
    serde_json::from_str(json).ok().map(Envelope::api_call)
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;
    use crate::{
        cloudtrail::tests::security_group_edit,
        store::tests::{memory_store, stored_by_ref},
    };

    const NOW: OffsetDateTime = datetime!(2026-12-30 12:00 UTC);

    #[test]
    fn first_run_reaches_back_the_chosen_days() {
        assert_eq!(window_start(None, NOW, 7), datetime!(2026-12-23 12:00 UTC));
        assert_eq!(window_start(None, NOW, 365), NOW - time::Duration::days(90));
    }

    #[test]
    fn later_runs_start_where_the_last_finished() {
        let done = datetime!(2026-12-29 08:00 UTC);
        assert_eq!(window_start(Some(done), NOW, 90), done);
        // A run finished long ago can still only reach back 90 days.
        let ancient = datetime!(2025-01-01 00:00 UTC);
        assert_eq!(
            window_start(Some(ancient), NOW, 90),
            NOW - time::Duration::days(90)
        );
    }

    #[tokio::test]
    async fn history_record_is_stored_like_a_queued_one() {
        let store = memory_store().await;
        let detail = security_group_edit()["detail"].to_string();
        let envelope = record(&detail).expect("a CloudTrail record");
        let handled = handle_envelope(envelope, &store, &Redactor::builtin(), NOW).await;
        assert_eq!(handled, Handled::Stored);
        let stored = stored_by_ref(
            &store,
            "cloudtrail:111122223333/eu-west-1/c5e1a7a2-4f0b-4d3c-9a77-0f2b1f3e4d5c",
        )
        .await;
        assert_eq!(
            stored.actor,
            "arn:aws:sts::111122223333:assumed-role/PlatformAdmin/ama@example.com"
        );
        assert!(!stored.found_late);
    }

    #[test]
    fn unreadable_history_is_counted_as_skipped() {
        assert!(record("not json").is_none());
        let mut tally = Tally::default();
        for handled in [Handled::Stored, Handled::Ignored, Handled::Unreadable] {
            tally.add(&handled);
        }
        assert_eq!(
            tally,
            Tally {
                stored: 1,
                ignored: 1,
                skipped: 1
            }
        );
    }
}
