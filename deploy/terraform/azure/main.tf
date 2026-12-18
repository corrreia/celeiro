# celeiro on Azure from nothing: a resource group, a VNet and a subnet, and
# ../modules/azure in them with a public load balancer. In a network you
# already have, call ../modules/azure yourself (README.md).

resource "azurerm_resource_group" "this" {
  name     = var.name
  location = var.location
}

resource "azurerm_virtual_network" "this" {
  name                = var.name
  resource_group_name = azurerm_resource_group.this.name
  location            = azurerm_resource_group.this.location
  address_space       = [var.vnet_cidr]
}

resource "azurerm_subnet" "node" {
  name                 = "node"
  resource_group_name  = azurerm_resource_group.this.name
  virtual_network_name = azurerm_virtual_network.this.name
  address_prefixes     = [cidrsubnet(var.vnet_cidr, 8, 0)]
}

module "celeiro" {
  source              = "../modules/azure"
  name                = var.name
  resource_group_name = azurerm_resource_group.this.name
  subnet_id           = azurerm_subnet.node.id
  node_count          = var.node_count
  vm_size             = var.vm_size
  arch                = var.arch
  disk_gb             = var.disk_gb
  ssh_public_key      = var.ssh_public_key
  ssh_cidrs           = var.ssh_cidrs
  ops_cidrs           = var.ops_cidrs
  github_mirror       = var.github_mirror
  env                 = var.env
  dashboard_host      = var.dashboard_host
  api_host            = var.api_host
}
