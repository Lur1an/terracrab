terraform {
  required_providers {
    apphost = {
      source = "terracrab/apphost"
    }
  }
}

variable "store" {
  type = string
}

provider "apphost" {
  store = var.store
}

# Five instances, which Terraform creates in parallel.
resource "apphost_deployment" "many" {
  for_each = toset(["a", "b", "c", "d", "e"])

  name = each.key
  tags = { key = each.key }
}
