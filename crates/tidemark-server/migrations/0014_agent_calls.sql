-- What an agent read through its token: the MCP tool it was serving, the
-- tool call that grouped its reads, and the answer it got back, up to a
-- size limit. Rows of people leave these empty.
ALTER TABLE read_audit ADD COLUMN agent INTEGER NOT NULL DEFAULT 0;
ALTER TABLE read_audit ADD COLUMN tool TEXT;
ALTER TABLE read_audit ADD COLUMN call TEXT;
ALTER TABLE read_audit ADD COLUMN answer TEXT;
ALTER TABLE read_audit ADD COLUMN answer_bytes INTEGER;

CREATE INDEX read_audit_agent_at ON read_audit (agent, at);
