-- Times are Unix milliseconds in UTC. Enums are stored as their wire names.
-- Plain types only, so the same schema runs on Postgres.
CREATE TABLE change_events (
    id            TEXT    PRIMARY KEY,
    occurred_at   BIGINT  NOT NULL,
    observed_at   BIGINT  NOT NULL,
    source        TEXT    NOT NULL,
    kind          TEXT    NOT NULL,
    action        TEXT    NOT NULL,
    actor         TEXT    NOT NULL,
    cluster       TEXT,
    namespace     TEXT,
    resource_type TEXT,
    name          TEXT,
    aws_account   TEXT,
    region        TEXT,
    arn           TEXT,
    service       TEXT,
    summary       TEXT    NOT NULL,
    diff          TEXT,
    risk          INTEGER NOT NULL,
    links         TEXT,
    raw_ref       TEXT    NOT NULL,
    revision      TEXT,
    change_set_id TEXT    NOT NULL
);

CREATE UNIQUE INDEX change_events_source_raw_ref ON change_events (source, raw_ref);
CREATE INDEX change_events_occurred_at ON change_events (occurred_at);
CREATE INDEX change_events_service ON change_events (service);
CREATE INDEX change_events_revision ON change_events (revision);
CREATE INDEX change_events_change_set_id ON change_events (change_set_id);
