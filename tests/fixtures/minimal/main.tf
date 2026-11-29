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

variable "fail_on" {
  type    = string
  default = null
}

variable "sleep_ms" {
  type    = number
  default = null
}

variable "tags" {
  type    = map(string)
  default = { env = "test" }
}

provider "apphost" {
  store = var.store
}

resource "apphost_deployment" "main" {
  name     = "main"
  tags     = var.tags
  fail_on  = var.fail_on
  sleep_ms = var.sleep_ms
}
