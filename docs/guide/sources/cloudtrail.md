# AWS CloudTrail

The server reads AWS write calls from an SQS queue that an EventBridge rule fills. The account needs a CloudTrail trail that is logging, because EventBridge only sees API calls while one is. Copy `deploy/terraform/cloudtrail/example` from the checkout, shown below, set the home region to the cluster's region, add a `forward` module for every other region you use (include us-east-1, where IAM calls arrive), and apply it:

```hcl
{{#include ../../../deploy/terraform/cloudtrail/example/main.tf}}
```


```bash
terraform init && terraform apply
aws iam create-policy --policy-name tidemark-cloudtrail \
  --policy-document "$(terraform output -raw reader_policy_json)"
eksctl create iamserviceaccount --cluster prod-eu-1 --namespace tidemark --name tidemark \
  --role-name tidemark-server --role-only --approve \
  --attach-policy-arn arn:aws:iam::111122223333:policy/tidemark-cloudtrail
```

The policy allows receive and delete on that queue and nothing else. The server takes its region from the pod, which IRSA sets to the cluster's region, so keep the queue there. Give the server the queue and the role:

```bash
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set cloudtrail.queueUrl="$(terraform output -raw queue_url)" \
  --set serviceAccount.annotations."eks\.amazonaws\.com/role-arn"=arn:aws:iam::111122223333:role/tidemark-server
```

To load the last 90 days of history at startup as well, add `cloudtrail:LookupEvents` from the module's `backfill_policy_json` output to the role, and set `cloudtrail.backfillRegions={eu-west-1,us-east-1}`.

Check it: tag any resource, such as `aws s3api put-bucket-tagging`, and the call shows up on the Changes screen within a minute with your ARN as the actor. The Sources screen lists the account.
