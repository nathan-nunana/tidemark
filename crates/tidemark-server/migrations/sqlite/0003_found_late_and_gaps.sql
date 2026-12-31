-- Changes an agent found after the fact, such as on its first list after
-- being offline.
ALTER TABLE change_events ADD COLUMN found_late INTEGER NOT NULL DEFAULT 0;

-- The last heartbeat from each agent, keyed by cluster.
CREATE TABLE agents (
    cluster TEXT PRIMARY KEY,
    last_seen BIGINT NOT NULL
);

-- Times when an agent was not heard from, so changes may be missing.
CREATE TABLE gaps (
    cluster TEXT NOT NULL,
    started_at BIGINT NOT NULL,
    ended_at BIGINT NOT NULL
);

CREATE INDEX gaps_ended_at ON gaps (ended_at);
