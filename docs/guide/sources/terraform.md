# Terraform

CI posts each plan it applies, right after the apply succeeds. Give each team's CI a token of its own, bound in `senders.yaml` to the AWS accounts it applies to, so one team's job can't post an apply into another team's account:

```bash
token=$(openssl rand -hex 32)
cat >> senders.yaml <<EOF
terraform:
  - name: payments-infra
    token_sha256: $(printf %s "$token" | shasum -a 256 | cut -d' ' -f1)
    aws_accounts: ["111122223333"]
    gitlab_paths: [payments/infra]
EOF
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set-file senders=senders.yaml
echo "$token"; unset token
```

This needs the intake reachable over HTTPS, as [sign-in and teams](../install/eks.md#4-sign-in-and-teams) sets up. Store the token as a masked CI variable, `TIDEMARK_TERRAFORM_TOKEN`, and add this after `terraform apply plan.tfplan` in GitLab CI:

```bash
terraform show -json plan.tfplan | curl --fail --silent --show-error \
  -H "Authorization: Bearer $TIDEMARK_TERRAFORM_TOKEN" -H 'Content-Type: application/json' \
  --data-binary @- --url-query "workspace=$(terraform workspace show)" \
  --url-query "aws_account=$AWS_ACCOUNT_ID" --url-query "commit=$CI_COMMIT_SHA" \
  --url-query "pipeline_url=$CI_PIPELINE_URL" --url-query "user=$GITLAB_USER_LOGIN" \
  https://intake.tidemark.example.com/v1/terraform/applies
```

`--url-query` needs curl 7.87 or later and encodes each value into the query string, while the plan is the body. Tidemark reads only each resource's address and actions from the plan, never attribute values, variables or outputs. Every value is optional: `aws_account` lets teams that cover that account see the apply, which otherwise only users who see everything do, and `pipeline_url` joins the apply to its GitLab pipeline. A plan that was never applied changed nothing, so don't send one.

Check it: the request answers 202 with `"accepted": 1`, and the apply shows on the Changes screen with the pipeline that ran it.
