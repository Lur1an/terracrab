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

resource "apphost_deployment" "first" {
  name = "first"
}

# Configured with a value that's unknown until `first` exists.
provider "apphost" {
  alias = "second"
  store = "${var.store}.${apphost_deployment.first.id}"
}

resource "apphost_deployment" "second" {
  provider = apphost.second
  name     = "second"
}
