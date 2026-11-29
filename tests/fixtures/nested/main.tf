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

variable "rules" {
  type = list(object({
    port     = number
    protocol = optional(string)
    token    = optional(string)
  }))
  default = [
    { port = 22, protocol = "tcp", token = "abcd" },
    { port = 53 },
  ]
}

variable "endpoints" {
  type = list(object({
    host = string
    port = optional(number)
  }))
  default = [{ host = "localhost", port = 8080 }]
}

provider "apphost" {
  store = var.store
}

# Computed, write-only and `requires_replace` attributes inside `rule` blocks and the `endpoints` nested attribute.
resource "apphost_deployment" "main" {
  name      = "main"
  endpoints = var.endpoints

  dynamic "rule" {
    for_each = var.rules
    content {
      port     = rule.value.port
      protocol = rule.value.protocol
      token    = rule.value.token
    }
  }
}
