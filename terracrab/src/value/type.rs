//! cty types, as used in schemas and to guide encoding and decoding of values.

use std::collections::BTreeMap;
use std::fmt;

use eyre::{WrapErr, bail};
use serde_json::{Value as Json, json};

use crate::proto::tfplugin6::Schema;
use crate::proto::tfplugin6::schema::{self, nested_block, object};

/// A cty type, mirroring the JSON type syntax Terraform uses in schemas (`"string"`, `["list", "string"]`, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    Bool,
    Number,
    String,
    /// `DynamicPseudoType`: the concrete type is only known at runtime and is sent along with the value.
    Dynamic,
    List(Box<Type>),
    Set(Box<Type>),
    Map(Box<Type>),
    Object(BTreeMap<String, Type>),
    Tuple(Vec<Type>),
}

impl Type {
    pub fn list(element: Type) -> Self {
        Self::List(Box::new(element))
    }

    pub fn set(element: Type) -> Self {
        Self::Set(Box::new(element))
    }

    pub fn map(element: Type) -> Self {
        Self::Map(Box::new(element))
    }

    pub fn object<K: Into<String>>(attributes: impl IntoIterator<Item = (K, Type)>) -> Self {
        Self::Object(attributes.into_iter().map(|(k, t)| (k.into(), t)).collect())
    }

    /// Parses the JSON type syntax used in `Schema.Attribute.type`.
    pub fn from_json(json: &[u8]) -> eyre::Result<Self> {
        Self::from_json_value(&serde_json::from_slice(json)?)
    }

    pub fn from_json_value(json: &Json) -> eyre::Result<Self> {
        let parse_all = |types: &[Json]| {
            types
                .iter()
                .map(Self::from_json_value)
                .collect::<eyre::Result<Vec<_>>>()
        };
        Ok(match json {
            Json::String(primitive) => match primitive.as_str() {
                "bool" => Self::Bool,
                "number" => Self::Number,
                "string" => Self::String,
                "dynamic" => Self::Dynamic,
                other => bail!("unknown primitive type {other:?}"),
            },
            Json::Array(parts) => match parts.as_slice() {
                [Json::String(kind), element] if kind == "list" => {
                    Self::list(Self::from_json_value(element)?)
                }
                [Json::String(kind), element] if kind == "set" => {
                    Self::set(Self::from_json_value(element)?)
                }
                [Json::String(kind), element] if kind == "map" => {
                    Self::map(Self::from_json_value(element)?)
                }
                [Json::String(kind), Json::Array(elements)] if kind == "tuple" => {
                    Self::Tuple(parse_all(elements)?)
                }
                // A third element lists optional attributes, which only matters for type constraints, not values.
                [Json::String(kind), Json::Object(attributes), ..]
                    if kind == "object" && parts.len() <= 3 =>
                {
                    Self::Object(
                        attributes
                            .iter()
                            .map(|(name, ty)| Ok((name.clone(), Self::from_json_value(ty)?)))
                            .collect::<eyre::Result<_>>()?,
                    )
                }
                _ => bail!("invalid type {json}"),
            },
            _ => bail!("invalid type {json}"),
        })
    }

    pub fn to_json_value(&self) -> Json {
        match self {
            Self::Bool => json!("bool"),
            Self::Number => json!("number"),
            Self::String => json!("string"),
            Self::Dynamic => json!("dynamic"),
            Self::List(element) => json!(["list", element.to_json_value()]),
            Self::Set(element) => json!(["set", element.to_json_value()]),
            Self::Map(element) => json!(["map", element.to_json_value()]),
            Self::Object(attributes) => {
                let attributes: serde_json::Map<_, _> = attributes
                    .iter()
                    .map(|(name, ty)| (name.clone(), ty.to_json_value()))
                    .collect();
                json!(["object", attributes])
            }
            Self::Tuple(elements) => json!([
                "tuple",
                elements.iter().map(Self::to_json_value).collect::<Vec<_>>()
            ]),
        }
    }

    /// The JSON type syntax as bytes, as used in `Schema.Attribute.type` and dynamic values.
    pub fn to_json(&self) -> Vec<u8> {
        self.to_json_value().to_string().into_bytes()
    }

    /// The object type of a whole resource/provider schema: attributes plus nested blocks.
    pub fn implied_by(schema: &Schema) -> eyre::Result<Self> {
        match &schema.block {
            Some(block) => Self::implied_by_block(block),
            None => Ok(Self::Object(BTreeMap::new())),
        }
    }

    pub fn implied_by_block(block: &schema::Block) -> eyre::Result<Self> {
        let mut attributes = BTreeMap::new();
        for attribute in &block.attributes {
            let ty = Self::implied_by_attribute(attribute)
                .wrap_err_with(|| format!("attribute {:?}", attribute.name))?;
            attributes.insert(attribute.name.clone(), ty);
        }
        for nested in &block.block_types {
            attributes.insert(
                nested.type_name.clone(),
                Self::implied_by_nested_block(nested)?,
            );
        }
        Ok(Self::Object(attributes))
    }

    /// The type of a nested block's value: an object, or a collection of them.
    pub(crate) fn implied_by_nested_block(nested: &schema::NestedBlock) -> eyre::Result<Self> {
        let inner = match &nested.block {
            Some(block) => Self::implied_by_block(block)?,
            None => Self::Object(BTreeMap::new()),
        };
        Ok(match nested_block::NestingMode::try_from(nested.nesting) {
            Ok(nested_block::NestingMode::Single | nested_block::NestingMode::Group) => inner,
            Ok(nested_block::NestingMode::List) => Self::list(inner),
            Ok(nested_block::NestingMode::Set) => Self::set(inner),
            Ok(nested_block::NestingMode::Map) => Self::map(inner),
            _ => bail!(
                "block {:?}: invalid nesting mode {}",
                nested.type_name,
                nested.nesting
            ),
        })
    }

    pub(crate) fn implied_by_attribute(attribute: &schema::Attribute) -> eyre::Result<Self> {
        let Some(nested) = &attribute.nested_type else {
            return Self::from_json(&attribute.r#type);
        };
        let inner = Self::Object(
            nested
                .attributes
                .iter()
                .map(|a| Ok((a.name.clone(), Self::implied_by_attribute(a)?)))
                .collect::<eyre::Result<_>>()?,
        );
        Ok(match object::NestingMode::try_from(nested.nesting) {
            Ok(object::NestingMode::Single) => inner,
            Ok(object::NestingMode::List) => Self::list(inner),
            Ok(object::NestingMode::Set) => Self::set(inner),
            Ok(object::NestingMode::Map) => Self::map(inner),
            _ => bail!("invalid nesting mode {}", nested.nesting),
        })
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_json_value())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_roundtrip() {
        let ty = Type::object([
            ("a", Type::list(Type::String)),
            ("b", Type::map(Type::Number)),
            ("c", Type::Tuple(vec![Type::Bool, Type::Dynamic])),
            ("d", Type::set(Type::object([("x", Type::String)]))),
        ]);
        assert_eq!(Type::from_json(&ty.to_json()).unwrap(), ty);
        // Optional attribute markers are accepted and ignored.
        let optional = Type::from_json(br#"["object",{"a":"string"},["a"]]"#).unwrap();
        assert_eq!(optional, Type::object([("a", Type::String)]));
    }
}
