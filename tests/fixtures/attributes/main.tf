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

# Sensitive, deprecated and write-only attributes, and a value the provider warns about.
resource "apphost_deployment" "main" {
  name     = "main"
  secret   = "hunter2"
  legacy   = "old"
  password = "s3cret"
  ratio    = 2
}
