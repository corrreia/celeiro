# celeiro on Azure: a scale set of Debian 13 VMs behind a Standard Load
# Balancer, with a storage account (Blob) and a Key Vault key reached
# through a user-assigned managed identity.
#
# celeiro and workerd read Blob with an account key (managed identity is
# only AKS Workload Identity there), so the key sits in the vault and each VM
# fetches it at boot with its identity; it is never in the VM's custom data.
# The load balancer works at layer 4: HTTP only until celeiro serves TLS, or
# put Front Door or Application Gateway in front.

locals {
  release_url = coalesce(var.release_url, "https://github.com/corrreia/celeiro/releases/download/v${var.celeiro_version}")
  subnet_cidr = cidrsubnet(var.vnet_cidr, 8, 0)
  key_env     = "/etc/celeiro/env.azure"
}

data "azurerm_client_config" "me" {}

resource "azurerm_resource_group" "this" {
  name     = var.name
  location = var.location
}

# --- Network -------------------------------------------------------------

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
  address_prefixes     = [local.subnet_cidr]
}

resource "azurerm_network_security_group" "node" {
  name                = "${var.name}-node"
  resource_group_name = azurerm_resource_group.this.name
  location            = azurerm_resource_group.this.location

  # The load balancer keeps the client's address: the router is open.
  security_rule {
    name                       = "router"
    priority                   = 100
    direction                  = "Inbound"
    access                     = "Allow"
    protocol                   = "Tcp"
    source_address_prefix      = "*"
    source_port_range          = "*"
    destination_address_prefix = "*"
    destination_port_range     = "8080"
  }
  security_rule {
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
    name                       = "cluster"
    priority                   = 130
    direction                  = "Inbound"
    access                     = "Allow"
    protocol                   = "Tcp"
    source_address_prefix      = local.subnet_cidr
    source_port_range          = "*"
    destination_address_prefix = "*"
    destination_port_range     = "7400-7401"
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

resource "azurerm_subnet_network_security_group_association" "node" {
  subnet_id                 = azurerm_subnet.node.id
  network_security_group_id = azurerm_network_security_group.node.id
}

resource "azurerm_public_ip" "lb" {
  name                = var.name
  resource_group_name = azurerm_resource_group.this.name
  location            = azurerm_resource_group.this.location
  allocation_method   = "Static"
  sku                 = "Standard"
}

resource "azurerm_lb" "this" {
  name                = var.name
  resource_group_name = azurerm_resource_group.this.name
  location            = azurerm_resource_group.this.location
  sku                 = "Standard"
  frontend_ip_configuration {
    name                 = "public"
    public_ip_address_id = azurerm_public_ip.lb.id
  }
}

resource "azurerm_lb_backend_address_pool" "node" {
  name            = "node"
  loadbalancer_id = azurerm_lb.this.id
}

resource "azurerm_lb_probe" "ready" {
  name                = "ready"
  loadbalancer_id     = azurerm_lb.this.id
  protocol            = "Http"
  port                = 8081
  request_path        = "/readyz"
  interval_in_seconds = 5
  number_of_probes    = 2
}

resource "azurerm_lb_rule" "http" {
  name                           = "http"
  loadbalancer_id                = azurerm_lb.this.id
  frontend_ip_configuration_name = "public"
  protocol                       = "Tcp"
  frontend_port                  = 80
  backend_port                   = 8080
  backend_address_pool_ids       = [azurerm_lb_backend_address_pool.node.id]
  probe_id                       = azurerm_lb_probe.ready.id
  disable_outbound_snat          = true
  idle_timeout_in_minutes        = 30 # WebSockets
}

# Egress for the VMs (Workers' fetch(), releases, apt).
resource "azurerm_lb_outbound_rule" "egress" {
  name                    = "egress"
  loadbalancer_id         = azurerm_lb.this.id
  protocol                = "All"
  backend_address_pool_id = azurerm_lb_backend_address_pool.node.id
  frontend_ip_configuration {
    name = "public"
  }
}

# --- Storage, vault, identity -------------------------------------------

resource "azurerm_storage_account" "this" {
  name                            = "${var.name}${substr(md5(azurerm_resource_group.this.id), 0, 6)}"
  resource_group_name             = azurerm_resource_group.this.name
  location                        = azurerm_resource_group.this.location
  account_tier                    = "Standard"
  account_replication_type        = "LRS"
  min_tls_version                 = "TLS1_2"
  allow_nested_items_to_be_public = false
}

resource "azurerm_storage_container" "this" {
  name                  = "celeiro"
  storage_account_id    = azurerm_storage_account.this.id
  container_access_type = "private"
}

resource "azurerm_user_assigned_identity" "node" {
  name                = "${var.name}-node"
  resource_group_name = azurerm_resource_group.this.name
  location            = azurerm_resource_group.this.location
}

resource "azurerm_key_vault" "this" {
  name                       = "${var.name}-${substr(md5(azurerm_resource_group.this.id), 0, 6)}"
  resource_group_name        = azurerm_resource_group.this.name
  location                   = azurerm_resource_group.this.location
  tenant_id                  = data.azurerm_client_config.me.tenant_id
  sku_name                   = "standard"
  rbac_authorization_enabled = true
  purge_protection_enabled   = true
  soft_delete_retention_days = 7
}

# You, to create the key and the secret below.
resource "azurerm_role_assignment" "me" {
  scope                = azurerm_key_vault.this.id
  role_definition_name = "Key Vault Administrator"
  principal_id         = data.azurerm_client_config.me.object_id
}

resource "azurerm_role_assignment" "node_crypto" {
  scope                = azurerm_key_vault.this.id
  role_definition_name = "Key Vault Crypto User"
  principal_id         = azurerm_user_assigned_identity.node.principal_id
}

resource "azurerm_role_assignment" "node_secrets" {
  scope                = azurerm_key_vault.this.id
  role_definition_name = "Key Vault Secrets User"
  principal_id         = azurerm_user_assigned_identity.node.principal_id
}

# Role assignments take a while to apply.
resource "time_sleep" "rbac" {
  depends_on      = [azurerm_role_assignment.me, azurerm_role_assignment.node_crypto, azurerm_role_assignment.node_secrets]
  create_duration = "60s"
}

resource "azurerm_key_vault_key" "secrets" {
  name         = "secrets"
  key_vault_id = azurerm_key_vault.this.id
  key_type     = "RSA"
  key_size     = 3072
  key_opts     = ["wrapKey", "unwrapKey"]
  depends_on   = [time_sleep.rbac]
}

resource "azurerm_key_vault_secret" "storage_key" {
  name         = "storage-key"
  value        = azurerm_storage_account.this.primary_access_key
  key_vault_id = azurerm_key_vault.this.id
  depends_on   = [time_sleep.rbac]
}

# --- Nodes ---------------------------------------------------------------

module "cloud_init" {
  source      = "../modules/cloud-init"
  release_url = local.release_url
  env = merge({
    CELEIRO_BUCKET        = "az://${azurerm_storage_container.this.name}"
    AZURE_STORAGE_ACCOUNT = azurerm_storage_account.this.name
    AZURE_CLIENT_ID       = azurerm_user_assigned_identity.node.client_id
    CELEIRO_KMS           = "azure-keyvault-key://${azurerm_key_vault.this.name}/${azurerm_key_vault_key.secrets.name}"
    # Long enough for the load balancer's probe to see 503.
    CELEIRO_DRAIN_SECONDS = "15"
  }, var.env)
  files = [{
    path        = "/usr/local/sbin/celeiro-azure-storage-key"
    permissions = "0755"
    content     = file("${path.module}/storage-key.py")
  }]
  environment_files = [local.key_env]
  before_start = [join(" ", [
    "/usr/local/sbin/celeiro-azure-storage-key",
    azurerm_user_assigned_identity.node.client_id,
    azurerm_key_vault.this.vault_uri,
    azurerm_key_vault_secret.storage_key.name,
    local.key_env,
  ])]
}

resource "azurerm_linux_virtual_machine_scale_set" "node" {
  name                = var.name
  resource_group_name = azurerm_resource_group.this.name
  location            = azurerm_resource_group.this.location
  sku                 = var.vm_size
  instances           = var.node_count
  admin_username      = "debian"
  custom_data         = base64encode(module.cloud_init.user_data)
  upgrade_mode        = "Rolling"
  zones               = ["1", "2", "3"]
  zone_balance        = true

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
    storage_account_type = "Premium_LRS"
    disk_size_gb         = var.disk_gb
  }
  identity {
    type         = "UserAssigned"
    identity_ids = [azurerm_user_assigned_identity.node.id]
  }
  network_interface {
    name    = "node"
    primary = true
    ip_configuration {
      name                                   = "node"
      primary                                = true
      subnet_id                              = azurerm_subnet.node.id
      load_balancer_backend_address_pool_ids = [azurerm_lb_backend_address_pool.node.id]
    }
  }

  # Liveness, not readiness: /readyz answers 503 until the first deploy and
  # while draining, and must not get a VM repaired or block an upgrade.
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

  depends_on = [azurerm_lb_rule.http, time_sleep.rbac]
}
