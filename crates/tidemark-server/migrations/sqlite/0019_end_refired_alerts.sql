-- End each open alert that fired again later, at the later copy's start,
-- as storing alerts now does. Before, a copy Prometheus fired again after
-- a restart left the first one open for ever.
UPDATE alerts SET ended_at = (
    SELECT MIN(later.started_at) FROM alerts later
    WHERE later.source = alerts.source AND later.fingerprint = alerts.fingerprint
      AND later.started_at > alerts.started_at
)
WHERE ended_at IS NULL AND EXISTS (
    SELECT 1 FROM alerts later
    WHERE later.source = alerts.source AND later.fingerprint = alerts.fingerprint
      AND later.started_at > alerts.started_at
);
