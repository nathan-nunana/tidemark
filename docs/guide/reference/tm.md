# tm

`tm` reads changes and causes from a terminal, and `tm mcp` serves them to AI agents. Install it with `cargo install --path crates/tidemark-cli`. `tm <command> --help` prints the same options.

Every command takes:

| Option | Environment variable | Meaning |
| --- | --- | --- |
| `--server-url` | `TIDEMARK_URL` | The server's base URL, such as `https://tidemark.example.com`. Without a token it defaults to a server without sign-in at `http://127.0.0.1:7800`. With a token it must be given, so the token only goes where it was meant to |
| `--token` | `TIDEMARK_TOKEN` | An agent token from the [teams file](files.md#teams-file). Reads are scoped to the agent's teams and go in the read audit log. Not needed for a server without sign-in, reached on loopback |

## tm changes

What changed in a window, newest first, in UTC. For example, `tm changes --ns payments --since 2h`.

| Option | Meaning |
| --- | --- |
| `--since` | How far back to look, such as `30m`, `2h` or `7d`, or an RFC 3339 time. Default `2h` |
| `--until` | The end of the window, as an RFC 3339 time. Default now |
| `--namespace`, `--ns` | Only this namespace |
| `--cluster` | Only this cluster, as its agent names it |
| `--service` | Only changes mapped to this service |
| `--source` | Only this source, such as `kubernetes`, `cloudtrail`, `gitlab`, `terraform` or `argocd` |
| `--aws-account` | Only this AWS account ID |
| `--resource` | Only changes to this resource, by name or ARN |
| `--actor` | Only changes by this actor |
| `--limit` | The most changes to list. Default 50 |
| `--json` | Print the API's JSON |

## tm causes

`tm causes [ALERT]` lists the changes most likely to have caused an alert, with each rule's points and reason. `ALERT` is an alert's id, or a name, which means the latest alert with that name in the last 24 hours. Without one it lists those alerts. `--json` prints the API's JSON.

## tm mcp

Serves MCP tools on stdin and stdout: the read-only `list_changes`, `get_change`, `changes_before_alert` and `who_changed`, and `record_finding`, which saves what caused an alert in Tidemark for agents whose teams file entry says `record: true`. See [AI agents and tm](../agents.md) for the agent's settings.
