-- The audit log readers each agent last said it runs, as a JSON array such
-- as ["cloudwatch"]. NULL when the agent didn't say.
ALTER TABLE agents ADD COLUMN audit TEXT;
