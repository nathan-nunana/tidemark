# Slice 5a: CloudTrail from an SQS queue

Done when a security group edit appears within about 5 minutes, with the
role that made it. 5b adds the `LookupEvents` backfill.

## Decisions

- **The server reads the queue** when started with `--cloudtrail-queue-url`.
  It long-polls SQS (20 s wait, 10 messages) with the default AWS credential
  chain. Nothing in AWS needs a route to the server.
- **Messages are EventBridge events** with detail-type "AWS API Call via
  CloudTrail". Their `detail` holds the CloudTrail record.
- **What becomes a change:** an `AwsApiCall` that isn't read-only and has no
  `errorCode`. Anything else is read and deleted without a change.
- **Kind by service:**
  - Iam: IAM, IAM Identity Center, Organizations, KMS.
  - Network: EC2 network calls (security groups, VPCs, subnets, routes, NACLs,
    gateways, endpoints, addresses), ELB, Route 53, WAF, Network Firewall.
  - Secret: Secrets Manager. Request parameters are never stored, so no value
    can leak.
  - Config: RDS parameter groups, SSM, AppConfig, and Lambda configuration.
  - Scale: Auto Scaling capacity calls.
  - Deploy: ECS service updates, Lambda code and ECR image pushes.
  - Infra: everything else.

  Risk comes from the kind, using the same table as Kubernetes, which moves
  to core as `Kind::risk()`.
- **Actor** is `userIdentity.arn`. For an assumed role that's
  `arn:aws:sts::<account>:assumed-role/<role>/<session>`, which names the role
  and the session. A service with no ARN uses `invokedBy`. If neither is
  present, the actor is `unknown`.
- **Target:**
  - account: `recipientAccountId`;
  - region: `awsRegion`;
  - resource type: the service prefix;
  - name: the first of a short list of identifying request keys (group ID,
    role name and so on). No other request field is kept.
- **No diff in 5a.** Request parameters can hold user data, environment
  variables or policy text. A per-call allowlist can come later.
- **`raw_ref`** is `cloudtrail:<account>/<region>/<eventID>`. The link is the
  event in the CloudTrail console.
- **Deleting messages:** delete after storing, and also delete ignored ones. A
  message that can't be parsed, or that the store refuses, stays on the queue.
  The queue's redrive policy moves it to a dead-letter queue after 5 tries. A
  database error leaves the message on the queue so it is retried.
- **Terraform module** at `deploy/terraform/cloudtrail`, for one account and
  many regions:
  - The home region gets the queue (SSE-SQS), a dead-letter queue, and an
    EventBridge rule for write calls with the queue as its target.
  - Each other region gets a rule that forwards write calls to the home
    region's default bus, using a role. These are set up as a `forward`
    submodule per provider alias.
  - The module outputs the reader's IAM policy: receive and delete on that one
    queue.
  - It needs an existing CloudTrail trail. IAM events arrive in us-east-1, so
    that region must be the home region or forward to it.

## Tasks

1. Core: `Kind::risk()`, used by the agent.
2. Server: `cloudtrail.rs`, the collector, with tests against recorded events.
3. Server: `cloudtrail_source.rs`, the SQS loop with the delete decision
   tested, plus flags.
4. Terraform module, example and `just` recipe; CI runs `terraform validate`.
5. Docs: design doc, CHANGELOG, roadmap.
