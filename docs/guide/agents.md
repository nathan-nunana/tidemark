# AI agents and tm

AI agents such as Claude Code, HolmesGPT or Cursor read changes and ranked causes through `tm mcp`, an MCP server that runs beside the agent and reads the API with its own token. It needs [sign-in](install/eks.md#4-sign-in-and-teams). Make a token for each agent, keep it where the agent runs, and add only its SHA-256 to the teams file with the teams it reads as:

```bash
TOKEN="$(openssl rand -hex 32)"
printf %s "$TOKEN" | shasum -a 256
```

```yaml
agents:
  - name: holmes
    token_sha256: <the SHA-256>
    teams: [payments]
```

Upgrade the server with the new teams file as in [sign-in and teams](install/eks.md#4-sign-in-and-teams). Then install `tm` where the agent runs, with `cargo install --path crates/tidemark-cli`, and add it to the agent's MCP settings. Most agents take this form:

```json
{
  "mcpServers": {
    "tidemark": {
      "command": "tm",
      "args": ["mcp"],
      "env": { "TIDEMARK_URL": "https://tidemark.example.com", "TIDEMARK_TOKEN": "<the token>" }
    }
  }
}
```

## Recording what caused an alert

An agent only reads unless its teams file entry says `record: true`. With it, the `record_finding` tool saves what caused an alert it can see, as the change id or in words, and how it was resolved. Each finding is kept with the agent's name, as `agent:<name>`, beside the ones people record on the Alerts screen, and the latest one shows there, in the alert list and in `changes_before_alert`. It never changes anything in the systems Tidemark watches.

```yaml
agents:
  - name: holmes
    token_sha256: <the SHA-256>
    teams: [payments]
    record: true
```

Turn it on for agents you trust to record what people confirmed, not what they guess.

## From a terminal

`tm changes` and `tm causes` read with the same token from a terminal, for example `tm changes --ns payments --since 2h`. An agent sees what its teams see and is never an admin. Check it: ask the agent which changes came before the last alert. Its answer names the changes Replay ranks first, and an admin sees the question, the reads it made and what each answered on the Ask an agent screen.
