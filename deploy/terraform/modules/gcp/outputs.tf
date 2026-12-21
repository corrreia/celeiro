output "address" {
  description = "The load balancer's address: point your Workers' hostnames here (A record). Null without one."
  value       = one(google_compute_global_address.this[*].address)
}

output "bucket" {
  description = "CELEIRO_BUCKET for celeirod deploy (with your own gcloud credentials)."
  value       = "gs://${local.bucket}"
}

output "kms" {
  description = "CELEIRO_KMS for celeirod secret put."
  value       = "gcp-kms://${local.key}"
}

output "instance_group" {
  description = "For your own backend service: named port http (8080), health check ready_health_check."
  value       = google_compute_region_instance_group_manager.node.instance_group
}

output "ready_health_check" {
  description = "/readyz on 8081, for your own backend service."
  value       = google_compute_health_check.ready.id
}

output "service_account" {
  description = "The nodes' service account, for your own IAM bindings."
  value       = { email = google_service_account.node.email, member = google_service_account.node.member }
}

output "network_tag" {
  description = "Every node has it: use it in your firewall rules."
  value       = var.name
}

output "backend_service" {
  value = one(google_compute_backend_service.router[*].id)
}

output "setup_url" {
  description = "With dashboard_host or api_host: open it once the hostname reaches the cluster, to choose the first admin's email and password. It works once. `terraform output -raw setup_url`."
  value       = module.bootstrap.setup_url
  sensitive   = true
}
