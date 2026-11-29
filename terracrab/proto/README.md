# Vendored protocol definitions

Compiled by `build.rs` with `protox`, so no system `protoc` is needed.

| File | Source | Version |
|---|---|---|
| `tfplugin6.proto` | [hashicorp/terraform](https://github.com/hashicorp/terraform/tree/main/docs/plugin-protocol) `docs/plugin-protocol/` | Terraform v1.17.1, protocol 6.11 |
| `grpc_broker.proto`, `grpc_controller.proto`, `grpc_stdio.proto` | [hashicorp/go-plugin](https://github.com/hashicorp/go-plugin/tree/main/internal/plugin) `internal/plugin/` | go-plugin v1.8.0 |

All files are MPL-2.0 (see `LICENSE`).

To update, take `tfplugin6.proto` from a Terraform **release tag**, not `main`; unreleased protocol changes may still
change or be dropped.
