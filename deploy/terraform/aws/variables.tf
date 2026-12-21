variable "region" {
  type    = string
  default = "eu-west-1"
}

variable "name" {
  description = "Prefix of every resource's name."
  type        = string
  default     = "celeiro"
}

variable "bucket_name" {
  description = "The S3 bucket to create: globally unique."
  type        = string
}

variable "node_count" {
  type    = number
  default = 3
}

variable "instance_type" {
  type    = string
  default = "t3.medium"
}

variable "arch" {
  description = "amd64 or arm64; must match instance_type (t4g, c7g... are arm64)."
  type        = string
  default     = "amd64"
  validation {
    condition     = contains(["amd64", "arm64"], var.arch)
    error_message = "arch is amd64 or arm64."
  }
}

variable "disk_gb" {
  type    = number
  default = 20
}

variable "vpc_cidr" {
  type    = string
  default = "10.42.0.0/16"
}

variable "certificate_arn" {
  description = "An ACM certificate for HTTPS on the load balancer; null for HTTP only."
  type        = string
  default     = null
}

variable "ssh_cidrs" {
  description = "Who may SSH to the nodes. Empty: nobody (use SSM or nothing)."
  type        = list(string)
  default     = []
}

variable "ssh_key_name" {
  description = "An EC2 key pair for the image's admin user."
  type        = string
  default     = null
}

variable "ops_cidrs" {
  description = "Who may reach :8081 (/livez, /readyz) besides the load balancer, e.g. an uptime monitor."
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
