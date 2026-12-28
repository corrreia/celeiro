# celeiro on Azure, in a resource group and subnet you already have: a scale
# set of Debian 13 VMs, a storage account (Blob) and a Key Vault key reached
# through a user-assigned managed identity, and optionally a Standard Load
# Balancer. ../../azure calls it with a network of its own.
#
# celeiro and workerd read Blob with an account key (managed identity is
# only AKS Workload Identity there), so the key sits in the vault and each VM
# fetches it at boot with its identity; it is never in the VM's custom data.
# A load balancer works at layer 4: HTTP only until celeiro serves TLS, or
# put Front Door or Application Gateway in front.

terraform {
  required_version = ">= 1.9"
  required_providers {
    azurerm = { source = "hashicorp/azurerm", version = "~> 4.0" }
    time    = { source = "hashicorp/time", version = "~> 0.12" }
  }
}

locals {
  location = coalesce(var.location, data.azurerm_resource_group.this.location)
  suffix   = substr(md5("${data.azurerm_resource_group.this.id}/${var.name}"), 0, 6)
  key_env  = "/etc/celeiro/env.azure"
  lb       = var.load_balancer != "none"
  public   = var.load_balancer == "public"

  vault_id  = var.key_vault_id != null ? var.key_vault_id : azurerm_key_vault.this[0].id
  vault_uri = var.key_vault_id != null ? data.azurerm_key_vault.existing[0].vault_uri : azurerm_key_vault.this[0].vault_uri
  vault     = var.key_vault_id != null ? data.azurerm_key_vault.existing[0].name : azurerm_key_vault.this[0].name
}

data "azurerm_client_config" "me" {}

data "azurerm_resource_group" "this" {
  name = var.resource_group_name
}

# --- Network ---------------------------------------------------------------

# On the nodes' NICs, not the subnet: your subnet keeps its own rules.
resource "azurerm_application_security_group" "node" {
  name                = "${var.name}-node"
  resource_group_name = var.resource_group_name
  location            = local.location
  tags                = var.tags
}

resource "azurerm_network_security_group" "node" {
  name                = "${var.name}-node"
  resource_group_name = var.resource_group_name
  location            = local.location
  tags                = var.tags

  security_rule {
    name                       = "router"
    priority                   = 100
    direction                  = "Inbound"
    access                     = "Allow"
    protocol                   = "Tcp"
    source_address_prefix      = length(var.router_cidrs) == 1 ? var.router_cidrs[0] : null
    source_address_prefixes    = length(var.router_cidrs) == 1 ? null : var.router_cidrs
    source_port_range          = "*"
    destination_address_prefix = "*"
    destination_port_range     = "8080"
  }
  dynamic "security_rule" {
    for_each = local.lb ? [1] : []
    content {
      name                       = "probe"
      priority                   = 110
      direction                  = "Inbound"
      access                     = "Allow"
      protocol                   = "Tcp"
      source_address_prefix      = "AzureLoadBalancer"
      source_port_range          = "*"
      destination_address_prefix = "*"
      destination_port_range     = "8081"
    }
  }
  dynamic "security_rule" {
    for_each = length(var.ops_cidrs) == 0 ? [] : [1]
    content {
      name                       = "ops"
      priority                   = 120
      direction                  = "Inbound"
      access                     = "Allow"
      protocol                   = "Tcp"
      source_address_prefixes    = var.ops_cidrs
      source_port_range          = "*"
      destination_address_prefix = "*"
      destination_port_range     = "8081"
    }
  }
  security_rule {
    name                                       = "cluster"
    priority                                   = 130
    direction                                  = "Inbound"
    access                                     = "Allow"
    protocol                                   = "Tcp"
    source_application_security_group_ids      = [azurerm_application_security_group.node.id]
    source_port_range                          = "*"
    destination_application_security_group_ids = [azurerm_application_security_group.node.id]
    destination_port_range                     = "7400-7401"
  }
  dynamic "security_rule" {
    for_each = length(var.ssh_cidrs) == 0 ? [] : [1]
    content {
      name                       = "ssh"
      priority                   = 140
      direction                  = "Inbound"
      access                     = "Allow"
      protocol                   = "Tcp"
      source_address_prefixes    = var.ssh_cidrs
      source_port_range          = "*"
      destination_address_prefix = "*"
      destination_port_range     = "22"
    }
  }
  # Azure's defaults let the whole VNet in; only the rules above may.
  security_rule {
    name                       = "deny-vnet"
    priority                   = 4000
    direction                  = "Inbound"
    access                     = "Deny"
    protocol                   = "*"
    source_address_prefix      = "VirtualNetwork"
    source_port_range          = "*"
    destination_address_prefix = "*"
    destination_port_range     = "*"
  }
}

resource "azurerm_public_ip" "lb" {
  count               = local.public ? 1 : 0
  name                = var.name
  resource_group_name = var.resource_group_name
  location            = local.location
  allocation_method   = "Static"
  sku                 = "Standard"
  tags                = var.tags
}

