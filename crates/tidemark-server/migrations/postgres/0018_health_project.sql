-- The app a workload is part of, from its app.kubernetes.io/part-of label,
-- which groups the Replay map. Reports from older agents leave it empty.
ALTER TABLE health ADD COLUMN project TEXT;
