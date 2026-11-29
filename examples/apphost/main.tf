terraform {
  required_providers {
    apphost = {
      source = "terracrab/apphost"
    }
  }
}

provider "apphost" {
  store = "deployments.json"
}

resource "apphost_deployment" "api" {
  name   = "api"
  region = "eu"
  size   = 2
  source = { image = { name = "nginx" } }

  volume "logs" {
    size = 1
  }
}

output "deployment_id" {
  value = apphost_deployment.api.id
}
