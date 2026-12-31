-- Alerts that monitoring sent. One row per alert instance: the sender's
-- fingerprint and the time it started. ended_at is set when it resolves.
-- Only the labels ranking reads are kept; other labels and annotations are
-- dropped, because they can hold anything.
CREATE TABLE alerts (
    id INTEGER PRIMARY KEY,
    source TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    name TEXT NOT NULL,
    summary TEXT NOT NULL,
    severity TEXT,
    cluster TEXT,
    namespace TEXT,
    service TEXT,
    aws_account TEXT,
    url TEXT,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    UNIQUE (source, fingerprint, started_at)
);
CREATE INDEX alerts_by_time ON alerts (started_at);