resource "azurerm_lb" "this" {
  count               = local.lb ? 1 : 0
  name                = var.name
  resource_group_name = var.resource_group_name
  location            = local.location
  sku                 = "Standard"
  tags                = var.tags
  frontend_ip_configuration {
    name                          = "frontend"
    public_ip_address_id          = local.public ? azurerm_public_ip.lb[0].id : null
    subnet_id                     = local.public ? null : var.subnet_id
    private_ip_address_allocation = local.public ? null : "Dynamic"
  }
}

resource "azurerm_lb_backend_address_pool" "node" {
  count           = local.lb ? 1 : 0
  name            = "node"
  loadbalancer_id = azurerm_lb.this[0].id
}

resource "azurerm_lb_probe" "ready" {
  count               = local.lb ? 1 : 0
  name                = "ready"
  loadbalancer_id     = azurerm_lb.this[0].id
  protocol            = "Http"
  port                = 8081
  request_path        = "/readyz"
  interval_in_seconds = 5
  number_of_probes    = 2
}

resource "azurerm_lb_rule" "http" {
  count                          = local.lb ? 1 : 0
  name                           = "http"
  loadbalancer_id                = azurerm_lb.this[0].id
  frontend_ip_configuration_name = "frontend"
  protocol                       = "Tcp"
  frontend_port                  = var.frontend_port
  backend_port                   = 8080
  backend_address_pool_ids       = [azurerm_lb_backend_address_pool.node[0].id]
  probe_id                       = azurerm_lb_probe.ready[0].id
  disable_outbound_snat          = local.public
  idle_timeout_in_minutes        = 30 # WebSockets
}

# Egress for the VMs (Workers' fetch(), releases, apt). Otherwise the
# subnet's: a NAT gateway or a firewall.
resource "azurerm_lb_outbound_rule" "egress" {
  count                   = local.public ? 1 : 0
  name                    = "egress"
  loadbalancer_id         = azurerm_lb.this[0].id
  protocol                = "All"
  backend_address_pool_id = azurerm_lb_backend_address_pool.node[0].id
  frontend_ip_configuration {
    name = "frontend"
  }
}

# --- Storage, vault, identity -------------------------------------------

resource "azurerm_storage_account" "this" {
  name                            = "${var.name}${local.suffix}"
  resource_group_name             = var.resource_group_name
  location                        = local.location
  account_tier                    = "Standard"
  account_replication_type        = var.storage_replication_type
  min_tls_version                 = "TLS1_2"
  allow_nested_items_to_be_public = false
  tags                            = var.tags

  # Point-in-time restore (docs/backup.md), which needs the other three, and
  # soft delete to outlast it.
  blob_properties {
    versioning_enabled            = true
    change_feed_enabled           = true
    change_feed_retention_in_days = var.bucket_history_days + 1
    delete_retention_policy {
      days = var.bucket_history_days + 1
    }
    restore_policy {
      days = var.bucket_history_days
    }
    container_delete_retention_policy {
      days = var.bucket_history_days + 1
    }
  }
}

# Azure keeps old versions forever otherwise. A version deleted here is
# soft-deleted first, so it stays restorable for the days above.
resource "azurerm_storage_management_policy" "this" {
  storage_account_id = azurerm_storage_account.this.id
  rule {
    name    = "history"
    enabled = true
    filters {
      blob_types = ["blockBlob"]
    }
    actions {
      version {
        delete_after_days_since_creation = var.bucket_history_days + 1
      }
    }
  }
}

resource "azurerm_storage_container" "this" {
  name                  = "celeiro"
  storage_account_id    = azurerm_storage_account.this.id
  container_access_type = "private"
}

resource "azurerm_user_assigned_identity" "node" {
  name                = "${var.name}-node"
  resource_group_name = var.resource_group_name
  location            = local.location
  tags                = var.tags
}

resource "azurerm_key_vault" "this" {
  count                      = var.key_vault_id == null ? 1 : 0
  name                       = "${var.name}-${local.suffix}"
  resource_group_name        = var.resource_group_name
  location                   = local.location
  tenant_id                  = data.azurerm_client_config.me.tenant_id
  sku_name                   = "standard"
  rbac_authorization_enabled = true
  purge_protection_enabled   = true
  soft_delete_retention_days = 7
  tags                       = var.tags
}

data "azurerm_key_vault" "existing" {
  count               = var.key_vault_id == null ? 0 : 1
  name                = split("/", var.key_vault_id)[8]
  resource_group_name = split("/", var.key_vault_id)[4]
}

# You, to create the key and the secret below.
resource "azurerm_role_assignment" "me" {
  count                = var.grant_caller_vault_admin ? 1 : 0
  scope                = local.vault_id
  role_definition_name = "Key Vault Administrator"
  principal_id         = data.azurerm_client_config.me.object_id
}

resource "azurerm_role_assignment" "node_crypto" {
  scope                = azurerm_key_vault_key.secrets.resource_versionless_id
  role_definition_name = "Key Vault Crypto User"
  principal_id         = azurerm_user_assigned_identity.node.principal_id
}

