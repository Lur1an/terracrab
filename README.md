# terracrab

Terraform providers in Rust, speaking Terraform's plugin protocol (v6) directly instead of going through HashiCorp's
Go SDK. Schemas, defaults, validators, replacement rules and computed attributes are declared on Rust types with
`#[derive(TfSchema)]` and `#[derive(TfResource)]`.

- `terracrab/`: the framework: plugin handshake and TLS, the gRPC provider service, the cty value codec, schemas.
- `terracrab-derive/`: the derive macros.
- [`examples/apphost/`](examples/apphost/README.md): a runnable provider for simulated application deployments.
- [`tests/`](tests/README.md): pytest scenarios driving the AppHost binary through the real Terraform CLI (AI slop).
