# Ask an agent

Ask an agent shows what AI agents asked Tidemark through `tm mcp` in the last 24 hours. Only admins see it. Use it to check what an agent based an answer on before you act on it.

Each row is one question, put in words from the tool the agent called, such as "What changed before Checkout is failing?" or "What changed in namespace shop in the last 2h?". It shows when it was asked, which agent asked with which tool, and what the last read answered, such as "3 likely causes".

The latest question opens on its own; click a row to open or close it. It lists each read the agent made, as `GET /v1/...`, with the time to the second, the status Tidemark answered and the answer's size, then what the last read got back: the causes with their points, the changes with who made them, the alerts, or why it was refused. **Answer as sent** shows the JSON the agent got.

An agent sees only its teams' changes, already redacted, so the answer is what the agent saw, not everything Tidemark has. An answer over 128 KiB is shown by its size only. Answers are cleared when the source kept for the shortest time deletes its changes; the reads stay in the read audit log at `GET /v1/audit`.

To connect an agent, see [AI agents and tm](../agents.md).
