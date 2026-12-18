# celeiro on Google Cloud from nothing: a network and subnetwork with
# Private Google Access, Cloud NAT for egress, and ../modules/gcp in them.
# In a network you already have, call ../modules/gcp yourself (README.md).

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

module "celeiro" {
  source         = "../modules/gcp"
  name           = var.name
  network        = google_compute_network.this.id
  subnetwork     = google_compute_subnetwork.this.id
  region         = var.region
  bucket_name    = var.bucket_name
  node_count     = var.node_count
  machine_type   = var.machine_type
  arch           = var.arch
  disk_gb        = var.disk_gb
  domains        = var.domains
  ssh_cidrs      = var.ssh_cidrs
  ops_cidrs      = var.ops_cidrs
  github_mirror  = var.github_mirror
  env            = var.env
  dashboard_host = var.dashboard_host
  api_host       = var.api_host

  depends_on = [google_compute_router_nat.this]
}
