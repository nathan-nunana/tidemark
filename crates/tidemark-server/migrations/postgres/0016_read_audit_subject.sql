-- The OIDC subject of the person who made each read, which their provider
-- assigns and they can't change. Agents' reads leave it empty.
ALTER TABLE read_audit ADD COLUMN subject TEXT;
