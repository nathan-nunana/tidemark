# Slack and PagerDuty notes

To post each firing alert's likely causes to Slack, create an incoming webhook for the channel in a Slack app, under **Incoming Webhooks**, and give its URL to the server:

```bash
kubectl -n tidemark create secret generic tidemark-slack --from-literal=webhook-url='<webhook URL>'
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set slack.existingSecret=tidemark-slack
```

To add them as a note on each PagerDuty incident, create a REST API key under **Integrations → API Access Keys**, and name the PagerDuty user the notes are written as:

```bash
kubectl -n tidemark create secret generic tidemark-pagerduty-notes --from-literal=api-token='<API key>'
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set pagerduty.notes.existingSecret=tidemark-pagerduty-notes \
  --set pagerduty.notes.from=oncall@example.com
```

For an EU account, also set `pagerduty.notes.apiUrl=https://api.eu.pagerduty.com`. The channel and the incident see every alert's causes, whatever the teams file allows. Each cause is named by the merge it started from, as on the Alerts screen, with who made it, its points and the reasons for them. With sign-in on, the Slack post ends with **Open in Tidemark**, which opens Replay at the minute the alert started. Check it: fire a test alert, and the top 3 causes reach the channel within a minute. They are posted again at 5 and 15 minutes only when they change.
