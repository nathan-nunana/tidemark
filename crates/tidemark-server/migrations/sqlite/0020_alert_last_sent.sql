-- When Tidemark last heard an alert sent, which --alert-stale-hours checks.
-- Alerts open now count as sent now, so none ends before it is due.
ALTER TABLE alerts ADD COLUMN last_sent_at BIGINT;
UPDATE alerts SET last_sent_at = CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)
WHERE ended_at IS NULL;
