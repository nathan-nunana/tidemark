# GitHub

GitHub sends pushes, merged pull requests, workflow runs and deployments to the intake as webhooks, each joined to the rollout of its commit. This page needs the intake reachable over HTTPS, as [sign-in and teams](../install/eks.md#4-sign-in-and-teams) sets up.

Create a webhook secret and give it to the server:

```bash
kubectl -n tidemark create secret generic tidemark-github --from-literal=webhook-secret="$(openssl rand -hex 32)"
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set github.existingSecret=tidemark-github
kubectl -n tidemark get secret tidemark-github -o jsonpath='{.data.webhook-secret}' | base64 -d
```

In GitHub, add a webhook to each organization or repository you want, under **Settings → Webhooks**, with:

- payload URL `https://intake.tidemark.example.com/v1/webhooks/github` and content type `application/json`;
- the secret from the last command;
- the events **Pushes**, **Pull requests**, **Workflow runs** and **Deployment statuses**.

Tidemark checks each delivery's signature, but it has to read the body first, so anyone who reaches the intake can make it read up to its 64 MiB budget for GitHub and refuse deliveries while that lasts. If the intake faces the internet, allow `/v1/webhooks/github` only from the `hooks` ranges GitHub lists at `https://api.github.com/meta`, in the Ingress or a security group in front of it. A refused delivery can be sent again from **Recent Deliveries**.

Check it: GitHub's ping on saving the hook shows a green tick under **Recent Deliveries**, and the Sources screen lists GitHub. Give teams their repositories with `github:` in the teams file, as `gitlab:` does for [GitLab](gitlab.md). To link a rollout to its commit, set `tidemark.dev/revision` or tag images with the full SHA, as for GitLab.