resource "azurerm_role_assignment" "node_secrets" {
  scope                = azurerm_key_vault_secret.storage_key.resource_versionless_id
  role_definition_name = "Key Vault Secrets User"
  principal_id         = azurerm_user_assigned_identity.node.principal_id
}

# Role assignments take a while to apply.
resource "time_sleep" "caller" {
  depends_on      = [azurerm_role_assignment.me]
  create_duration = "60s"
}

resource "time_sleep" "nodes" {
  depends_on      = [azurerm_role_assignment.node_crypto, azurerm_role_assignment.node_secrets]
  create_duration = "60s"
}

resource "azurerm_key_vault_key" "secrets" {
  name         = "${var.name}-secrets"
  key_vault_id = local.vault_id
  key_type     = "RSA"
  key_size     = 3072
  key_opts     = ["wrapKey", "unwrapKey"]
  tags         = var.tags
  depends_on   = [time_sleep.caller]
}

resource "azurerm_key_vault_secret" "storage_key" {
  name         = "${var.name}-storage-key"
  value        = azurerm_storage_account.this.primary_access_key
  key_vault_id = local.vault_id
  tags         = var.tags
  depends_on   = [time_sleep.caller]
}

# --- Nodes ---------------------------------------------------------------

# The dashboard and the API, installed by the first node, and the first admin's link.
module "bootstrap" {
  source         = "../bootstrap"
  dashboard_host = var.dashboard_host
  api_host       = var.api_host
}

module "cloud_init" {
  source        = "../cloud-init"
  github_mirror = var.github_mirror
  env = merge({
    CELEIRO_BUCKET        = "az://${azurerm_storage_container.this.name}"
    AZURE_STORAGE_ACCOUNT = azurerm_storage_account.this.name
    AZURE_CLIENT_ID       = azurerm_user_assigned_identity.node.client_id
    CELEIRO_KMS           = "azure-keyvault-key://${local.vault}/${azurerm_key_vault_key.secrets.name}"
    # Long enough for a load balancer's probe to see 503.
    CELEIRO_DRAIN_SECONDS = "15"
  }, module.bootstrap.env, var.env)
  packages = var.extra_packages
  files = concat([{
    path        = "/usr/local/sbin/celeiro-azure-storage-key"
    permissions = "0755"
    content     = file("${path.module}/storage-key.py")
  }], var.extra_files)
  environment_files = [local.key_env]
  before_start = [join(" ", [
    "/usr/local/sbin/celeiro-azure-storage-key",
    azurerm_user_assigned_identity.node.client_id,
    local.vault_uri,
    azurerm_key_vault_secret.storage_key.name,
    local.key_env,
  ])]
}

resource "azurerm_linux_virtual_machine_scale_set" "node" {
  name                = var.name
  resource_group_name = var.resource_group_name
  location            = local.location
  sku                 = var.vm_size
  instances           = var.node_count
  admin_username      = "debian"
  custom_data         = base64encode(module.cloud_init.user_data)
  upgrade_mode        = "Rolling"
  zones               = var.zones
  zone_balance        = length(var.zones) > 1
  tags                = var.tags

  admin_ssh_key {
    username   = "debian"
    public_key = var.ssh_public_key
  }
  source_image_reference {
    publisher = "Debian"
    offer     = "debian-13"
    sku       = var.arch == "arm64" ? "13-arm64" : "13-gen2"
    version   = "latest"
  }
  os_disk {
    caching              = "ReadWrite"
    storage_account_type = var.disk_type
    disk_size_gb         = var.disk_gb
  }
  identity {
    type         = "UserAssigned"
    identity_ids = [azurerm_user_assigned_identity.node.id]
  }
  network_interface {
    name                      = "node"
    primary                   = true
    network_security_group_id = azurerm_network_security_group.node.id
    ip_configuration {
      name                                         = "node"
      primary                                      = true
      subnet_id                                    = var.subnet_id
      application_security_group_ids               = [azurerm_application_security_group.node.id]
      load_balancer_backend_address_pool_ids       = concat(azurerm_lb_backend_address_pool.node[*].id, var.load_balancer_backend_pool_ids)
      application_gateway_backend_address_pool_ids = var.application_gateway_backend_pool_ids
    }
  }

  # Liveness, not readiness: /readyz answers 503 while draining and must not
  # get a VM repaired or block an upgrade.
  extension {
    name                 = "health"
    publisher            = "Microsoft.ManagedServices"
    type                 = "ApplicationHealthLinux"
    type_handler_version = "2.0"
    settings = jsonencode({
      protocol    = "http"
      port        = 8081
      requestPath = "/livez"
    })
  }
  automatic_instance_repair {
    enabled      = true
    grace_period = "PT10M"
  }
  # One VM at a time; each hands its Durable Objects over as it stops.
  rolling_upgrade_policy {
    max_batch_instance_percent              = 34
    max_unhealthy_instance_percent          = 34
    max_unhealthy_upgraded_instance_percent = 34
    pause_time_between_batches              = "PT1M"
  }

  depends_on = [azurerm_lb_rule.http, azurerm_lb_outbound_rule.egress, time_sleep.nodes]
}
