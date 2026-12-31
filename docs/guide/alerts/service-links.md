# Service links

To draw what each service depends on as lines on the Replay map, and to let ranking favour changes to what an alerting service depends on, write a services file starting from the example and give it to the chart:

```yaml
{{#include ../../../deploy/services.example.yaml}}
```


```bash
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set-file services=services.yaml
```

Names are the ones the map shows: a workload's `app.kubernetes.io/name` label, else its workload name, and an AWS resource's name. A dependency the map has no node for gets one. Check it: `GET /v1/service-links` lists the links.

To group the map by app, give a service a `project`, as the example does for `checkout` and `orders`. Without one, a workload's `app.kubernetes.io/part-of` label names its app, and without that, its namespace. An AWS resource joins the app of what depends on it when that is one app, and a shared group when several apps depend on it. `GET /v1/service-links` lists each service's `project` under `projects`.

A workload or AWS resource without an `app.kubernetes.io/name` label or a service tag can still count towards its service: list its name or ARN under that service's `resources`. Replay then shows an AWS change to it on that service's node, and `GET /v1/service-links` lists them under `resources`.
