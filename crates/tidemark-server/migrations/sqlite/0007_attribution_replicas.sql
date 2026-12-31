-- A scale's actor: the audit log can't show that the scale wrote, so the
-- actor applies only to a change that set replicas to exactly this count.
-- NULL for actors proven another way.
ALTER TABLE attributions ADD COLUMN replicas BIGINT;
