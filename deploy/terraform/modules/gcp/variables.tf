variable "name" {
  description = "Prefix of every resource's name, and the nodes' network tag."
  type        = string
  default     = "celeiro"
}

variable "network" {
  description = "The VPC network's id or self link."
  type        = string
}

variable "subnetwork" {
  description = "The nodes' subnetwork, in the region. The nodes get no public address: their egress (Cloud NAT) and Private Google Access are yours."
  type        = string
}

variable "region" {
  description = "Default: the provider's."
  type        = string
  default     = null
}

variable "labels" {
  type    = map(string)
  default = {}
}

# --- Nodes ----------------------------------------------------------------

variable "node_count" {
  type    = number
  default = 3
}

variable "machine_type" {
  description = "t2a-* machines are arm64; set arch to match."
  type        = string
  default     = "e2-medium"
}

variable "arch" {
  type    = string
  default = "amd64"
  validation {
    condition     = contains(["amd64", "arm64"], var.arch)
    error_message = "arch is amd64 or arm64."
  }
}

variable "image" {
  description = "Your own Debian 13 image. Default: Debian's."
  type        = string
  default     = null
}

variable "disk_gb" {
  type    = number
  default = 20
}

variable "disk_type" {
  type    = string
  default = "pd-balanced"
}

variable "network_tags" {
  description = "More network tags for the nodes, for your firewall rules."
  type        = list(string)
  default     = []
}

variable "celeiro_version" {
  description = "A release tag without the v, e.g. 0.5.1."
  type        = string
  default     = "0.5.1"
}

variable "release_url" {
  description = "Where celeiro-linux-<arch>.tar.gz and .sha256 are, if not the GitHub release."
  type        = string
  default     = null
}

variable "env" {
  description = "More of /etc/celeiro/env: CELEIRO_OUTBOUND_ALLOW..."
  type        = map(string)
  default     = {}
}

variable "extra_files" {
  description = "More files for each node (a CA, an agent's config)."
  type        = list(object({ path = string, content = string, permissions = string }))
  default     = []
}

variable "extra_packages" {
  type    = list(string)
  default = []
}

# --- Traffic ----------------------------------------------------------------

variable "load_balancer" {
  description = "public: a global external Application Load Balancer. none: bring your own, with instance_group as its backend (named port http, health check /readyz on 8081)."
  type        = string
  default     = "public"
  validation {
    condition     = contains(["public", "none"], var.load_balancer)
    error_message = "load_balancer is public or none."
  }
}

variable "domains" {
  description = "Hostnames for a Google-managed certificate (HTTPS). Empty: HTTP only."
  type        = list(string)
  default     = []
}

variable "router_cidrs" {
  description = "Who else may reach the router, :8080. Google's load balancers always may."
  type        = list(string)
  default     = []
}

variable "ops_cidrs" {
  description = "Who may reach :8081 (/livez, /readyz) besides Google's load balancers and health checks."
  type        = list(string)
  default     = []
}

variable "ssh_cidrs" {
  description = "Who may SSH to the nodes; 35.235.240.0/20 is IAP."
  type        = list(string)
  default     = ["35.235.240.0/20"]
}

# --- Bucket and key --------------------------------------------------------

variable "bucket_name" {
  description = "The Cloud Storage bucket: globally unique."
  type        = string
}

variable "create_bucket" {
  description = "False to use an existing bucket_name."
  type        = bool
  default     = true
}

variable "kms_key_id" {
  description = "An existing Cloud KMS key (projects/.../cryptoKeys/...) to seal Workers' secrets. Default: a new key ring and key, which Google never deletes."
  type        = string
  default     = null
}
