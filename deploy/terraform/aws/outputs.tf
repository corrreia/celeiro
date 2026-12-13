output "url" {
  description = "The load balancer: point your Workers' hostnames here (CNAME)."
  value       = module.celeiro.url
}

output "bucket" {
  description = "CELEIRO_BUCKET for celeiro deploy (with AWS_REGION and your own credentials)."
  value       = module.celeiro.bucket
}

output "kms" {
  description = "CELEIRO_KMS for celeiro secret put."
  value       = module.celeiro.kms
}
