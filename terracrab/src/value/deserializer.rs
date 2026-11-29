//! A serde `Deserializer` over decoded msgpack, guided by the schema [`Type`].
//!
//! Every nested deserializer gets the type and path of the element it reads, so dynamic values can be unwrapped,
//! numbers sent as strings parsed, and errors point at the offending attribute.

use super::{ATTR, DYNAMIC, Error, NUMBER, Number, Type, dynamic};
use rmpv::Value as Msgpack;
use serde::de::value::{StrDeserializer, U32Deserializer};
use serde::de::{
    DeserializeSeed, EnumAccess, IntoDeserializer, MapAccess, SeqAccess, VariantAccess, Visitor,
};
use serde::forward_to_deserialize_any;

pub struct Deserializer<'a> {
    node: &'a Msgpack,
    ty: &'a Type,
    path: String,
}

impl<'a> Deserializer<'a> {
    pub fn new(node: &'a Msgpack, ty: &'a Type) -> Self {
        Self::at(node, ty, String::new())
    }

    fn at(node: &'a Msgpack, ty: &'a Type, path: String) -> Self {
        Self { node, ty, path }
    }

    fn error(&self, message: impl std::fmt::Display) -> Error {
        Error::at(&self.path, message)
    }

    fn unknown_error(&self) -> Error {
        Error::unknown_at(&self.path)
    }

    /// Splits a dynamic value into its concrete type and value.
    fn unwrap_dynamic(&self) -> Result<(Type, &'a Msgpack), Error> {
        dynamic::split_wire(self.node).map_err(|e| e.located(&self.path))
    }

    /// Look through the dynamic type tag when deciding whether a field is present.
    fn payload(&self) -> Result<&'a Msgpack, Error> {
        if self.ty == &Type::Dynamic && self.node.is_array() {
            Ok(self.unwrap_dynamic()?.1)
        } else {
            Ok(self.node)
        }
    }

    /// Hands [`Number`] the digits of a number, whichever way it was encoded.
    fn number<'de, V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        match (self.ty, self.node) {
            (_, Msgpack::Ext(..)) => Err(self.unknown_error()),
            (_, Msgpack::Nil) => visitor.visit_unit(),
            (Type::Dynamic, _) => {
                let (ty, value) = self.unwrap_dynamic()?;
                Deserializer::at(value, &ty, self.path.clone()).number(visitor)
            }
            (Type::Number, node) => match Number::from_wire(node) {
                Some(number) => visitor.visit_str(number.as_str()),
                None => Err(self.error(format!("expected a number, got msgpack {node}"))),
            },
            (ty, _) => Err(self.error(format!("`Number` doesn't fit type {ty}"))),
        }
    }

    fn visit<'de, V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let mismatch = || self.error(format!("expected {}, got msgpack {}", self.ty, self.node));
        match (self.ty, self.node) {
            (_, Msgpack::Ext(..)) => Err(self.unknown_error()),
            (_, Msgpack::Nil) => visitor.visit_unit(),
            (Type::Dynamic, _) => {
                let (ty, value) = self.unwrap_dynamic()?;
                Deserializer::at(value, &ty, self.path.clone()).visit(visitor)
            }
            (Type::Bool, Msgpack::Boolean(b)) => visitor.visit_bool(*b),
            (Type::Number, Msgpack::Integer(i)) => match (i.as_i64(), i.as_u64()) {
                (Some(i), _) => visitor.visit_i64(i),
                (None, Some(u)) => visitor.visit_u64(u),
                (None, None) => unreachable!("msgpack integers fit i64 or u64"),
            },
            (Type::Number, Msgpack::F32(_) | Msgpack::F64(_)) => {
                let f = self.node.as_f64().expect("matched a float");
                // cty sends integers beyond i64 as floats when that's exact; integer targets should still take them.
                if f.fract() == 0.0 {
                    if (i64::MIN as f64..i64::MAX as f64).contains(&f) {
                        return visitor.visit_i64(f as i64);
                    }
                    if (0.0..u64::MAX as f64).contains(&f) {
                        return visitor.visit_u64(f as u64);
                    }
                }
                visitor.visit_f64(f)
            }
            // Numbers too big or too precise for int/float.
            (Type::Number, Msgpack::String(s)) => {
                let s = s
                    .as_str()
                    .ok_or_else(|| self.error("number isn't valid UTF-8"))?;
                let number: Number = s.parse().map_err(|e: Error| e.located(&self.path))?;
                if let Some(i) = number.as_i64() {
                    visitor.visit_i64(i)
                } else if let Some(u) = number.as_u64() {
                    visitor.visit_u64(u)
                } else {
                    // Plain serde types get the nearest f64; `f64` fields check for loss in `deserialize_f64`.
                    match number.to_f64() {
                        f if f.is_finite() => visitor.visit_f64(f),
                        _ => Err(self.error(format!(
                            "{s} is out of range; use `terracrab::value::Number`"
                        ))),
                    }
                }
            }
            (Type::String, Msgpack::String(s)) => visitor.visit_str(
                s.as_str()
                    .ok_or_else(|| self.error("string isn't valid UTF-8"))?,
            ),
            (Type::String, Msgpack::Binary(bytes)) => {
                visitor.visit_str(std::str::from_utf8(bytes).map_err(|e| self.error(e))?)
            }
            (Type::List(element) | Type::Set(element), Msgpack::Array(items)) => {
                visitor.visit_seq(Seq {
                    items: items.iter(),
                    types: Types::Same(element),
                    index: 0,
                    path: &self.path,
                })
            }
            (Type::Tuple(types), Msgpack::Array(items)) => {
                if types.len() != items.len() {
                    return Err(self.error(format!(
                        "expected {} tuple elements, got {}",
                        types.len(),
                        items.len()
                    )));
                }
                visitor.visit_seq(Seq {
                    items: items.iter(),
                    types: Types::Each(types),
                    index: 0,
                    path: &self.path,
                })
            }
            (Type::Map(_) | Type::Object(_), Msgpack::Map(entries)) => visitor.visit_map(Map {
                entries: entries.iter(),
                ty: self.ty,
                value: None,
                path: &self.path,
            }),
            _ => Err(mismatch()),
        }
    }
}

