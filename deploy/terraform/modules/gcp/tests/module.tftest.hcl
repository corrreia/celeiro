# terraform test: plans the module against a mocked Google Cloud, no account needed.

mock_provider "google" {
  mock_data "google_client_config" {
    defaults = { region = "europe-west1", project = "corp" }
  }
}

variables {
  network     = "projects/corp/global/networks/shared"
  subnetwork  = "projects/corp/regions/europe-west1/subnetworks/apps"
  bucket_name = "corp-celeiro"
}

run "public_by_default" {
  command = plan
  assert {
    condition     = length(google_compute_backend_service.router) == 1 && length(google_compute_global_forwarding_rule.https) == 0
    error_message = "a public balancer, HTTP only"
  }
  assert {
    condition     = length(google_storage_bucket.this) == 1 && google_storage_bucket.this[0].location == "europe-west1" && length(google_kms_crypto_key.this) == 1
    error_message = "a bucket and a key of its own, in the provider's region"
  }
  assert {
    condition     = keys(google_compute_firewall.cidrs) == ["ssh"]
    error_message = "only IAP's SSH besides Google's balancers"
  }
}

run "own_balancer_bucket_and_key" {
  command = plan
  variables {
    load_balancer = "none"
    create_bucket = false
    kms_key_id    = "projects/corp/locations/europe-west1/keyRings/platform/cryptoKeys/celeiro"
    router_cidrs  = ["10.0.0.0/8"]
    ssh_cidrs     = []
    network_tags  = ["corp-egress"]
    labels        = { costcenter = "42" }
  }
  assert {
    condition     = length(google_compute_backend_service.router) == 0 && length(google_compute_global_address.this) == 0 && output.address == null
    error_message = "no balancer"
  }
  assert {
    condition     = length(google_storage_bucket.this) == 0 && length(google_kms_key_ring.this) == 0
    error_message = "the existing bucket and key, untouched"
  }
  assert {
    condition     = google_storage_bucket_iam_member.node.bucket == "corp-celeiro" && google_kms_crypto_key_iam_member.node.crypto_key_id == var.kms_key_id && output.kms == "gcp-kms://${var.kms_key_id}"
    error_message = "the nodes reach the existing bucket and key"
  }
  assert {
    condition     = keys(google_compute_firewall.cidrs) == ["router"] && contains(google_compute_instance_template.node.tags, "corp-egress")
    error_message = "your network reaches the router; your tags"
  }
}

run "https" {
  command = plan
  variables {
    domains = ["workers.example.com"]
  }
  assert {
    condition     = length(google_compute_global_forwarding_rule.https) == 1
    error_message = "HTTPS with a managed certificate"
  }
}
