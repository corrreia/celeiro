variable "name" {
  description = "Prefix of every resource's name; it also names the storage account and key vault."
  type        = string
  default     = "celeiro"
  validation {
    condition     = can(regex("^[a-z][a-z0-9]{2,15}$", var.name))
    error_message = "name: 3 to 16 lowercase letters and digits, starting with a letter."
  }
}

variable "resource_group_name" {
  description = "An existing resource group for everything this module makes."
  type        = string
}

variable "location" {
  description = "Default: the resource group's."
  type        = string
  default     = null
}

variable "subnet_id" {
  description = "The nodes' subnet. Its egress (NAT gateway, firewall) is yours unless load_balancer is \"public\", whose outbound rule then gives the nodes egress."
  type        = string
  validation {
    condition     = can(regex("(?i)^/subscriptions/[^/]+/resourceGroups/[^/]+/providers/Microsoft.Network/virtualNetworks/[^/]+/subnets/[^/]+$", var.subnet_id))
    error_message = "subnet_id: a subnet's resource id."
  }
}

variable "tags" {
  type    = map(string)
  default = {}
}

# --- Nodes ----------------------------------------------------------------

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

variable "zones" {
  description = "Availability zones to spread the nodes over; [] in a region without zones."
  type        = list(string)
  default     = ["1", "2", "3"]
}

variable "disk_gb" {
  type    = number
  default = 30
}

variable "disk_type" {
  type    = string
  default = "Premium_LRS"
}

variable "ssh_public_key" {
  description = "For the image's admin user (debian)."
  type        = string
}

variable "github_mirror" {
  description = "Stands in for https://github.com (an Artifactory or Nexus proxy): nodes install celeiro's latest release from it, then follow the cluster's updates (`celeirod settings celeiro`)."
  type        = string
  default     = null
}

variable "env" {
  description = "More of /etc/celeiro/env: CELEIRO_OUTBOUND_ALLOW, CELEIRO_TRUSTED_PROXIES..."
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
  description = "public: a Standard Load Balancer with a public IP, which also gives the nodes egress. internal: one with a private IP in subnet_id. none: bring your own through the *_backend_pool_ids."
  type        = string
  default     = "public"
  validation {
    condition     = contains(["public", "internal", "none"], var.load_balancer)
    error_message = "load_balancer is public, internal or none."
  }
}

variable "frontend_port" {
  description = "The load balancer's port, forwarded to the router's :8080."
  type        = number
  default     = 80
}

variable "load_balancer_backend_pool_ids" {
  description = "Backend pools of your own load balancers to put the nodes in."
  type        = list(string)
  default     = []
}

variable "application_gateway_backend_pool_ids" {
  description = "Backend pools of your Application Gateways; add their subnet to router_cidrs and ops_cidrs (probe /readyz on :8081) and to env CELEIRO_TRUSTED_PROXIES."
  type        = list(string)
  default     = []
}

variable "router_cidrs" {
  description = "Who may reach the router, :8080. The load balancer keeps the client's address, so the default is everyone."
  type        = list(string)
  default     = ["*"]
}

variable "ops_cidrs" {
  description = "Who may reach :8081 (/livez, /readyz) besides an Azure load balancer's probe."
  type        = list(string)
  default     = []
}

variable "ssh_cidrs" {
  description = "Who may SSH to the nodes. Empty: nobody."
  type        = list(string)
  default     = []
}

# --- Bucket and secrets --------------------------------------------------------

variable "storage_replication_type" {
  type    = string
  default = "LRS"
}

variable "bucket_history_days" {
  description = "Days the bucket keeps what was deleted or overwritten, to go back to (docs/backup.md)."
  type        = number
  default     = 7
  validation {
    condition     = var.bucket_history_days >= 1 && var.bucket_history_days <= 364
    error_message = "1 to 364 days"
  }
}

variable "key_vault_id" {
  description = "An existing Key Vault, RBAC mode, for the master key and the storage key. Default: a new one."
  type        = string
  default     = null
}

variable "grant_caller_vault_admin" {
  description = "Make whoever runs Terraform Key Vault Administrator on the vault, to create the key and the secret. False if they already may."
  type        = bool
  default     = true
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
