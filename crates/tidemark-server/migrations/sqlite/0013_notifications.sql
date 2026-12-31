-- What each notification channel was told about an alert: one row per
-- check, at 0, 5 and 15 minutes after the alert started. causes holds the
-- top change set IDs, comma-separated, best first. posted is 0 when the
-- causes hadn't changed since the last post, so nothing was sent.
CREATE TABLE notifications (
    alert_id INTEGER NOT NULL,
    channel TEXT NOT NULL,
    stage INTEGER NOT NULL,
    causes TEXT NOT NULL,
    posted INTEGER NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (alert_id, channel, stage)
);
