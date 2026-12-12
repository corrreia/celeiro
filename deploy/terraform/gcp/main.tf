# celeiro on Google Cloud: a regional managed instance group of Debian 13
# VMs without public addresses (Cloud NAT for egress), behind a global
# external Application Load Balancer, with a Cloud Storage bucket and a Cloud
# KMS key reached through the VMs' service account (metadata server).
#
# Debian's GCE images have no cloud-init: the setup runs as the startup
# script, at every boot.

locals {
  release_url = coalesce(var.release_url, "https://github.com/corrreia/celeiro/releases/download/v${var.celeiro_version}")
  # Google's load balancers and health checks connect from these.
  google_lb = ["35.191.0.0/16", "130.211.0.0/22"]
}

# --- Network -------------------------------------------------------------

resource "google_compute_network" "this" {
  name                    = var.name
  auto_create_subnetworks = false
}

resource "google_compute_subnetwork" "this" {
  name                     = var.name
  network                  = google_compute_network.this.id
  ip_cidr_range            = var.subnet_cidr
  private_ip_google_access = true
}

resource "google_compute_router" "this" {
  name    = var.name
  network = google_compute_network.this.id
}

resource "google_compute_router_nat" "this" {
  name                               = var.name
  router                             = google_compute_router.this.name
  nat_ip_allocate_option             = "AUTO_ONLY"
  source_subnetwork_ip_ranges_to_nat = "ALL_SUBNETWORKS_ALL_IP_RANGES"
}

resource "google_compute_firewall" "cluster" {
  name        = "${var.name}-cluster"
  network     = google_compute_network.this.id
  source_tags = [var.name]
  target_tags = [var.name]
  allow {
    protocol = "tcp"
    ports    = ["7400-7401"]
  }
}

resource "google_compute_firewall" "lb" {
  name          = "${var.name}-lb"
  network       = google_compute_network.this.id
  source_ranges = local.google_lb
  target_tags   = [var.name]
  allow {
    protocol = "tcp"
    ports    = ["8080", "8081"]
  }
}

resource "google_compute_firewall" "ops" {
  count         = length(var.ops_cidrs) == 0 ? 0 : 1
  name          = "${var.name}-ops"
  network       = google_compute_network.this.id
  source_ranges = var.ops_cidrs
  target_tags   = [var.name]
  allow {
    protocol = "tcp"
    ports    = ["8081"]
  }
}

resource "google_compute_firewall" "ssh" {
  count         = length(var.ssh_cidrs) == 0 ? 0 : 1
  name          = "${var.name}-ssh"
  network       = google_compute_network.this.id
  source_ranges = var.ssh_cidrs
  target_tags   = [var.name]
  allow {
    protocol = "tcp"
    ports    = ["22"]
  }
}

# --- Bucket and key ------------------------------------------------------

resource "google_storage_bucket" "this" {
  name                        = var.bucket_name
  location                    = var.region
  uniform_bucket_level_access = true
  public_access_prevention    = "enforced"
}

# Key rings cannot be deleted: destroy leaves this one (and its disabled
# key) behind, and a new apply with the same name fails. Change var.name.
resource "google_kms_key_ring" "this" {
  name     = var.name
  location = var.region
}

resource "google_kms_crypto_key" "this" {
  name     = "secrets"
  key_ring = google_kms_key_ring.this.id
}

# --- Identity ------------------------------------------------------------

resource "google_service_account" "node" {
  account_id   = "${var.name}-node"
  display_name = "celeiro nodes"
}

resource "google_storage_bucket_iam_member" "node" {
  bucket = google_storage_bucket.this.name
  role   = "roles/storage.objectUser"
  member = google_service_account.node.member
}

resource "google_kms_crypto_key_iam_member" "node" {
  crypto_key_id = google_kms_crypto_key.this.id
  role          = "roles/cloudkms.cryptoKeyEncrypterDecrypter"
  member        = google_service_account.node.member
}

# --- Nodes ---------------------------------------------------------------

module "setup" {
  source      = "../modules/cloud-init"
  release_url = local.release_url
  env = merge({
    CELEIRO_BUCKET          = "gs://${google_storage_bucket.this.name}"
    CELEIRO_KMS             = "gcp-kms://${google_kms_crypto_key.this.id}"
    CELEIRO_TRUSTED_PROXIES = join(",", local.google_lb)
    # Long enough for the load balancer's health check to see 503.
    CELEIRO_DRAIN_SECONDS = "15"
  }, var.env)
}

resource "google_compute_instance_template" "node" {
  name_prefix  = "${var.name}-"
  machine_type = var.machine_type
  tags         = [var.name]

  disk {
    source_image = var.arch == "arm64" ? "debian-cloud/debian-13-arm64" : "debian-cloud/debian-13"
    disk_size_gb = var.disk_gb
    disk_type    = "pd-balanced"
    boot         = true
  }
  network_interface {
    subnetwork = google_compute_subnetwork.this.id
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

# Liveness only: /readyz answers 503 until the first deploy and while
# draining, and must not get a VM recreated.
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
  name            = var.name
  default_service = google_compute_backend_service.router.id
}

resource "google_compute_global_address" "this" {
  name = var.name
}

resource "google_compute_target_http_proxy" "this" {
  name    = var.name
  url_map = google_compute_url_map.this.id
}

resource "google_compute_global_forwarding_rule" "http" {
  name                  = "${var.name}-http"
  target                = google_compute_target_http_proxy.this.id
  ip_address            = google_compute_global_address.this.address
  port_range            = "80"
  load_balancing_scheme = "EXTERNAL_MANAGED"
}

resource "google_compute_managed_ssl_certificate" "this" {
  count = length(var.domains) == 0 ? 0 : 1
  name  = var.name
  managed {
    domains = var.domains
  }
}

resource "google_compute_target_https_proxy" "this" {
  count            = length(var.domains) == 0 ? 0 : 1
  name             = var.name
  url_map          = google_compute_url_map.this.id
  ssl_certificates = [google_compute_managed_ssl_certificate.this[0].id]
}

resource "google_compute_global_forwarding_rule" "https" {
  count                 = length(var.domains) == 0 ? 0 : 1
  name                  = "${var.name}-https"
  target                = google_compute_target_https_proxy.this[0].id
  ip_address            = google_compute_global_address.this.address
  port_range            = "443"
  load_balancing_scheme = "EXTERNAL_MANAGED"
}
