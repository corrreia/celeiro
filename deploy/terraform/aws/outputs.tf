output "url" {
  description = "The load balancer: point your Workers' hostnames here (CNAME)."
  value       = "${var.certificate_arn == null ? "http" : "https"}://${aws_lb.this.dns_name}"
}

output "bucket" {
  description = "CELEIRO_BUCKET for celeiro deploy (with AWS_REGION and your own credentials)."
  value       = "s3://${aws_s3_bucket.this.bucket}"
}

output "kms" {
  description = "CELEIRO_KMS for celeiro secret put."
  value       = "aws-kms://${var.region}/${aws_kms_key.this.key_id}"
}
