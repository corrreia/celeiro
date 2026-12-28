variable "name" {
  description = "Prefix of every resource's name."
  type        = string
  default     = "celeiro"
}

variable "vpc_id" {
  type = string
}

variable "subnet_ids" {
  description = "The nodes' subnets, in two or more zones. Their egress (NAT, public addresses) is yours: the nodes reach the bucket, KMS, the release and whatever Workers fetch."
  type        = list(string)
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

variable "ami_id" {
  description = "Your own Debian 13 image. Default: Debian's latest."
  type        = string
  default     = null
}

variable "disk_gb" {
  type    = number
  default = 20
}

variable "ssh_key_name" {
  description = "An EC2 key pair for the image's admin user."
  type        = string
  default     = null
}

variable "permissions_boundary" {
  description = "An IAM policy ARN to bound the nodes' role with."
  type        = string
  default     = null
}

variable "github_mirror" {
  description = "Stands in for https://github.com (an Artifactory or Nexus proxy): nodes install celeiro's latest release from it, then follow the cluster's updates (`celeirod settings celeiro`)."
  type        = string
  default     = null
}

variable "env" {
  description = "More of /etc/celeiro/env: CELEIRO_OUTBOUND_ALLOW... CELEIRO_TRUSTED_PROXIES is the VPC's CIDR unless set here."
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
  description = "public: an internet-facing Application Load Balancer. internal: one with private addresses. none: bring your own through target_group_arns."
  type        = string
  default     = "public"
  validation {
    condition     = contains(["public", "internal", "none"], var.load_balancer)
    error_message = "load_balancer is public, internal or none."
  }
}

variable "lb_subnet_ids" {
  description = "The load balancer's subnets (public ones for a public balancer). Default: subnet_ids."
  type        = list(string)
  default     = null
}

variable "lb_cidrs" {
  description = "Who may reach the load balancer."
  type        = list(string)
  default     = ["0.0.0.0/0"]
}

variable "certificate_arn" {
  description = "An ACM certificate for HTTPS on the load balancer; null for HTTP only."
  type        = string
  default     = null
}

variable "target_group_arns" {
  description = "Target groups of your own balancers to put the nodes in (port 8080, health check /readyz on 8081)."
  type        = list(string)
  default     = []
}

variable "router_security_group_ids" {
  description = "Security groups (your balancers') that may reach :8080 and :8081."
  type        = list(string)
  default     = []
}

variable "router_cidrs" {
  description = "Who else may reach the router, :8080."
  type        = list(string)
  default     = []
}

variable "ops_cidrs" {
  description = "Who may reach :8081 (/livez, /readyz) besides the load balancer, e.g. an uptime monitor."
  type        = list(string)
  default     = []
}

variable "ssh_cidrs" {
  description = "Who may SSH to the nodes. Empty: nobody (use SSM or nothing)."
  type        = list(string)
  default     = []
}

# --- Bucket and key --------------------------------------------------------

variable "bucket_name" {
  description = "The S3 bucket: globally unique."
  type        = string
}

variable "create_bucket" {
  description = "False to use an existing bucket_name."
  type        = bool
  default     = true
}

variable "bucket_history_days" {
  description = "Days the bucket keeps what was deleted or overwritten, to go back to (docs/backup.md). Only for a bucket made here."
  type        = number
  default     = 7
  validation {
    condition     = var.bucket_history_days >= 1
    error_message = "at least 1 day"
  }
}

variable "kms_key_arn" {
  description = "An existing KMS key to seal Workers' secrets. Default: a new one."
  type        = string
  default     = null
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
