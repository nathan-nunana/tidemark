# Helm values diffs

Helm values diffs are off by default, because Helm keeps each release's values in a Secret and values can hold credentials. To turn them on for releases in some namespaces, list them:

```bash
helm upgrade tidemark-agent deploy/helm/tidemark-agent -n tidemark --wait --reuse-values \
  --set 'helm.namespaces={payments,search}'
```

This grants the agent get, list and watch on Secrets in those namespaces only. Kubernetes can't narrow that to Helm's Secrets, so the agent could read any Secret there; it lists only Secrets of type `helm.sh/release.v1` and decodes nothing else. The chart refuses `kube-system` and the agent's own namespace, whose Secrets hold controller and service account tokens. Pick namespaces where that is acceptable. A finished install, upgrade or rollback shows as `Upgraded <release> to revision <n> (<chart>)` in its namespace, and its diff shows the chart version and each values path that was added, removed or changed, never a value. Rollouts Helm wrote during it join it through Helm's annotations. Helm doesn't record who ran it, so the actor is `unknown`.

Check it: `helm upgrade` a release in one of those namespaces with `--set` on any value, and the Changes screen shows the upgrade with that path marked changed.