impl<'de> serde::Deserializer<'de> for Deserializer<'_> {
    type Error = Error;

    fn is_human_readable(&self) -> bool {
        false
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let path = self.path.clone();
        self.visit(visitor).map_err(|e| e.located(&path))
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        if self.ty == &Type::Dynamic
            && let Msgpack::Array(_) = self.node
        {
            let (ty, value) = self.unwrap_dynamic()?;
            return Deserializer::at(value, &ty, self.path).deserialize_f64(visitor);
        }
        if self.ty != &Type::Number || self.node.is_nil() || matches!(self.node, Msgpack::Ext(..)) {
            return self.deserialize_any(visitor);
        }
        let value = self
            .node
            .as_f64()
            .or_else(|| self.node.as_str()?.parse().ok());
        if let Some(f) = value
            && f.is_finite()
            && super::equality::equivalent(self.node, &Msgpack::F64(f), &Type::Number)
        {
            return visitor.visit_f64(f);
        }
        Err(self.error(
            "number does not fit f64 without loss; use `terracrab::value::Number` for exact values",
        ))
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        let path = self.path.clone();
        match self.node {
            Msgpack::Nil => visitor.visit_none(),
            Msgpack::Ext(..) => Err(self.unknown_error()),
            _ => visitor.visit_some(self),
        }
        .map_err(|e| e.located(&path))
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Error> {
        let path = self.path.clone();
        let result = match name {
            // Only an unwrapped unknown makes the attribute itself unknown.
            // A type tag means the dynamic wrapper is known, even around null or unknown.
            ATTR => match self.node {
                Msgpack::Ext(..) => visitor.visit_unit(),
                Msgpack::Nil => {
                    visitor.visit_newtype_struct(serde::de::value::UnitDeserializer::<Error>::new())
                }
                _ => visitor.visit_newtype_struct(self),
            },
            DYNAMIC => visitor
                .visit_newtype_struct(dynamic::wire(self.ty, self.node.clone()))
                .map_err(|e| self.error(e)),
            NUMBER => self.number(visitor),
            _ => visitor.visit_newtype_struct(self),
        };
        result.map_err(|e| e.located(&path))
    }

    /// Unit enums from strings (variant names) or numbers (variant indices), enums with data from an object with
    /// one attribute per variant, of which exactly one is set.
    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let path = self.path.clone();
        let result = match (self.ty, self.node) {
            (_, Msgpack::Ext(..)) => Err(self.unknown_error()),
            (Type::Dynamic, Msgpack::Array(_)) => {
                let (ty, value) = self.unwrap_dynamic()?;
                Deserializer::at(value, &ty, self.path.clone())
                    .deserialize_enum(name, variants, visitor)
            }
            (Type::String, Msgpack::String(s)) => {
                let s = s
                    .as_str()
                    .ok_or_else(|| self.error("string isn't valid UTF-8"))?;
                let variant: StrDeserializer<'_, Error> = s.into_deserializer();
                visitor.visit_enum(variant)
            }
            (Type::Number, Msgpack::Integer(i)) => {
                let index = i
                    .as_u64()
                    .and_then(|i| u32::try_from(i).ok())
                    .ok_or_else(|| self.error(format!("{i} isn't a variant index")))?;
                let variant: U32Deserializer<Error> = index.into_deserializer();
                visitor.visit_enum(variant)
            }
            (Type::Object(attributes), Msgpack::Map(entries)) => {
                let mut selected = None;
                let mut known = 0;
                let mut unknown = 0;
                for (name, value) in entries {
                    let name = name
                        .as_str()
                        .ok_or_else(|| self.error("attribute names must be strings"))?;
                    let ty = attributes
                        .get(name)
                        .ok_or_else(|| self.error(format!("unexpected attribute {name:?}")))?;
                    let path = format!("{}.{name}", self.path);
                    match Deserializer::at(value, ty, path.clone()).payload()? {
                        Msgpack::Nil => continue,
                        Msgpack::Ext(..) => unknown += 1,
                        _ => known += 1,
                    }
                    selected = Some(Variant {
                        name,
                        value,
                        ty,
                        path,
                    });
                }
                if known + unknown != 1 {
                    if known <= 1 && unknown > 0 {
                        return Err(self.unknown_error());
                    }
                    let names: Vec<_> = attributes.keys().map(String::as_str).collect();
                    return Err(
                        self.error(format!("exactly one of {} must be set", names.join(", ")))
                    );
                }
                visitor.visit_enum(selected.expect("exactly one non-null variant"))
            }
            _ => Err(self.error(format!(
                "expected an enum as {}, got {}",
                self.ty, self.node
            ))),
        };
        result.map_err(|e| e.located(&path))
    }

    /// Skipped fields may hold anything, unknowns included.
    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Error> {
        visitor.visit_unit()
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 char str string
        bytes byte_buf unit unit_struct seq tuple tuple_struct map struct identifier
    }
}

