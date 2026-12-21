output "url" {
  description = "The load balancer: point your Workers' hostnames here (CNAME). Null without one."
  value       = local.lb ? "${local.https ? "https" : "http"}://${aws_lb.this[0].dns_name}" : null
}

output "bucket" {
  description = "CELEIRO_BUCKET for celeirod deploy (with AWS_REGION and your own credentials)."
  value       = "s3://${local.bucket}"
}

output "kms" {
  description = "CELEIRO_KMS for celeirod secret put."
  value       = local.kms
}

output "kms_key_arn" {
  value = local.kms_arn
}

output "autoscaling_group_name" {
  value = aws_autoscaling_group.node.name
}

output "role" {
  description = "The nodes' IAM role, for your own policies."
  value       = { name = aws_iam_role.node.name, arn = aws_iam_role.node.arn }
}

output "security_group_id" {
  description = "On every node: add rules of your own, or use it as a source."
  value       = aws_security_group.node.id
}

output "load_balancer" {
  description = "arn, dns_name and zone_id (for a Route 53 alias); null without one."
  value       = local.lb ? { arn = aws_lb.this[0].arn, dns_name = aws_lb.this[0].dns_name, zone_id = aws_lb.this[0].zone_id } : null
}

output "lb_security_group_id" {
  value = one(aws_security_group.lb[*].id)
}

output "target_group_arn" {
  value = one(aws_lb_target_group.router[*].arn)
}

output "setup_url" {
  description = "With dashboard_host or api_host: open it once the hostname reaches the cluster, to choose the first admin's email and password. It works once. `terraform output -raw setup_url`."
  value       = module.bootstrap.setup_url
  sensitive   = true
}
