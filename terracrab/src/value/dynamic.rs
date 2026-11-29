use std::fmt;

use rmpv::Value as Msgpack;
use serde::de::{DeserializeOwned, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use super::{
    DYNAMIC, Error, Number, Type, deserializer, equality, from_json, is_wholly_known, serializer,
};

/// A dynamic attribute with its concrete cty type and MessagePack payload.
/// Unlike JSON, it can represent typed nulls, unknowns and partially known collections.
///
/// ```
/// use terracrab::value::{Attr, Dynamic, Type};
///
/// let ids = Dynamic::new(Type::list(Type::String), &[Attr::<String>::Unknown])?;
/// assert!(!ids.is_wholly_known());
/// assert_eq!(ids.decode::<Vec<Attr<String>>>()?, [Attr::Unknown]);
/// # Ok::<(), terracrab::value::Error>(())
/// ```
#[derive(Debug, Clone)]
pub struct Dynamic {
    ty: Type,
    raw: Msgpack,
}

impl Dynamic {
    /// Null with no concrete underlying type, like Go's `types.DynamicNull()`.
    pub fn null() -> Self {
        Self {
            ty: Type::Dynamic,
            raw: Msgpack::Nil,
        }
    }

    /// Unknown with no concrete underlying type, like Go's `types.DynamicUnknown()`.
    pub fn unknown() -> Self {
        Self {
            ty: Type::Dynamic,
            raw: super::unknown(),
        }
    }

    /// Encodes a model as the given type. Use `Attr::Unknown` anywhere in the model.
    pub fn new<T: Serialize + ?Sized>(ty: Type, value: &T) -> Result<Self, Error> {
        let raw = serializer::encode(value, &ty, "")?;
        Self::from_raw(ty, raw)
    }

    pub fn from_json(ty: Type, value: &Json) -> Result<Self, Error> {
        let raw = from_json(value, &ty)?;
        Self::from_raw(ty, raw)
    }

    pub fn ty(&self) -> &Type {
        &self.ty
    }

    pub fn raw(&self) -> &Msgpack {
        &self.raw
    }

    pub fn is_null(&self) -> bool {
        self.ty == Type::Dynamic && self.raw.is_nil()
    }

    pub fn is_unknown(&self) -> bool {
        self.ty == Type::Dynamic && matches!(self.raw, Msgpack::Ext(..))
    }

    /// A known dynamic wrapper may contain a concrete typed null or unknown.
    pub fn is_underlying_value_null(&self) -> bool {
        self.ty != Type::Dynamic && self.raw.is_nil()
    }

    pub fn is_underlying_value_unknown(&self) -> bool {
        self.ty != Type::Dynamic && matches!(self.raw, Msgpack::Ext(..))
    }

    pub fn is_wholly_known(&self) -> bool {
        is_wholly_known(&self.raw)
    }

    pub fn decode<T: DeserializeOwned>(&self) -> Result<T, Error> {
        T::deserialize(deserializer::Deserializer::new(&self.raw, &self.ty))
    }

    /// Returns an error at the first unknown rather than substituting JSON null.
    pub fn to_json(&self) -> Result<Json, Error> {
        self.decode()
    }

    /// Takes a MessagePack payload encoded according to `ty`. With `Type::Dynamic`,
    /// this accepts the cty wire wrapper and recovers the concrete type.
    pub fn from_raw(ty: Type, raw: Msgpack) -> Result<Self, Error> {
        if ty == Type::Dynamic {
            Self::from_wire(raw)
        } else {
            Ok(Self { ty, raw })
        }
    }

    pub(super) fn from_wire(raw: Msgpack) -> Result<Self, Error> {
        if matches!(raw, Msgpack::Nil | Msgpack::Ext(..)) {
            return Ok(Self {
                ty: Type::Dynamic,
                raw,
            });
        }
        let Msgpack::Array(pair) = raw else {
            return Err(invalid_pair());
        };
        let [tag, raw]: [Msgpack; 2] = pair.try_into().map_err(|_| invalid_pair())?;
        let ty = tag_type(&tag)?;
        if ty == Type::Dynamic && !matches!(raw, Msgpack::Nil | Msgpack::Ext(..)) {
            return Err(Error::message(
                "known dynamic value requires a concrete type",
            ));
        }
        Ok(Self { ty, raw })
    }

    pub(super) fn into_parts(self) -> (Type, Msgpack) {
        (self.ty, self.raw)
    }
}

impl Default for Dynamic {
    fn default() -> Self {
        Self::null()
    }
}

/// Only a value with a concrete type needs a type tag.
pub(super) fn wire(ty: &Type, raw: Msgpack) -> Msgpack {
    if *ty == Type::Dynamic {
        raw
    } else {
        Msgpack::Array(vec![Msgpack::Binary(ty.to_json()), raw])
    }
}

pub(super) fn split_wire(raw: &Msgpack) -> Result<(Type, &Msgpack), Error> {
    let [tag, value] = raw.as_array().map(Vec::as_slice).unwrap_or_default() else {
        return Err(invalid_pair());
    };
    Ok((tag_type(tag)?, value))
}

fn invalid_pair() -> Error {
    Error::message("dynamic value must be a [type, value] pair")
}

fn tag_type(tag: &Msgpack) -> Result<Type, Error> {
    let bytes = tag
        .as_slice()
        .ok_or_else(|| Error::message("dynamic value type must be bytes"))?;
    Type::from_json(bytes).map_err(Error::message)
}

impl PartialEq for Dynamic {
    fn eq(&self, other: &Self) -> bool {
        self.ty == other.ty && equality::equivalent(&self.raw, &other.raw, &self.ty)
    }
}

/// What `Dynamic` reads in human readable formats, see [`Stored`].
#[derive(Deserialize)]
struct JsonRepr {
    #[serde(rename = "type")]
    ty: Json,
    value: Json,
}

/// A value in cty's JSON storage format, written straight from msgpack so numbers keep every digit (see
/// [`Number`]'s serialization). Dynamic values are `{"type": ..., "value": ...}`.
struct Stored<'a> {
    raw: &'a Msgpack,
    ty: &'a Type,
}

