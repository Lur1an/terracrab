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

variable "name" {
  type    = string
  default = "alpha"
}

variable "image_source" {
  type    = any
  default = { image = { name = "nginx" } }
}

variable "tags" {
  type    = map(string)
  default = { env = "test" }
}

provider "apphost" {
  store  = var.store
  prefix = "crab-"
}

resource "apphost_deployment" "main" {
  name    = var.name
  enabled = true
  ratio   = 0.25
  tags    = var.tags
  mode    = "safe"
  level   = 1
  source  = var.image_source
  aliases = ["a", "b"]
  zones   = ["us", "eu"]
  secret  = "hunter2"
  extra   = { answer = 42, nested = ["x", "y"] }
  owner   = { name = "ops", email = "ops@example.com" }

  endpoints = [
    { host = "localhost", port = 8080 },
    { host = "example.com" },
  ]

  rule {
    port     = 22
    protocol = "tcp"
  }

  rule {
    port = 53
  }

  limits {
    cpu = 2
  }
}

# Its name is unknown until `main` exists, so planning it sends a (refined) unknown through the whole pipeline.
resource "apphost_deployment" "child" {
  name  = "child-${apphost_deployment.main.id}"
  extra = { id = apphost_deployment.main.id, label = "child" }
}

output "main" {
  value     = apphost_deployment.main
  sensitive = true
}

output "child" {
  value     = apphost_deployment.child
  sensitive = true
}
