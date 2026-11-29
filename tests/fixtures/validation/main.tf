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

# Variables are unknown during `terraform validate`, so this also checks that an unknown provider config is accepted.
provider "apphost" {
  store = var.store
}

resource "apphost_deployment" "invalid" {
  name = ""

  rule {
    port = 22
  }

  rule {
    port = 70000
  }
}
