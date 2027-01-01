# Alerts

To mark alerts on the Replay screen, create a token for Alertmanager or Grafana and give it to the server:

```bash
kubectl -n tidemark create secret generic tidemark-alerts --from-literal=token="$(openssl rand -hex 32)"
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set alerts.existingSecret=tidemark-alerts
```

In Alertmanager, add a receiver and route alerts to it. Mount the same Secret into Alertmanager's pod so the token stays out of its config:

```yaml
receivers:
  - name: tidemark
    webhook_configs:
      - url: https://intake.tidemark.example.com/v1/alerts
        send_resolved: true
        http_config:
          authorization:
            type: Bearer
            credentials_file: /etc/tidemark/token
```

Alertmanager sends a firing alert again at every `repeat_interval`, 4 hours by default. If it restarts before an alert resolves, the resolution never comes and the alert stays firing in Tidemark. To end such alerts, set `alerts.staleHours` well above the repeat interval, such as `--set alerts.staleHours=12`. An alert not sent for that long ends at when it was last sent. The same applies to Grafana, which repeats on its notification policy's interval.

In Grafana, add a **Webhook** contact point with that URL, method POST, and the token under **Authorization header credentials**, with scheme `Bearer`.

For PagerDuty, add a **Generic Webhook (v3)** under **Integrations → Generic Webhooks**, with the URL `https://intake.tidemark.example.com/v1/alerts/pagerduty`, the scope you want, and the events **incident.triggered**, **incident.resolved** and **incident.reopened**. Copy the signing secret PagerDuty shows once, and give it to the server:

```bash
kubectl -n tidemark create secret generic tidemark-pagerduty --from-literal=webhook-secret='<signing secret>'
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set pagerduty.existingSecret=tidemark-pagerduty
```

PagerDuty incidents carry no cluster or namespace, so only users who see everything see them until ranking maps services to teams. Name PagerDuty services as the map does to have their alerts land on the right node.

Tidemark reads the labels `cluster`, `namespace`, `service` (or `app_kubernetes_io_name`, or `app`), `aws_account` and `severity`. With kube-prometheus-stack, an alert straight from a scraped series carries an `endpoint` label and a `service` naming the exporter, such as kube-state-metrics, so Tidemark takes its service from `deployment`, `statefulset` or `daemonset` instead. So does an alert about a pod's container, such as CPUThrottlingHigh, whose `service` names the kubelet that reported it. An alert without one of those, such as a failed Job or a node that needs a reboot, is kept without a service. Add `cluster` with Prometheus's `external_labels`, because an alert without it is shown only to users who see everything. Check it: fire a test alert, and it shows on the Replay slider at its start time.
