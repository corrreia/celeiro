variable "project" {
  type = string
}

variable "region" {
  type    = string
  default = "europe-west1"
}

variable "name" {
  description = "Prefix of every resource's name."
  type        = string
  default     = "celeiro"
}

variable "bucket_name" {
  description = "The Cloud Storage bucket to create: globally unique."
  type        = string
}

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

variable "disk_gb" {
  type    = number
  default = 20
}

variable "subnet_cidr" {
  type    = string
  default = "10.42.0.0/20"
}

variable "domains" {
  description = "Hostnames for a Google-managed certificate (HTTPS). Empty: HTTP only."
  type        = list(string)
  default     = []
}

variable "ssh_cidrs" {
  description = "Who may SSH to the nodes; 35.235.240.0/20 is IAP."
  type        = list(string)
  default     = ["35.235.240.0/20"]
}

variable "ops_cidrs" {
  description = "Who may reach :8081 (/livez, /readyz) besides the load balancer."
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
