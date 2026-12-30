# Slice 5b: CloudTrail backfill at setup

The queue only holds write calls from when the Terraform module was applied.
This slice fills in what came before, from CloudTrail's 90-day event history.

## Decisions

- **Flags.**
  - `--cloudtrail-backfill-regions eu-west-1,us-east-1` turns the backfill on.
  - `--cloudtrail-backfill-days` (1 to 90, default 90) sets how far back the
    first run reaches.
- **When it runs.** At startup, once per region, in the background. A finished
  run records how far it got in a new `backfills` table. A later start only
  fetches from that point, so restarts also fill outages longer than the
  queue's 4-day retention.
- **Paging.** `LookupEvents` with `ReadOnly=false`, paced to one request every
  500 ms, which is AWS's limit of 2 per second per account and region. Regions
  run one after another.
- **Reuse.** Each event's `CloudTrailEvent` is the same record EventBridge puts
  in `detail`, so it goes through the CloudTrail collector and the SQS
  reader's handling. Its `raw_ref` matches the queue's, so overlap is stored
  once.
- **Not found late.** The record carries the call's exact time. The gap from
  `observed_at` already shows it arrived late.
- **Overlap.** Events can take about 15 minutes to reach `LookupEvents`. A
  finished run therefore records its end as 15 minutes before it started, and
  the next run overlaps that window. Pages come newest first, so a run that
  stops partway records nothing and starts over the next time. Dedupe keeps
  that safe.
- **Permissions.** `cloudtrail:LookupEvents` is read-only and can't be limited
  to one resource. The module outputs it separately as `backfill_policy_json`,
  so the backfill stays optional.

## Tasks

1. Store: the `0006_backfills.sql` migration, `backfilled_until` and
   `set_backfilled_until`.
2. Server: `cloudtrail_backfill.rs` with the window, record parsing and the
   paging loop. Tests for the window and for stored records.
3. Flags in `main.rs`.
4. Terraform: the `backfill_policy_json` output.
5. Docs: design doc, CHANGELOG, roadmap and module README.