enum Types<'a> {
    Same(&'a Type),
    Each(&'a [Type]),
}

struct Seq<'a, 'p> {
    items: std::slice::Iter<'a, Msgpack>,
    types: Types<'a>,
    index: usize,
    path: &'p str,
}

impl<'de> SeqAccess<'de> for Seq<'_, '_> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        let Some(item) = self.items.next() else {
            return Ok(None);
        };
        let ty = match self.types {
            Types::Same(ty) => ty,
            Types::Each(types) => &types[self.index],
        };
        let path = format!("{}[{}]", self.path, self.index);
        self.index += 1;
        seed.deserialize(Deserializer::at(item, ty, path)).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.items.len())
    }
}

struct Map<'a, 'p> {
    entries: std::slice::Iter<'a, (Msgpack, Msgpack)>,
    ty: &'a Type,
    /// Value and path of the entry whose key was just read.
    value: Option<(&'a Msgpack, &'a Type, String)>,
    path: &'p str,
}

impl<'de> MapAccess<'de> for Map<'_, '_> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        let key = key
            .as_str()
            .ok_or_else(|| Error::at(self.path, format!("keys must be strings, got {key}")))?;
        let (ty, path) = match self.ty {
            Type::Map(element) => (&**element, format!("{}[{key:?}]", self.path)),
            Type::Object(attributes) => {
                let ty = attributes
                    .get(key)
                    .ok_or_else(|| Error::at(self.path, format!("unexpected attribute {key:?}")))?;
                (ty, format!("{}.{key}", self.path))
            }
            _ => unreachable!("maps are only read for map and object types"),
        };
        self.value = Some((value, ty, path));
        let key: StrDeserializer<'_, Error> = key.into_deserializer();
        seed.deserialize(key).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Error> {
        let (value, ty, path) = self
            .value
            .take()
            .expect("next_value_seed after next_key_seed");
        seed.deserialize(Deserializer::at(value, ty, path))
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.entries.len())
    }
}

/// The one set variant of an enum with data.
struct Variant<'a> {
    name: &'a str,
    value: &'a Msgpack,
    ty: &'a Type,
    path: String,
}

impl<'de, 'a> EnumAccess<'de> for Variant<'a> {
    type Error = Error;
    type Variant = Self;

    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self), Error> {
        let name: StrDeserializer<'_, Error> = self.name.into_deserializer();
        Ok((seed.deserialize(name)?, self))
    }
}

impl<'de> VariantAccess<'de> for Variant<'_> {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        Err(Error::at(
            &self.path,
            "unit variants can't be set in an enum with data",
        ))
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Error> {
        seed.deserialize(Deserializer::at(self.value, self.ty, self.path))
    }

    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value, Error> {
        serde::Deserializer::deserialize_seq(
            Deserializer::at(self.value, self.ty, self.path),
            visitor,
        )
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        serde::Deserializer::deserialize_map(
            Deserializer::at(self.value, self.ty, self.path),
            visitor,
        )
    }
}
