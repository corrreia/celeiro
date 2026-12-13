# terraform test: plans the example against a mocked Azure, no account needed.

mock_provider "azurerm" {
  mock_data "azurerm_client_config" {
    defaults = {
      tenant_id = "00000000-0000-0000-0000-000000000001"
      object_id = "00000000-0000-0000-0000-000000000002"
    }
  }
  mock_data "azurerm_resource_group" {
    defaults = {
      id       = "/subscriptions/00000000-0000-0000-0000-000000000000/resourceGroups/celeiro"
      location = "westeurope"
    }
  }
}
mock_provider "time" {}

run "plans" {
  command = plan
  variables {
    ssh_public_key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICHVeBPW0+258Oq/Et7rY2W8mn4uLrqYX3DYIcTAf7Kz test"
  }
  assert {
    condition     = output.bucket == "az://celeiro" && startswith(output.kms, "azure-keyvault-key://celeiro-")
    error_message = "the bucket and the key, in a network of its own"
  }
}
