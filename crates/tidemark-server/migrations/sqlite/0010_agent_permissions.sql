-- What each agent last said it may do beyond reading what it watches, as a
-- JSON array such as ["patch deployments.apps"]. NULL when it didn't say.
ALTER TABLE agents ADD COLUMN extra_permissions TEXT;
