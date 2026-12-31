# Ranking

While an alert fires, the Replay screen lists the changes most likely to have caused it, with the points each rule gave. The defaults need no setup. To tune them, start from the example, add your CI roles to `automation_actors` so their changes don't count as a person's, and give it to the chart:

```yaml
{{#include ../../../deploy/ranking.example.yaml}}
```


```bash
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set-file ranking=ranking.yaml
```

Check it: `GET /v1/alerts/{id}/causes` for an alert from `GET /v1/alerts` lists its causes with their reasons.
