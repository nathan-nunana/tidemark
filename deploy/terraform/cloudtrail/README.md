# CloudTrail queue for Tidemark

Sets up what the Tidemark server needs to read AWS write calls in one account:

- an SQS queue, encrypted with SSE-SQS, with a dead-letter queue after 5 failed tries, both refusing any request made without TLS;
- an EventBridge rule that sends write calls (failed calls left out) to the queue, matching only events with an `aws.` source so custom events can't pose as API calls;
- for every other region you choose, a rule that forwards that region's write calls to the queue's region, through a role EventBridge may take only for that rule in this account.

The dead-letter queue keeps what the server couldn't store, unredacted, for 14 days. Anyone in the account allowed `sqs:ReceiveMessage` on it can read those calls' parameters, so keep that permission as narrow as on the trail itself.

EventBridge only sees API calls while a CloudTrail trail is logging, so the account needs a trail. IAM, STS and CloudFront calls arrive in us-east-1. Make us-east-1 the home region, or forward it.

## Use

See [`example/main.tf`](example/main.tf): the home module goes in one region, plus one `forward` module per other region, each with a provider for that region.

Then give the server the queue and credentials that allow only `reader_policy_json`:

```sh
tidemark --cloudtrail-queue-url "$(terraform output -raw queue_url)"
```

The server uses the default AWS credential chain: environment variables, a profile, or an instance or pod role. It receives messages and deletes the ones it has handled, and touches nothing else in AWS.

## History from before the queue

The queue starts empty, so the server can load the last 90 days from CloudTrail's event history at startup:

```sh
tidemark --cloudtrail-queue-url "$(terraform output -raw queue_url)" \
  --cloudtrail-backfill-regions eu-west-1,us-east-1
```

This needs `backfill_policy_json` as well (`cloudtrail:LookupEvents`). Each region is loaded once, at 2 requests per second, and a later start only fetches what came since. `--cloudtrail-backfill-days` limits the first load.
