output "url" {
  description = "The load balancer: point your Workers' hostnames here (CNAME)."
  value       = module.celeiro.url
}

output "bucket" {
  description = "CELEIRO_BUCKET for celeirod deploy (with AWS_REGION and your own credentials)."
  value       = module.celeiro.bucket
}

output "kms" {
  description = "CELEIRO_KMS for celeirod secret put."
  value       = module.celeiro.kms
}

output "setup_url" {
  description = "With dashboard_host or api_host: open it once the hostname reaches the cluster, to choose the first admin's email and password. It works once. `terraform output -raw setup_url`."
  value       = module.celeiro.setup_url
  sensitive   = true
}
