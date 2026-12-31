# The home region: the queue Tidemark reads, its dead-letter queue, and the
# rule that sends write calls to it. Write calls from other regions reach
# this region's default bus through the forward module, and match the same
# rule here.
#
# EventBridge only sees API calls while a CloudTrail trail is logging.

# Nobody, Tidemark included, may use either queue without TLS.
data "aws_iam_policy_document" "tls_only" {
  for_each = {
    events      = aws_sqs_queue.events.arn
    dead_letter = aws_sqs_queue.dead_letter.arn
  }
  statement {
    sid       = "DenyWithoutTLS"
    effect    = "Deny"
    actions   = ["sqs:*"]
    resources = [each.value]
    principals {
      type        = "*"
      identifiers = ["*"]
    }
    condition {
      test     = "Bool"
      variable = "aws:SecureTransport"
      values   = ["false"]
    }
  }
}

data "aws_iam_policy_document" "queue" {
  source_policy_documents = [data.aws_iam_policy_document.tls_only["events"].json]
  statement {
    sid       = "EventBridgeSendsWriteCalls"
    actions   = ["sqs:SendMessage"]
    resources = [aws_sqs_queue.events.arn]
    principals {
      type        = "Service"
      identifiers = ["events.amazonaws.com"]
    }
    condition {
      test     = "ArnEquals"
      variable = "aws:SourceArn"
      values   = [aws_cloudwatch_event_rule.write_calls.arn]
    }
  }
}

data "aws_iam_policy_document" "reader" {
  statement {
    sid       = "TidemarkReadsItsQueue"
    actions   = ["sqs:ReceiveMessage", "sqs:DeleteMessage"]
    resources = [aws_sqs_queue.events.arn]
  }
}

# Optional: only for --cloudtrail-backfill-regions. LookupEvents is read-only
# and can't be limited to one resource.
data "aws_iam_policy_document" "backfill" {
  statement {
    sid       = "TidemarkReadsEventHistory"
    actions   = ["cloudtrail:LookupEvents"]
    resources = ["*"]
  }
}

data "aws_region" "home" {}

data "aws_caller_identity" "current" {}

resource "aws_sqs_queue" "dead_letter" {
  name                      = "${var.name}-dead-letter"
  message_retention_seconds = 1209600
  sqs_managed_sse_enabled   = true
  tags                      = var.tags
}

resource "aws_sqs_queue" "events" {
  name = var.name
  # Four days covers a long weekend with Tidemark down.
  message_retention_seconds  = 345600
  receive_wait_time_seconds  = 20
  visibility_timeout_seconds = 60
  sqs_managed_sse_enabled    = true
  redrive_policy = jsonencode({
    deadLetterTargetArn = aws_sqs_queue.dead_letter.arn
    maxReceiveCount     = 5
  })
  tags = var.tags
}

resource "aws_sqs_queue_policy" "events" {
  queue_url = aws_sqs_queue.events.id
  policy    = data.aws_iam_policy_document.queue.json
}

resource "aws_sqs_queue_policy" "dead_letter" {
  queue_url = aws_sqs_queue.dead_letter.id
  policy    = data.aws_iam_policy_document.tls_only["dead_letter"].json
}

# A rule in the ENABLED state matches write management events only, so read
# calls never reach the queue. Failed calls are dropped here too.
resource "aws_cloudwatch_event_rule" "write_calls" {
  name        = var.name
  description = "CloudTrail write calls for Tidemark"
  event_pattern = jsonencode({
    # Only AWS sends an "aws." source; a custom event can copy the detail-type.
    source        = [{ prefix = "aws." }]
    "detail-type" = ["AWS API Call via CloudTrail"]
    detail = {
      errorCode = [{ exists = false }]
    }
  })
  tags = var.tags
}

resource "aws_cloudwatch_event_target" "queue" {
  rule = aws_cloudwatch_event_rule.write_calls.name
  arn  = aws_sqs_queue.events.arn
}
