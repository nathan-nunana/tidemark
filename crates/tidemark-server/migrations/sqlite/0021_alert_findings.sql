-- What people and agents recorded about an alert afterwards: the change that
-- caused it, or the cause in words, and how it was resolved. Rows are never
-- changed, so the history of what was thought stays; an alert's latest row is
-- its finding. cause_change is a change event's id, which stays the same when
-- change sets merge.
CREATE TABLE alert_findings (
    id INTEGER PRIMARY KEY,
    alert_id INTEGER NOT NULL,
    cause_change TEXT,
    cause TEXT,
    resolution TEXT,
    recorded_by TEXT NOT NULL,
    recorded_at INTEGER NOT NULL
);
CREATE INDEX alert_findings_by_alert ON alert_findings (alert_id, recorded_at);
