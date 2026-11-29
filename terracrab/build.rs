// Compiles the vendored protocol definitions with `protox` (pure Rust), so neither local builds nor `cross` need a
// system `protoc`.
//
// Every message also derives serde and `bon::Builder`, so values like schemas can be written as
// `json_value!({ ... })` or `Schema::builder()...build()`. Fields that serde would render unreadably get helpers from
// `src/proto.rs`, picked here by walking the descriptors:
// - enum fields (`i32` in prost) as the enum's name, e.g. `"nesting": "LIST"`;
// - bytes holding JSON (`type`, `json`) as embedded JSON, e.g. `"type": ["list", "string"]`;
// - other bytes as base64.

use heck::{ToSnakeCase, ToUpperCamelCase};
use prost_types::field_descriptor_proto::{Label, Type};
use prost_types::{DescriptorProto, FileDescriptorSet};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let files = [
        "proto/tfplugin6.proto",
        "proto/grpc_controller.proto",
        "proto/grpc_stdio.proto",
        "proto/grpc_broker.proto",
    ];
    for file in files {
        println!("cargo:rerun-if-changed={file}");
    }

    let descriptors = protox::compile(files, ["proto"])?;

    let mut config = tonic_prost_build::configure()
        .build_client(false)
        .build_server(true)
        // Well-known types (`Timestamp`, `Empty`) come from `pbjson-types`, which has serde support.
        .compile_well_known_types(true)
        .extern_path(".google.protobuf", "::pbjson_types")
        .type_attribute(".", "#[derive(serde::Serialize, serde::Deserialize)]")
        .message_attribute(
            ".",
            "#[derive(bon::Builder)] #[builder(on(::prost::alloc::string::String, into), on(_, default))] \
             #[serde(default, deny_unknown_fields)]",
        )
        // Oneof variants, e.g. `{ "attribute_name": "rule" }`.
        .enum_attribute(".", "#[serde(rename_all = \"snake_case\")]");

    let mut enum_impls = String::new();
    for (path, attribute) in field_attributes(&descriptors, &mut enum_impls) {
        config = config.field_attribute(path, attribute);
    }
    config.compile_fds(descriptors)?;

    let out_dir = std::env::var("OUT_DIR")?;
    std::fs::write(format!("{out_dir}/proto_enums.rs"), enum_impls)?;
    Ok(())
}

/// Serde helper attributes for every enum and bytes field, plus `ProtoEnum` impls for every enum.
fn field_attributes(
    descriptors: &FileDescriptorSet,
    enum_impls: &mut String,
) -> Vec<(String, String)> {
    let mut attributes = Vec::new();
    for file in &descriptors.file {
        let package = file.package();
        if package == "google.protobuf" {
            continue;
        }
        let module = format!("crate::proto::{}", package.to_snake_case());
        for enum_type in &file.enum_type {
            push_enum_impl(
                enum_impls,
                &format!("{module}::{}", enum_type.name().to_upper_camel_case()),
            );
        }
        for message in &file.message_type {
            walk_message(
                message,
                &format!(".{package}"),
                &module,
                &mut attributes,
                enum_impls,
            );
        }
    }
    attributes
}

fn walk_message(
    message: &DescriptorProto,
    proto_parent: &str,
    rust_parent: &str,
    attributes: &mut Vec<(String, String)>,
    enum_impls: &mut String,
) {
    let proto_path = format!("{proto_parent}.{}", message.name());
    // prost puts nested types in a module named after the message.
    let rust_module = format!("{rust_parent}::{}", message.name().to_snake_case());

    for enum_type in &message.enum_type {
        push_enum_impl(
            enum_impls,
            &format!("{rust_module}::{}", enum_type.name().to_upper_camel_case()),
        );
    }

    for field in &message.field {
        let repeated = field.label() == Label::Repeated;
        let optional = field.proto3_optional();
        let helper = match field.r#type() {
            Type::Enum => {
                assert!(
                    !repeated && !optional,
                    "{proto_path}.{}: unsupported enum field",
                    field.name()
                );
                let ty = rust_type_path(field.type_name());
                format!(
                    "serialize_with = \"crate::proto::enum_name::serialize::<{ty}, _>\", \
                     deserialize_with = \"crate::proto::enum_name::deserialize::<{ty}, _>\""
                )
            }
            Type::Bytes if matches!(field.name(), "type" | "json") => {
                assert!(
                    !repeated && !optional,
                    "{proto_path}.{}: unsupported JSON field",
                    field.name()
                );
                "with = \"crate::proto::json_bytes\"".to_owned()
            }
            Type::Bytes if optional => "with = \"crate::proto::base64_bytes::option\"".to_owned(),
            Type::Bytes => {
                assert!(
                    !repeated,
                    "{proto_path}.{}: unsupported repeated bytes",
                    field.name()
                );
                "with = \"crate::proto::base64_bytes\"".to_owned()
            }
            _ => continue,
        };
        attributes.push((
            format!("{proto_path}.{}", field.name()),
            format!("#[serde({helper})]"),
        ));
    }

    for nested in &message.nested_type {
        walk_message(nested, &proto_path, &rust_module, attributes, enum_impls);
    }
}

/// `.tfplugin6.Schema.NestedBlock.NestingMode` → `crate::proto::tfplugin6::schema::nested_block::NestingMode`.
fn rust_type_path(proto_type: &str) -> String {
    let mut parts: Vec<_> = proto_type.trim_start_matches('.').split('.').collect();
    let name = parts.pop().expect("type name").to_upper_camel_case();
    let modules: Vec<_> = parts.iter().map(|p| p.to_snake_case()).collect();
    format!("crate::proto::{}::{name}", modules.join("::"))
}

fn push_enum_impl(out: &mut String, path: &str) {
    out.push_str(&format!(
        "impl crate::proto::ProtoEnum for {path} {{\n    \
         fn name(&self) -> &'static str {{ self.as_str_name() }}\n    \
         fn from_name(name: &str) -> Option<Self> {{ Self::from_str_name(name) }}\n}}\n"
    ));
}
