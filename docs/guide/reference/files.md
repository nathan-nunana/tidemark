# Files

The server reads four YAML files at startup. None of them holds a token, so they can live in Git or a ConfigMap. Restart the server, or upgrade the chart, after changing one. Each example below is the file in `deploy/`, with every field explained.

## Senders file

Who may write what: the SHA-256 of each agent token, Terraform token and GitLab webhook secret, and what each may write for. Give it with `--senders-file`, or the server chart's `senders` value.

```yaml
{{#include ../../../deploy/senders.example.yaml}}
```

## Teams file

Which OIDC groups read which clusters, namespaces, AWS accounts, GitLab paths and GitHub repositories, who is an admin, and the agent tokens `tm mcp` reads with. Give it with `--teams-file`, or `oidc.teams` in the server chart. Someone in no team sees nothing.

```yaml
{{#include ../../../deploy/teams.example.yaml}}
```

## Services file

What each service depends on, drawn as links on the Replay map and used by ranking, and the workloads and AWS resources that belong to a service without a label or tag naming it. Give it with `--services-file`, or the server chart's `services` value. See [Service links](../alerts/service-links.md).

```yaml
{{#include ../../../deploy/services.example.yaml}}
```

## Ranking file

The ranking rules' weights, the window before an alert, and which actors are automation. Every value shown is the default. Give it with `--ranking-file`, or the server chart's `ranking` value. See [Likely causes](../use/causes.md).

```yaml
{{#include ../../../deploy/ranking.example.yaml}}
```
