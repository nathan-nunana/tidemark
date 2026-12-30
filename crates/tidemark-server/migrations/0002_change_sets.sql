-- One row per revision, so concurrent writers agree on a single change set
-- and the link survives after retention deletes older events.
CREATE TABLE change_sets (
    revision TEXT PRIMARY KEY,
    id       TEXT NOT NULL
);

INSERT INTO change_sets (revision, id)
SELECT revision, MIN(change_set_id)
FROM change_events
WHERE revision IS NOT NULL
GROUP BY revision;
