# GitLab

GitLab sends merges, pipelines and deployments to the intake as webhooks. This page needs the intake reachable over HTTPS, as [sign-in and teams](../install/eks.md#4-sign-in-and-teams) sets up.

Give each group's webhook a secret of its own, bound in `senders.yaml` to the paths it may send for, so one group's maintainers can't send merges into another's projects:

```bash
secret=$(openssl rand -hex 32)
cat >> senders.yaml <<EOF
gitlab:
  - name: payments
    secret_sha256: $(printf %s "$secret" | shasum -a 256 | cut -d' ' -f1)
    paths: [payments]
EOF
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set-file senders=senders.yaml
echo "$secret"; unset secret
```

In GitLab, add the webhook to the `payments` group under **Settings → Webhooks**, with:

- URL `https://intake.tidemark.example.com/v1/webhooks/gitlab`;
- the secret token the last command printed;
- the triggers **Merge request events**, **Pipeline events** and **Deployment events**.

Repeat for each other group, adding its entry under `gitlab:`. Check it: **Test → Merge request events** answers 202, and the Sources screen lists GitLab. A project outside the hook's paths answers 403.

To link a rollout to its commit, set the annotation `tidemark.dev/revision` to the commit SHA on the Deployment, or tag images with the full 40-character SHA. Give teams their projects with `gitlab:` in the [teams file](../install/eks.md#4-sign-in-and-teams).