impl Serialize for Stored<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{Error as _, SerializeMap, SerializeSeq};

        let mismatch = || S::Error::custom(format!("expected {}, got {}", self.ty, self.raw));
        match (self.ty, self.raw) {
            (_, Msgpack::Nil) => serializer.serialize_none(),
            (_, Msgpack::Ext(..)) => Err(S::Error::custom(
                "unknown values can't be stored, use `Dynamic::is_wholly_known`",
            )),
            (Type::Dynamic, raw) => {
                let (ty, value) = split_wire(raw).map_err(S::Error::custom)?;
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("type", &ty.to_json_value())?;
                map.serialize_entry(
                    "value",
                    &Stored {
                        raw: value,
                        ty: &ty,
                    },
                )?;
                map.end()
            }
            (Type::Bool, Msgpack::Boolean(b)) => serializer.serialize_bool(*b),
            (Type::Number, raw) => Number::from_wire(raw)
                .ok_or_else(mismatch)?
                .serialize(serializer),
            (Type::String, Msgpack::String(s)) => {
                serializer.serialize_str(s.as_str().ok_or_else(mismatch)?)
            }
            (Type::List(element) | Type::Set(element), Msgpack::Array(items)) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for raw in items {
                    seq.serialize_element(&Stored { raw, ty: element })?;
                }
                seq.end()
            }
            (Type::Tuple(types), Msgpack::Array(items)) if types.len() == items.len() => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for (raw, ty) in items.iter().zip(types) {
                    seq.serialize_element(&Stored { raw, ty })?;
                }
                seq.end()
            }
            (Type::Map(_) | Type::Object(_), Msgpack::Map(entries)) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (key, raw) in entries {
                    let key = key.as_str().ok_or_else(mismatch)?;
                    let ty = match self.ty {
                        Type::Map(element) => element.as_ref(),
                        Type::Object(fields) => fields.get(key).ok_or_else(mismatch)?,
                        _ => unreachable!("matched a map or object"),
                    };
                    map.serialize_entry(key, &Stored { raw, ty })?;
                }
                map.end()
            }
            _ => Err(mismatch()),
        }
    }
}

impl Serialize for Dynamic {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            use serde::ser::SerializeMap;
            let mut map = serializer.serialize_map(Some(2))?;
            map.serialize_entry("type", &self.ty.to_json_value())?;
            map.serialize_entry(
                "value",
                &Stored {
                    raw: &self.raw,
                    ty: &self.ty,
                },
            )?;
            return map.end();
        }
        if self.ty == Type::Dynamic {
            serializer.serialize_newtype_struct(DYNAMIC, &self.raw)
        } else {
            let tag = Msgpack::Binary(self.ty.to_json());
            serializer.serialize_newtype_struct(DYNAMIC, &(tag, &self.raw))
        }
    }
}

impl<'de> Deserialize<'de> for Dynamic {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        if de.is_human_readable() {
            let repr = JsonRepr::deserialize(de)?;
            let ty = Type::from_json_value(&repr.ty).map_err(serde::de::Error::custom)?;
            return Self::from_json(ty, &repr.value).map_err(serde::de::Error::custom);
        }
        struct WireVisitor;
        impl<'de> Visitor<'de> for WireVisitor {
            type Value = Dynamic;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a cty dynamic value")
            }
            fn visit_newtype_struct<D: serde::Deserializer<'de>>(
                self,
                de: D,
            ) -> Result<Dynamic, D::Error> {
                Dynamic::from_wire(Msgpack::deserialize(de)?).map_err(serde::de::Error::custom)
            }
        }
        de.deserialize_newtype_struct(DYNAMIC, WireVisitor)
    }
}
