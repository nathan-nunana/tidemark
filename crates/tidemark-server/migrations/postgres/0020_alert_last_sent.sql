-- When Tidemark last heard an alert sent, which --alert-stale-hours checks.
-- Alerts open now count as sent now, so none ends before it is due.
ALTER TABLE alerts ADD COLUMN last_sent_at BIGINT;
UPDATE alerts SET last_sent_at = (EXTRACT(EPOCH FROM now()) * 1000)::BIGINT
WHERE ended_at IS NULL;
