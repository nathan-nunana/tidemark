-- How far back history has been loaded for each scope, such as one
-- region's CloudTrail events. A later run starts from done_until.
CREATE TABLE backfills (
    scope TEXT PRIMARY KEY,
    done_until BIGINT NOT NULL
);
