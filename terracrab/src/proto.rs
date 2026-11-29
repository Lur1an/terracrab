//! Generated gRPC code from the vendored definitions in `proto/`.
//!
//! Every message derives serde (snake_case field names, all fields optional, unknown fields rejected) and
//! `bon::Builder`. `build.rs` attaches the helpers below to enum and bytes fields.

#![allow(clippy::all, clippy::pedantic)]

/// Terraform's provider protocol, version 6 (`proto/tfplugin6.proto`).
pub mod tfplugin6 {
    tonic::include_proto!("tfplugin6");
}

/// go-plugin's internal services (`proto/grpc_*.proto`), which every plugin process serves next to the provider.
pub mod plugin {
    tonic::include_proto!("plugin");
}

include!(concat!(env!("OUT_DIR"), "/proto_enums.rs"));

/// Access to the name table prost generates for every enum, so serde can use names instead of numbers.
pub trait ProtoEnum: Sized + TryFrom<i32> + Into<i32> {
    fn name(&self) -> &'static str;
    fn from_name(name: &str) -> Option<Self>;
}

/// Enum fields (`i32` in prost) as their name, e.g. `"LIST"`. Numbers are accepted too.
pub mod enum_name {
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serializer};

    use super::ProtoEnum;

    pub fn serialize<E: ProtoEnum, S: Serializer>(
        value: &i32,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match E::try_from(*value) {
            Ok(variant) => serializer.serialize_str(variant.name()),
            Err(_) => serializer.serialize_i32(*value),
        }
    }

    pub fn deserialize<'de, E: ProtoEnum, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<i32, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Name(String),
            Number(i32),
        }
        match Repr::deserialize(deserializer)? {
            Repr::Name(name) => E::from_name(&name)
                .map(Into::into)
                .ok_or_else(|| D::Error::custom(format!("unknown enum value {name:?}"))),
            Repr::Number(number) => Ok(number),
        }
    }
}

/// Bytes that hold JSON (attribute types, JSON encoded values) embedded as JSON. Empty bytes are `null`.
pub mod json_bytes {
    use serde::de::Error as _;
    use serde::ser::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use serde_json::Value;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        if bytes.is_empty() {
            return serializer.serialize_none();
        }
        let json: Value = serde_json::from_slice(bytes).map_err(S::Error::custom)?;
        json.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::Null => Ok(Vec::new()),
            json => serde_json::to_vec(&json).map_err(D::Error::custom),
        }
    }
}

/// Opaque bytes as standard base64.
pub mod base64_bytes {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        STANDARD
            .decode(String::deserialize(deserializer)?)
            .map_err(D::Error::custom)
    }

    pub mod option {
        use serde::{Deserialize, Deserializer, Serializer};

        pub fn serialize<S: Serializer>(
            bytes: &Option<Vec<u8>>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match bytes {
                Some(bytes) => super::serialize(bytes, serializer),
                None => serializer.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<Vec<u8>>, D::Error> {
            #[derive(Deserialize)]
            struct Base64(#[serde(with = "super")] Vec<u8>);
            Ok(Option::<Base64>::deserialize(deserializer)?.map(|Base64(bytes)| bytes))
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::tfplugin6::Diagnostic;
    use super::tfplugin6::schema::{Attribute, NestedBlock, nested_block};
    use crate::value::Type;

    #[test]
    fn rejects_unknown_fields() {
        let result = serde_json::from_value::<Diagnostic>(json!({ "summry": "typo" }));
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("unknown field `summry`")
        );
    }

    #[test]
    fn builders() {
        let attribute = Attribute::builder()
            .name("id")
            .r#type(Type::String.to_json())
            .computed(true)
            .build();
        let block = NestedBlock::builder()
            .type_name("rule")
            .nesting(nested_block::NestingMode::List.into())
            .build();
        assert!(attribute.computed && !attribute.required);
        assert_eq!(block.block, None);
    }

    #[test]
    fn enums_by_name_or_number() {
        for nesting in [json!("LIST"), json!(2)] {
            let block: NestedBlock = serde_json::from_value(json!({ "nesting": nesting })).unwrap();
            assert_eq!(block.nesting(), nested_block::NestingMode::List);
        }
    }
}
