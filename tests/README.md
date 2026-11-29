# Terraform end-to-end tests

From the repository root:

```sh
devenv shell
cd tests
uv run --locked pytest
uv run --locked pytest test_failures.py -k plan_delete
```

Without devenv, run the same `uv run` commands from `tests/` with Cargo, a C linker, and
Terraform on `PATH` (tested with Terraform 1.17.2). An absent Terraform executable
is a pytest skip; a failed provider build or Terraform command fails the test.
`cargo test --workspace` runs the Rust framework, derive and codec tests separately.

The session fixture in `conftest.py` builds the [AppHost example](../examples/apphost/README.md)
and locates its executable from Cargo's build messages, including with a custom
`CARGO_TARGET_DIR`. Each test copies an HCL fixture to its own pytest temp directory.
`dev_overrides` points Terraform at the built binary, so no registry or `terraform init` is needed.
After a failure, look in that test's temp directory for `terraform.log`, the JSON store and state.

The scenarios cover lifecycle and migration, schema diagnostics, typed unknowns,
numeric precision, computed, write-only and replacing attributes inside nested blocks
and nested attributes, volume replacement plans, errors and partial state, destroy-plan
warnings and refusals, process-group SIGINT, shutdown hooks, provider aliases and parallel
instances. `terraform.py` parses Terraform JSON with decimal precision, including when
a test edits state or the store to simulate drift.
