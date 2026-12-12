terraform {
  required_version = ">= 1.6"
  required_providers {
    proxmox = { source = "bpg/proxmox", version = "~> 0.125" }
    random  = { source = "hashicorp/random", version = "~> 3.6" }
  }
}

# The API token comes from PROXMOX_VE_API_TOKEN ("user@realm!id=secret").
# Uploading the cloud-init snippet needs SSH to the Proxmox node as root,
# through your ssh-agent.
provider "proxmox" {
  endpoint = var.proxmox_endpoint
  insecure = var.proxmox_insecure
  ssh {
    agent    = true
    username = "root"
  }
}
