-- A session unused for an hour ends, so leaving a group takes effect soon
-- after someone stops using Tidemark. Existing sessions count as last used
-- when they began.
ALTER TABLE sessions ADD COLUMN last_used BIGINT NOT NULL DEFAULT 0;
UPDATE sessions SET last_used = expires_at - 43200000;
