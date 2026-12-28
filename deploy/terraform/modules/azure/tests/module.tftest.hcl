# terraform test: plans the module against a mocked Azure, no account needed.

mock_provider "azurerm" {
  mock_data "azurerm_client_config" {
    defaults = {
      tenant_id = "00000000-0000-0000-0000-000000000001"
      object_id = "00000000-0000-0000-0000-000000000002"
    }
  }
  mock_data "azurerm_resource_group" {
    defaults = {
      id       = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/apps"
      location = "westeurope"
    }
  }
  mock_data "azurerm_key_vault" {
    defaults = {
      name      = "corpvault"
      vault_uri = "https://corpvault.vault.azure.net/"
    }
  }
}
mock_provider "time" {}

variables {
  resource_group_name = "apps"
  subnet_id           = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/net/providers/Microsoft.Network/virtualNetworks/hub/subnets/apps"
  ssh_public_key      = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICHVeBPW0+258Oq/Et7rY2W8mn4uLrqYX3DYIcTAf7Kz test"
}

run "public_by_default" {
  command = plan
  assert {
    condition     = length(azurerm_public_ip.lb) == 1 && length(azurerm_lb_outbound_rule.egress) == 1
    error_message = "a public load balancer, with egress"
  }
  assert {
    condition     = length(azurerm_key_vault.this) == 1 && length(azurerm_role_assignment.me) == 1
    error_message = "a vault of its own"
  }
  assert {
    condition     = one(azurerm_storage_account.this.blob_properties).versioning_enabled && one(one(azurerm_storage_account.this.blob_properties).restore_policy).days == 7 && one(one(azurerm_storage_account.this.blob_properties).delete_retention_policy).days == 8
    error_message = "the storage account can go back a week"
  }
  assert {
    condition     = azurerm_linux_virtual_machine_scale_set.node.zone_balance && azurerm_linux_virtual_machine_scale_set.node.location == "westeurope"
    error_message = "three zones, the resource group's location"
  }
  assert {
    condition     = length([for r in azurerm_network_security_group.node.security_rule : r if r.name == "probe"]) == 1
    error_message = "the load balancer's probe is let in"
  }
}

run "own_balancer_and_vault" {
  command = plan
  variables {
    load_balancer                        = "none"
    application_gateway_backend_pool_ids = ["/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/net/providers/Microsoft.Network/applicationGateways/agw/backendAddressPools/celeiro"]
    ops_cidrs                            = ["10.1.2.0/24"]
    router_cidrs                         = ["10.1.2.0/24", "10.1.3.0/24"]
    key_vault_id                         = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/sec/providers/Microsoft.KeyVault/vaults/corpvault"
    grant_caller_vault_admin             = false
    zones                                = []
    tags                                 = { costcenter = "42" }
    env                                  = { CELEIRO_TRUSTED_PROXIES = "10.1.2.0/24" }
  }
  assert {
    condition     = length(azurerm_lb.this) == 0 && length(azurerm_public_ip.lb) == 0
    error_message = "no load balancer"
  }
  assert {
    condition     = length([for r in azurerm_network_security_group.node.security_rule : r if r.name == "probe"]) == 0
    error_message = "no Azure probe rule without an Azure load balancer"
  }
  assert {
    condition     = one(one(azurerm_linux_virtual_machine_scale_set.node.network_interface).ip_configuration).application_gateway_backend_address_pool_ids == toset(var.application_gateway_backend_pool_ids)
    error_message = "the nodes are in the gateway's pool"
  }
  assert {
    condition     = length(azurerm_key_vault.this) == 0 && length(azurerm_role_assignment.me) == 0 && output.kms == "azure-keyvault-key://corpvault/celeiro-secrets"
    error_message = "the existing vault, untouched"
  }
  assert {
    condition     = !azurerm_linux_virtual_machine_scale_set.node.zone_balance && azurerm_storage_account.this.tags.costcenter == "42"
    error_message = "no zones; tags everywhere"
  }
  assert {
    condition     = output.address == null
    error_message = "no address without a load balancer"
  }
}

run "internal" {
  command = plan
  variables {
    load_balancer = "internal"
  }
  assert {
    condition     = length(azurerm_public_ip.lb) == 0 && length(azurerm_lb_outbound_rule.egress) == 0
    error_message = "no public address, no outbound rule"
  }
  assert {
    condition     = azurerm_lb.this[0].frontend_ip_configuration[0].subnet_id == var.subnet_id
    error_message = "the frontend is in the nodes' subnet"
  }
}

run "rejects_a_bad_subnet" {
  command = plan
  variables {
    subnet_id = "apps"
  }
  expect_failures = [var.subnet_id]
}
