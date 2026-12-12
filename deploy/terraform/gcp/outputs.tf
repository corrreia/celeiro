output "address" {
  description = "The load balancer's address: point your Workers' hostnames here (A record)."
  value       = google_compute_global_address.this.address
}

output "bucket" {
  description = "CELEIRO_BUCKET for celeiro deploy (with your own gcloud credentials)."
  value       = "gs://${google_storage_bucket.this.name}"
}

output "kms" {
  description = "CELEIRO_KMS for celeiro secret put."
  value       = "gcp-kms://${google_kms_crypto_key.this.id}"
}
