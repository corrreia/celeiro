variable "proxmox_node" {
  description = "The Proxmox node the VMs run on."
  type        = string
}

variable "name" {
  description = "Prefix of the VM names: <name>-1, <name>-2..."
  type        = string
  default     = "celeiro"
}

variable "node_count" {
  type    = number
  default = 3
}

variable "vm_id_start" {
  description = "VM ids are vm_id_start, vm_id_start+1..."
  type        = number
}

variable "cores" {
  type    = number
  default = 2
}

variable "memory_mb" {
  type    = number
  default = 4096
}

variable "disk_gb" {
  type    = number
  default = 20
}

variable "datastore" {
  description = "Datastore for the VMs' disks and cloud-init drives."
  type        = string
  default     = "local-lvm"
}

variable "image_datastore" {
  description = "Datastore (with the iso content type) the Debian image is downloaded to."
  type        = string
  default     = "local"
}

variable "snippets_datastore" {
  description = "Datastore with the snippets content type, for the cloud-init user data."
  type        = string
  default     = "local"
}

variable "bridge" {
  type    = string
  default = "vmbr0"
}

variable "vlan_id" {
  type    = number
  default = null
}

variable "cluster_ipv6_prefix" {
  description = "A ULA /64 (fdXX:...::/64) for node-to-node traffic. When set, node i gets the address ::1i there, advertises it and listens for ops on it; the bucket must be reachable over IPv6 too. When null, the nodes use DHCP and advertise the address they reach the bucket from."
  type        = string
  default     = null
  validation {
    condition     = var.cluster_ipv6_prefix == null || can(regex("^f[cd][0-9a-f]{2}:", var.cluster_ipv6_prefix))
    error_message = "cluster_ipv6_prefix must be a ULA (fc00::/7)."
  }
}

variable "ssh_authorized_keys" {
  type    = list(string)
  default = []
}

variable "bucket" {
  description = "CELEIRO_BUCKET, e.g. s3://celeiro. Create it first."
  type        = string
}

variable "s3_endpoint" {
  description = "AWS_ENDPOINT_URL: your RustFS, Garage, Ceph RGW, R2..."
  type        = string
}

variable "s3_region" {
  type    = string
  default = "us-east-1"
}

variable "s3_access_key_id" {
  type      = string
  sensitive = true
}

variable "s3_secret_access_key" {
  type      = string
  sensitive = true
}

variable "celeiro_version" {
  description = "A release tag without the v, e.g. 0.3.2."
  type        = string
  default     = "0.3.2"
}

variable "release_url" {
  description = "Where celeiro-linux-<arch>.tar.gz and .sha256 are, if not the GitHub release."
  type        = string
  default     = null
}

variable "env" {
  description = "More of /etc/celeiro/env: CELEIRO_OUTBOUND_ALLOW, CELEIRO_TRUSTED_PROXIES..."
  type        = map(string)
  default     = {}
}

variable "tags" {
  description = "Proxmox tags on every VM, besides celeiro."
  type        = list(string)
  default     = []
}

variable "image_file_id" {
  description = "Your own Debian 13 cloud image (e.g. local:iso/debian-13.img). Default: Debian's, downloaded to image_datastore."
  type        = string
  default     = null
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
