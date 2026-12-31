-- A change can carry several revisions, such as a pipeline's commit SHA and
-- pipeline ID. They are stored as a JSON array. json_array is SQLite's; on
-- Postgres the copy would use json_build_array.
ALTER TABLE change_events ADD COLUMN revisions TEXT;
UPDATE change_events SET revisions = json_array(revision) WHERE revision IS NOT NULL;
DROP INDEX change_events_revision;
ALTER TABLE change_events DROP COLUMN revision;
