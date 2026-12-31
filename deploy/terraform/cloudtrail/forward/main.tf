# One region's write calls, forwarded to the home region's default bus.
# Use one instance per region other than the home region, with a provider
# for that region. IAM's global calls arrive in us-east-1, so forward it
# unless it is the home region.

data "aws_region" "this" {}

locals {
  region = data.aws_region.this.region
}

check "not_the_home_region" {
  assert {
    condition     = split(":", var.event_bus_arn)[3] != local.region
    error_message = "Don't forward the home region to itself; its own rule already sends write calls to the queue."
  }
}

data "aws_caller_identity" "current" {}

# EventBridge may take the role only for this rule in this account, so
# another account's rule can't use it to put events on the home bus.
data "aws_iam_policy_document" "assume" {
  statement {
    actions = ["sts:AssumeRole"]
    principals {
      type        = "Service"
      identifiers = ["events.amazonaws.com"]
    }
    condition {
      test     = "StringEquals"
      variable = "aws:SourceAccount"
      values   = [data.aws_caller_identity.current.account_id]
    }
    condition {
      test     = "ArnEquals"
      variable = "aws:SourceArn"
      values   = [aws_cloudwatch_event_rule.write_calls.arn]
    }
  }
}

data "aws_iam_policy_document" "put_events" {
  statement {
    actions   = ["events:PutEvents"]
    resources = [var.event_bus_arn]
  }
}

# Role names are global, so each region's role carries its region.
resource "aws_iam_role" "forward" {
  name               = "${var.name}-forward-${local.region}"
  assume_role_policy = data.aws_iam_policy_document.assume.json
  tags               = var.tags
}

resource "aws_iam_role_policy" "forward" {
  name   = "put-events-home"
  role   = aws_iam_role.forward.id
  policy = data.aws_iam_policy_document.put_events.json
}

resource "aws_cloudwatch_event_rule" "write_calls" {
  name        = "${var.name}-forward"
  description = "Forwards CloudTrail write calls to Tidemark's home region"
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

resource "aws_cloudwatch_event_target" "home" {
  rule     = aws_cloudwatch_event_rule.write_calls.name
  arn      = var.event_bus_arn
  role_arn = aws_iam_role.forward.arn
}
