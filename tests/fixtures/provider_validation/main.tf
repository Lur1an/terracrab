terraform {
  required_providers {
    apphost = {
      source = "terracrab/apphost"
    }
  }
}

# Set by every test run, but unused here: the provider gets an invalid literal.
variable "store" {
  type = string
}

provider "apphost" {
  store = ""
}

resource "apphost_deployment" "valid" {
  name = "valid"
}
