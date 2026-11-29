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

resource "apphost_deployment" "main" {
  name = "main"

  mount {
    path = "/data"
  }

  mount {
    path      = "/cache"
    read_only = true
  }

  volume "data" {
    size = 10
  }

  volume "logs" {
    size = 1
  }
}
