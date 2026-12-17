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

variable "celeiro_version" {
  description = "A release tag without the v, e.g. 0.5.0."
  type        = string
  default     = "0.5.0"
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
