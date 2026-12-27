variable "location" {
  type    = string
  default = "westeurope"
}

variable "name" {
  description = "Prefix of every resource's name; letters and digits, it also names the storage account and key vault."
  type        = string
  default     = "celeiro"
  validation {
    condition     = can(regex("^[a-z][a-z0-9]{2,15}$", var.name))
    error_message = "name: 3 to 16 lowercase letters and digits, starting with a letter."
  }
}

variable "node_count" {
  type    = number
  default = 3
}

variable "vm_size" {
  description = "Arm sizes (D*ps_v5...) need arch = arm64. Azure does not resize a VM with a temp disk (Standard_B2s, the default up to v0.6.0) to a size without one (the default now): on a cluster made with the old default, set vm_size to it."
  type        = string
  default     = "Standard_B2als_v2"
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
  default = 30
}

variable "vnet_cidr" {
  type    = string
  default = "10.42.0.0/16"
}

variable "ssh_public_key" {
  description = "For the image's admin user (debian)."
  type        = string
}

variable "ssh_cidrs" {
  description = "Who may SSH to the nodes. Empty: nobody."
  type        = list(string)
  default     = []
}

variable "ops_cidrs" {
  description = "Who may reach :8081 (/livez, /readyz) besides the load balancer."
  type        = list(string)
  default     = []
}

variable "github_mirror" {
  description = "Stands in for https://github.com (an Artifactory or Nexus proxy): nodes install celeiro's latest release from it, then follow the cluster's updates (`celeirod settings celeiro`)."
  type        = string
  default     = null
}

variable "env" {
  description = "More of /etc/celeiro/env: CELEIRO_OUTBOUND_ALLOW..."
  type        = map(string)
  default     = {}
}

variable "dashboard_host" {
  description = "The hostname the dashboard is served at (point it at the cluster). The cluster then installs the dashboard and the API itself, and `setup_url` makes the first admin."
  type        = string
  default     = null
}

variable "api_host" {
  description = "A hostname for the API alone, for the CLI. Optional: the dashboard's hostname serves the API too."
  type        = string
  default     = null
}
