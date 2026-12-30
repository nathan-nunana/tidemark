-- Workload health as agents report it: each row holds from `at` until the
-- next row for the same workload. status is healthy, affected, failing or
-- gone.
CREATE TABLE health (
    id INTEGER PRIMARY KEY,
    cluster TEXT NOT NULL,
    namespace TEXT NOT NULL,
    workload_kind TEXT NOT NULL,
    workload TEXT NOT NULL,
    service TEXT NOT NULL,
    status TEXT NOT NULL,
    text TEXT NOT NULL,
    at INTEGER NOT NULL
);
CREATE INDEX health_by_workload ON health (cluster, namespace, workload_kind, workload, at);
CREATE INDEX health_by_time ON health (at);
