# Likely causes

The [Alerts](alerts.md) screen lists the changes most likely to have caused each alert, best first. Each entry shows the change's latest event, its time, who made it, its score in points, and a chip for each rule it met. Replay names the first in its banner and tags its card on the map.

In the demo the first cause reads:

```text
RevokeSecurityGroupIngress on orders-db-sg, tcp 5432 from cluster-nodes
AWS · 11:11 · platform-admin · 86 points
+40  checkout depends on orders-db
+16  5 minutes before the alert
+15  A network change
+15  Made by arn:aws:sts::111122223333:assumed-role/platform-admin/console, not by automation
```

Tidemark ranks change sets, not single events, so a merge, its pipeline and its rollout score together. A change set meets a rule when any of its events does.

## The rules

| Rule | Points | Reason shown |
| --- | --- | --- |
| It changed the service that alerted | 50 | Changed checkout, the service that alerted |
| Else, it changed something the alerting service depends on, as the [services file](../alerts/service-links.md) says | 40 | checkout depends on orders-db through orders |
| It is in the alert's namespace, else its cluster, else its AWS account | 10 | In shop on prod-eu-1, as the alert is |
| It was the last change to whichever of the alerting service and its dependencies went unhealthy first | 40 | payments was the first to go unhealthy, 10 seconds after this change |
| How close it came before the alert: 20 right before, halving every 15 minutes | up to 20 | 5 minutes before the alert |
| An IAM, network, config or infrastructure change | 15 | A network change |
| A person made it, not automation | 15 | Made by dev@example.com, not by automation |
| Every event in it is autoscaling or a Node coming and going | −30 | Routine: autoscaling |

Only changes in the hour before the alert are ranked, up to the alert's start. A change after the alert started can't have caused it, so it isn't listed.

Points add up, and ties go to the later change. Read the reasons rather than the score: 86 against 68 means the first met more rules, not that it is a little more likely. A change that can't be tied to a service scores only on place, time, kind and person, so a change made 2 minutes before the alert can outrank the real cause if the real cause's workload has no service label. Label workloads with `app.kubernetes.io/name`, or list them under their service's `resources` in the services file.

The agents' health reports settle most of these. When checkout alerts because payments broke, payments went unhealthy first, and the last change to payments before it did gets 40 points, however many changes landed on checkout in the minutes since. Only a service still unhealthy when the alert started counts, so a deploy whose pods were briefly slow to start isn't blamed. An alert from PagerDuty names no cluster, so health reports from every cluster count for it.

## Actors and automation

The person rule never counts `unknown`, because nothing says it was a person. It also skips actors that look like automation: `system:` accounts, `argocd`, `flux`, and names containing `gitlab-ci`, `pipeline` or `horizontal-pod-autoscaler`. Add your CI roles to that list in the [ranking file](../alerts/ranking.md), or every change your pipeline's IAM role makes gets 15 points as if a person made it.

## Late changes

A CloudTrail event can reach Tidemark minutes after it happened. Ranking uses when it happened, so the change still ranks, but it reads "Arrived after the alert fired, so a ranking at the time would have missed it". A [Slack or PagerDuty note](../alerts/notifications.md) sent when the alert fired didn't have it; the notes posted again at 5 and 15 minutes include it if it had arrived by then.

## When there are none

"No changes you can see came before the alert" means nothing in the hour before it is in your teams' namespaces, clusters or accounts. Someone who sees more may get a list.

The window, the weights and the automation list can all be changed in the [ranking file](../alerts/ranking.md). The API gives the same list at `GET /v1/alerts/{id}/causes`.
