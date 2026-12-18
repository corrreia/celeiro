# celeiro on Google Cloud, in a network and subnetwork you already have: a
# regional managed instance group of Debian 13 VMs without public
# addresses, a Cloud Storage bucket and a Cloud KMS key reached through the
# VMs' service account (metadata server), and optionally a global external
# Application Load Balancer. ../../gcp calls it with a network of its own.
#
# Debian's GCE images have no cloud-init: the setup runs as the startup
# script, at every boot.

terraform {
  required_version = ">= 1.9"
  required_providers {
    google = { source = "hashicorp/google", version = "~> 7.0" }
  }
}

locals {
  region = coalesce(var.region, data.google_client_config.this.region)
  lb     = var.load_balancer != "none"
  https  = local.lb && length(var.domains) > 0
  tags   = concat([var.name], var.network_tags)
  bucket = var.create_bucket ? google_storage_bucket.this[0].name : var.bucket_name
  key    = var.kms_key_id != null ? var.kms_key_id : google_kms_crypto_key.this[0].id
  # Google's load balancers and health checks connect from these.
  google_lb = ["35.191.0.0/16", "130.211.0.0/22"]
}

data "google_client_config" "this" {}

# --- Firewall ----------------------------------------------------------------

resource "google_compute_firewall" "cluster" {
  name        = "${var.name}-cluster"
  network     = var.network
  source_tags = [var.name]
  target_tags = [var.name]
  allow {
    protocol = "tcp"
    ports    = ["7400-7401"]
  }
}

# Google's balancers and the autohealing health check, whoever's they are.
resource "google_compute_firewall" "lb" {
  name          = "${var.name}-lb"
  network       = var.network
  source_ranges = local.google_lb
  target_tags   = [var.name]
  allow {
    protocol = "tcp"
    ports    = ["8080", "8081"]
  }
}

resource "google_compute_firewall" "cidrs" {
  for_each = {
    for k, v in { router = [var.router_cidrs, "8080"], ops = [var.ops_cidrs, "8081"], ssh = [var.ssh_cidrs, "22"] } :
    k => v if length(v[0]) > 0
  }
  name          = "${var.name}-${each.key}"
  network       = var.network
  source_ranges = each.value[0]
  target_tags   = [var.name]
  allow {
    protocol = "tcp"
    ports    = [each.value[1]]
  }
}

# --- Bucket and key ------------------------------------------------------

resource "google_storage_bucket" "this" {
  count                       = var.create_bucket ? 1 : 0
  name                        = var.bucket_name
  location                    = local.region
  uniform_bucket_level_access = true
  public_access_prevention    = "enforced"
  labels                      = var.labels
}

# Key rings cannot be deleted: destroy leaves this one (and its disabled
# key) behind, and a new apply with the same name fails. Change var.name,
# or bring your own key (kms_key_id).
resource "google_kms_key_ring" "this" {
  count    = var.kms_key_id == null ? 1 : 0
  name     = var.name
  location = local.region
}

resource "google_kms_crypto_key" "this" {
  count    = var.kms_key_id == null ? 1 : 0
  name     = "secrets"
  key_ring = google_kms_key_ring.this[0].id
  labels   = var.labels
}

# --- Identity ------------------------------------------------------------

resource "google_service_account" "node" {
  account_id   = "${var.name}-node"
  display_name = "celeiro nodes"
}

resource "google_storage_bucket_iam_member" "node" {
  bucket = local.bucket
  role   = "roles/storage.objectUser"
  member = google_service_account.node.member
}

resource "google_kms_crypto_key_iam_member" "node" {
  crypto_key_id = local.key
  role          = "roles/cloudkms.cryptoKeyEncrypterDecrypter"
  member        = google_service_account.node.member
}

# --- Nodes ---------------------------------------------------------------

# The dashboard and the API, installed by the first node, and the first admin's link.
module "bootstrap" {
  source         = "../bootstrap"
  dashboard_host = var.dashboard_host
  api_host       = var.api_host
}

module "setup" {
  source        = "../cloud-init"
  github_mirror = var.github_mirror
  env = merge({
    CELEIRO_BUCKET          = "gs://${local.bucket}"
    CELEIRO_KMS             = "gcp-kms://${local.key}"
    CELEIRO_TRUSTED_PROXIES = join(",", local.google_lb)
    # Long enough for a load balancer's health check to see 503.
    CELEIRO_DRAIN_SECONDS = "15"
  }, module.bootstrap.env, var.env)
  files    = var.extra_files
  packages = var.extra_packages
}

