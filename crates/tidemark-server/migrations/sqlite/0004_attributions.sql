-- Actors read from audit logs whose change hasn't arrived yet. Ingest
-- applies and deletes them; ones left over expire after a day.
CREATE TABLE attributions (
    source TEXT NOT NULL,
    raw_ref TEXT NOT NULL,
    actor TEXT NOT NULL,
    received_at BIGINT NOT NULL,
    PRIMARY KEY (source, raw_ref)
);
