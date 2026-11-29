# AppHost

AppHost simulates application deployments. It stores them in a local JSON file
so you can exercise Terraform's lifecycle without a hosting account.

From the repository root, build the binary and try the example in a fresh directory:

```sh
cargo build --locked --bin terraform-provider-apphost --target-dir target
plugins="$PWD/target/debug"
work=$(mktemp -d)
cp examples/apphost/main.tf "$work"
cd "$work"
cat > cli.tfrc <<EOF
provider_installation {
  dev_overrides { "terracrab/apphost" = "$plugins" }
  direct {}
}
EOF
export TF_CLI_CONFIG_FILE="$PWD/cli.tfrc"
terraform apply
terraform plan
```

The first apply creates `deployment-1` in `deployments.json`; the next plan
should report no changes. Add a second `volume` block to attach it in place.
Removing an attached volume instead requires replacement. In [`src/provider.rs`](src/provider.rs),
`DeploymentResource::plan` uses `daft` to compare the previous and planned volume
maps and reports the removed key to Terraform. Run `terraform destroy` to remove the deployment.

The Python E2Es build this same binary. `fail_on`, `sleep_ms`, and `APPHOST_SHUTDOWN_LOG`
are test controls for exercising partial failures, cancellation, and shutdown.
