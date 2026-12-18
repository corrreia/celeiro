# The API and the dashboard, installed by the cluster itself, and the link
# that makes the first admin. The nodes are told the hostnames
# (CELEIRO_API_HOST, CELEIRO_DASH_HOST) and the hash of a setup token made
# here; the first of them installs both Workers from celeiro's release. The
# token itself stays in the state: `terraform output -raw setup_url`.

terraform {
  required_version = ">= 1.9"
}

variable "dashboard_host" {
  description = "The hostname the dashboard is served at: the cluster installs it, and the API it signs people in with."
  type        = string
  default     = null
  validation {
    condition     = var.dashboard_host == null || can(regex("^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$", var.dashboard_host))
    error_message = "dashboard_host is a hostname: lowercase, no scheme, no port."
  }
}

variable "api_host" {
  description = "A hostname for the API alone, for the CLI. Optional: the dashboard's serves the API too."
  type        = string
  default     = null
  validation {
    condition     = var.api_host == null || can(regex("^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$", var.api_host))
    error_message = "api_host is a hostname: lowercase, no scheme, no port."
  }
}

locals {
  enabled = var.dashboard_host != null || var.api_host != null
  host    = try(coalesce(var.dashboard_host, var.api_host), null)
  token   = one(terraform_data.setup_token[*].output)
}

# Made once and kept: a UUID's 122 random bits. It makes the first admin
# and nothing after that, so a new one is never needed.
resource "terraform_data" "setup_token" {
  count = local.enabled ? 1 : 0
  input = uuid()
  lifecycle {
    ignore_changes = [input]
  }
}

output "env" {
  description = "What to add to /etc/celeiro/env. Empty with no hostname."
  value = !local.enabled ? {} : merge(
    { CELEIRO_SETUP_TOKEN_SHA256 = sha256(local.token) },
    var.dashboard_host == null ? {} : { CELEIRO_DASH_HOST = var.dashboard_host },
    var.api_host == null ? {} : { CELEIRO_API_HOST = var.api_host },
  )
}

output "setup_url" {
  description = "Open it once the hostname reaches the cluster, and choose the first admin's email and password. It works once. Null with no hostname."
  value       = local.enabled ? "https://${local.host}/setup#token=${local.token}" : null
  sensitive   = true
}