resource "google_compute_instance_template" "node" {
  name_prefix  = "${var.name}-"
  machine_type = var.machine_type
  region       = local.region
  tags         = local.tags
  labels       = var.labels

  disk {
    source_image = coalesce(var.image, var.arch == "arm64" ? "debian-cloud/debian-13-arm64" : "debian-cloud/debian-13")
    disk_size_gb = var.disk_gb
    disk_type    = var.disk_type
    boot         = true
    labels       = var.labels
  }
  network_interface {
    subnetwork = var.subnetwork
  }
  metadata = {
    startup-script = module.setup.script
    enable-oslogin = "TRUE"
  }
  service_account {
    email  = google_service_account.node.email
    scopes = ["cloud-platform"]
  }
  shielded_instance_config {
    enable_secure_boot = true
  }
  lifecycle {
    create_before_destroy = true
  }
}

# Liveness only: /readyz answers 503 while draining, and must not get a VM
# recreated.
resource "google_compute_health_check" "live" {
  name                = "${var.name}-live"
  check_interval_sec  = 10
  timeout_sec         = 5
  unhealthy_threshold = 6
  http_health_check {
    port         = 8081
    request_path = "/livez"
  }
}

resource "google_compute_health_check" "ready" {
  name                = "${var.name}-ready"
  check_interval_sec  = 5
  timeout_sec         = 2
  healthy_threshold   = 2
  unhealthy_threshold = 2
  http_health_check {
    port         = 8081
    request_path = "/readyz"
  }
}

resource "google_compute_region_instance_group_manager" "node" {
  name               = var.name
  region             = local.region
  base_instance_name = var.name
  target_size        = var.node_count
  version {
    instance_template = google_compute_instance_template.node.id
  }
  named_port {
    name = "http"
    port = 8080
  }
  auto_healing_policies {
    health_check      = google_compute_health_check.live.id
    initial_delay_sec = 300
  }
  # A new template brings up one VM per zone before removing as many old
  # ones (a regional group surges by zones); each hands its Durable Objects
  # over as it stops.
  update_policy {
    type                  = "PROACTIVE"
    minimal_action        = "REPLACE"
    max_surge_fixed       = 3 # one per zone, the minimum for a regional group
    max_unavailable_fixed = 0
    replacement_method    = "SUBSTITUTE"
  }
}

# --- Load balancer -------------------------------------------------------

resource "google_compute_backend_service" "router" {
  count                           = local.lb ? 1 : 0
  name                            = var.name
  protocol                        = "HTTP"
  port_name                       = "http"
  load_balancing_scheme           = "EXTERNAL_MANAGED"
  timeout_sec                     = 3600 # WebSockets
  health_checks                   = [google_compute_health_check.ready.id]
  connection_draining_timeout_sec = 15
  backend {
    group = google_compute_region_instance_group_manager.node.instance_group
  }
}

resource "google_compute_url_map" "this" {
  count           = local.lb ? 1 : 0
  name            = var.name
  default_service = google_compute_backend_service.router[0].id
}

resource "google_compute_global_address" "this" {
  count  = local.lb ? 1 : 0
  name   = var.name
  labels = var.labels
}

resource "google_compute_target_http_proxy" "this" {
  count   = local.lb ? 1 : 0
  name    = var.name
  url_map = google_compute_url_map.this[0].id
}

resource "google_compute_global_forwarding_rule" "http" {
  count                 = local.lb ? 1 : 0
  name                  = "${var.name}-http"
  target                = google_compute_target_http_proxy.this[0].id
  ip_address            = google_compute_global_address.this[0].address
  port_range            = "80"
  load_balancing_scheme = "EXTERNAL_MANAGED"
  labels                = var.labels
}

resource "google_compute_managed_ssl_certificate" "this" {
  count = local.https ? 1 : 0
  name  = var.name
  managed {
    domains = var.domains
  }
}

resource "google_compute_target_https_proxy" "this" {
  count            = local.https ? 1 : 0
  name             = var.name
  url_map          = google_compute_url_map.this[0].id
  ssl_certificates = [google_compute_managed_ssl_certificate.this[0].id]
}

resource "google_compute_global_forwarding_rule" "https" {
  count                 = local.https ? 1 : 0
  name                  = "${var.name}-https"
  target                = google_compute_target_https_proxy.this[0].id
  ip_address            = google_compute_global_address.this[0].address
  port_range            = "443"
  load_balancing_scheme = "EXTERNAL_MANAGED"
  labels                = var.labels
}
