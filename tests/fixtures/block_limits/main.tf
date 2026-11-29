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

# `rule` allows at most 4 blocks.
resource "apphost_deployment" "main" {
  name = "main"

  rule {
    port = 1
  }

  rule {
    port = 2
  }

  rule {
    port = 3
  }

  rule {
    port = 4
  }

  rule {
    port = 5
  }
}
