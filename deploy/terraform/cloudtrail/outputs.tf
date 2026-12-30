output "queue_url" {
  description = "Pass to the server as --cloudtrail-queue-url."
  value       = aws_sqs_queue.events.id
}

output "dead_letter_queue_url" {
  description = "Messages Tidemark could not read or store land here after 5 tries."
  value       = aws_sqs_queue.dead_letter.id
}

output "event_bus_arn" {
  description = "The home region's default bus, for the forward module in other regions."
  value       = "arn:aws:events:${data.aws_region.home.region}:${data.aws_caller_identity.current.account_id}:event-bus/default"
}

output "reader_policy_json" {
  description = "The only permissions the Tidemark server needs: receive and delete on this queue."
  value       = data.aws_iam_policy_document.reader.json
}

output "backfill_policy_json" {
  description = "Add to the server's permissions to use --cloudtrail-backfill-regions: cloudtrail:LookupEvents, which only reads."
  value       = data.aws_iam_policy_document.backfill.json
}
