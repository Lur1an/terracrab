//! A serde `Serializer` producing msgpack, guided by the schema [`Type`].
//!
//! Objects always get every attribute of their type (missing ones as null), fields that aren't part of the schema
//! are rejected, and dynamic attributes are wrapped as `[type, value]`. Mismatches report the attribute path.

use std::collections::BTreeMap;

use rmpv::Value as Msgpack;
use serde::Serialize;
use serde::ser::{
    SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
    SerializeTupleStruct,
};
use serde_json::Value as Json;

use super::{DYNAMIC, Dynamic, Error, NUMBER, Number, Type, UNKNOWN, dynamic, unknown};

/// Encodes `value` as `ty`; dynamic slots infer a concrete type while visiting each value.
pub fn encode<T: Serialize + ?Sized>(value: &T, ty: &Type, path: &str) -> Result<Msgpack, Error> {
    value
        .serialize(Serializer { ty, path })
        .map_err(|e| e.located(path))
}

struct Serializer<'a> {
    ty: &'a Type,
    path: &'a str,
}

impl<'a> Serializer<'a> {
    fn mismatch(&self, kind: &str) -> Error {
        Error::at(self.path, format!("{kind} doesn't match type {}", self.ty))
    }

    fn primitive(&self, expected: &Type, kind: &str, value: Msgpack) -> Result<Msgpack, Error> {
        if self.ty == &Type::Dynamic {
            Ok(dynamic::wire(expected, value))
        } else if self.ty == expected {
            Ok(value)
        } else {
            Err(self.mismatch(kind))
        }
    }

    fn seq(self, kind: &str, len: Option<usize>) -> Result<Seq<'a>, Error> {
        match self.ty {
            Type::List(_) | Type::Set(_) | Type::Tuple(_) | Type::Dynamic => Ok(Seq {
                ty: self.ty,
                items: Vec::with_capacity(len.unwrap_or_default()),
                path: self.path,
            }),
            _ => Err(self.mismatch(kind)),
        }
    }

    /// The type and path of an enum variant's attribute.
    fn variant(&self, variant: &str) -> Result<(&'a Type, String), Error> {
        match self.ty {
            Type::Dynamic => Ok((&Type::Dynamic, format!("{}.{variant}", self.path))),
            Type::Object(attributes) => attributes
                .get(variant)
                .map(|ty| (ty, format!("{}.{variant}", self.path)))
                .ok_or_else(|| {
                    Error::at(
                        self.path,
                        format!("variant {variant:?} isn't part of the schema"),
                    )
                }),
            _ => Err(self.mismatch("enum variant with data")),
        }
    }

    fn object(self, kind: &str) -> Result<Object<'a>, Error> {
        match self.ty {
            Type::Map(_) | Type::Object(_) | Type::Dynamic => Ok(Object {
                ty: self.ty,
                entries: BTreeMap::new(),
                key: None,
                path: self.path.to_owned(),
            }),
            _ => Err(self.mismatch(kind)),
        }
    }
}

impl<'a> serde::Serializer for Serializer<'a> {
    fn is_human_readable(&self) -> bool {
        false
    }
    type Ok = Msgpack;
    type Error = Error;
    type SerializeSeq = Seq<'a>;
    type SerializeTuple = Seq<'a>;
    type SerializeTupleStruct = Seq<'a>;
    type SerializeTupleVariant = TupleVariant<'a>;
    type SerializeMap = Object<'a>;
    type SerializeStruct = Object<'a>;
    type SerializeStructVariant = StructVariant<'a>;

    fn serialize_bool(self, v: bool) -> Result<Msgpack, Error> {
        self.primitive(&Type::Bool, "bool", Msgpack::Boolean(v))
    }

    fn serialize_i8(self, v: i8) -> Result<Msgpack, Error> {
        self.serialize_i64(v.into())
    }

    fn serialize_i16(self, v: i16) -> Result<Msgpack, Error> {
        self.serialize_i64(v.into())
    }

    fn serialize_i32(self, v: i32) -> Result<Msgpack, Error> {
        self.serialize_i64(v.into())
    }

    fn serialize_i64(self, v: i64) -> Result<Msgpack, Error> {
        self.primitive(&Type::Number, "number", Msgpack::from(v))
    }

    fn serialize_u8(self, v: u8) -> Result<Msgpack, Error> {
        self.serialize_u64(v.into())
    }

    fn serialize_u16(self, v: u16) -> Result<Msgpack, Error> {
        self.serialize_u64(v.into())
    }

    fn serialize_u32(self, v: u32) -> Result<Msgpack, Error> {
        self.serialize_u64(v.into())
    }

    fn serialize_u64(self, v: u64) -> Result<Msgpack, Error> {
        self.primitive(&Type::Number, "number", Msgpack::from(v))
    }

    fn serialize_f32(self, v: f32) -> Result<Msgpack, Error> {
        self.serialize_f64(v.into())
    }

    fn serialize_f64(self, v: f64) -> Result<Msgpack, Error> {
        if !v.is_finite() {
            return Err(Error::at(
                self.path,
                format!("{v} can't be sent to Terraform"),
            ));
        }
        self.primitive(&Type::Number, "number", Msgpack::F64(v))
    }

    fn serialize_char(self, v: char) -> Result<Msgpack, Error> {
        self.serialize_str(v.encode_utf8(&mut [0; 4]))
    }

    fn serialize_str(self, v: &str) -> Result<Msgpack, Error> {
        self.primitive(&Type::String, "string", Msgpack::from(v))
    }

    fn serialize_bytes(self, _v: &[u8]) -> Result<Msgpack, Error> {
        Err(self.mismatch("bytes"))
    }

    fn serialize_none(self) -> Result<Msgpack, Error> {
        Ok(Msgpack::Nil)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Msgpack, Error> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<Msgpack, Error> {
        Ok(Msgpack::Nil)
    }

    fn serialize_unit_struct(self, name: &'static str) -> Result<Msgpack, Error> {
        Ok(if name == UNKNOWN {
            unknown()
        } else {
            Msgpack::Nil
        })
    }

    /// Enums with unit variants become strings.
    /// Unit variants become their name, or their index for number typed enums (`#[tf(number)]`).
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        index: u32,
        variant: &'static str,
    ) -> Result<Msgpack, Error> {
        match self.ty {
            Type::Number => Ok(Msgpack::from(index)),
            _ => self.serialize_str(variant),
        }
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<Msgpack, Error> {
        if name == DYNAMIC {
            if self.ty == &Type::Dynamic {
                return rmpv::ext::to_value(value).map_err(Error::message);
            }
            return Err(Error::at(
                self.path,
                format!("`Dynamic` doesn't fit type {}", self.ty),
            ));
        }
        if name == NUMBER {
            let Ok(Json::String(digits)) = serde_json::to_value(value) else {
                return Err(self.mismatch("number"));
            };
            let number: Number = digits.parse().map_err(|e: Error| e.located(self.path))?;
            return self.primitive(&Type::Number, "number", number.wire());
        }
        value.serialize(self)
    }

    /// The variant's attribute of the enum's object, all other variants null.
    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Msgpack, Error> {
        let (ty, path) = self.variant(variant)?;
        let value = encode(value, ty, &path)?;
        variant_object(self.ty, variant, value)
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Seq<'a>, Error> {
        self.seq("sequence", len)
    }

    fn serialize_tuple(self, len: usize) -> Result<Seq<'a>, Error> {
        self.seq("tuple", Some(len))
    }

    fn serialize_tuple_struct(self, _name: &'static str, len: usize) -> Result<Seq<'a>, Error> {
        self.seq("tuple struct", Some(len))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, Error> {
        if self.ty != &Type::Dynamic {
            return Err(self.mismatch("enum variant with data"));
        }
        Ok(TupleVariant {
            variant,
            seq: self.seq("tuple variant", Some(len))?,
        })
    }

    fn serialize_map(self, _len: Option<usize>) -> Result<Object<'a>, Error> {
        self.object("map")
    }

    fn serialize_struct(self, _name: &'static str, _len: usize) -> Result<Object<'a>, Error> {
        self.object("struct")
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<StructVariant<'a>, Error> {
        let (ty, path) = self.variant(variant)?;
        let fields = match ty {
            Type::Object(_) | Type::Dynamic => Object {
                ty,
                entries: BTreeMap::new(),
                key: None,
                path,
            },
            _ => {
                return Err(Error::at(
                    &path,
                    format!("struct variant doesn't match type {ty}"),
                ));
            }
        };
        Ok(StructVariant {
            outer: self.ty,
            variant,
            fields,
        })
    }
}

/// Builds the object of a struct variant, then wraps it like a newtype variant.
struct StructVariant<'a> {
    outer: &'a Type,
    variant: &'static str,
    fields: Object<'a>,
}

impl SerializeStructVariant for StructVariant<'_> {
    type Ok = Msgpack;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        self.fields.insert(key.to_owned(), value)
    }

    fn end(self) -> Result<Msgpack, Error> {
        let value = self.fields.finish()?;
        variant_object(self.outer, self.variant, value)
    }
}

/// An enum's object: the variant's attribute set to `value`, every other variant null.
fn variant_object(ty: &Type, variant: &str, value: Msgpack) -> Result<Msgpack, Error> {
    if ty == &Type::Dynamic {
        let (ty, raw) = Dynamic::from_wire(value)?.into_parts();
        return Ok(dynamic::wire(
            &Type::object([(variant, ty)]),
            Msgpack::Map(vec![(variant.into(), raw)]),
        ));
    }
    let Type::Object(attributes) = ty else {
        unreachable!("checked by Serializer::variant");
    };
    let mut value = Some(value);
    Ok(Msgpack::Map(
        attributes
            .keys()
            .map(|name| {
                let value = if name == variant { value.take() } else { None };
                (Msgpack::from(name.as_str()), value.unwrap_or(Msgpack::Nil))
            })
            .collect(),
    ))
}

struct TupleVariant<'a> {
    variant: &'static str,
    seq: Seq<'a>,
}

impl serde::ser::SerializeTupleVariant for TupleVariant<'_> {
    type Ok = Msgpack;
    type Error = Error;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.seq.push(value)
    }
    fn end(self) -> Result<Msgpack, Error> {
        variant_object(&Type::Dynamic, self.variant, self.seq.finish()?)
    }
}

struct Seq<'a> {
    ty: &'a Type,
    items: Vec<Msgpack>,
    path: &'a str,
}

impl Seq<'_> {
    fn push<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        let index = self.items.len();
        let element = match self.ty {
            Type::Dynamic => &Type::Dynamic,
            Type::List(element) | Type::Set(element) => &**element,
            Type::Tuple(types) => types.get(index).ok_or_else(|| {
                Error::at(
                    self.path,
                    format!(
                        "more than the {} tuple elements of {}",
                        types.len(),
                        self.ty
                    ),
                )
            })?,
            _ => unreachable!("sequences are only built for list, set and tuple types"),
        };
        self.items
            .push(encode(value, element, &format!("{}[{index}]", self.path))?);
        Ok(())
    }

    fn finish(self) -> Result<Msgpack, Error> {
        if self.ty == &Type::Dynamic {
            let mut types = Vec::with_capacity(self.items.len());
            let mut items = Vec::with_capacity(self.items.len());
            for item in self.items {
                let (ty, raw) = Dynamic::from_wire(item)?.into_parts();
                types.push(ty);
                items.push(raw);
            }
            return Ok(dynamic::wire(&Type::Tuple(types), Msgpack::Array(items)));
        }
        if let Type::Tuple(types) = self.ty
            && types.len() != self.items.len()
        {
            return Err(Error::at(
                self.path,
                format!(
                    "expected {} tuple elements, got {}",
                    types.len(),
                    self.items.len()
                ),
            ));
        }
        if let Type::Set(element) = self.ty {
            for (i, item) in self.items.iter().enumerate() {
                if super::is_wholly_known(item)
                    && self.items[..i]
                        .iter()
                        .any(|prev| super::equality::equivalent(prev, item, element))
                {
                    return Err(Error::at(
                        self.path,
                        format!("duplicate set element at index {i}"),
                    ));
                }
            }
        }
        Ok(Msgpack::Array(self.items))
    }
}

impl SerializeSeq for Seq<'_> {
    type Ok = Msgpack;
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.push(value)
    }

    fn end(self) -> Result<Msgpack, Error> {
        self.finish()
    }
}

impl SerializeTuple for Seq<'_> {
    type Ok = Msgpack;
    type Error = Error;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.push(value)
    }

    fn end(self) -> Result<Msgpack, Error> {
        self.finish()
    }
}

impl SerializeTupleStruct for Seq<'_> {
    type Ok = Msgpack;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        self.push(value)
    }

    fn end(self) -> Result<Msgpack, Error> {
        self.finish()
    }
}

/// Builds a map or object. Entries are written sorted by key, like cty does.
struct Object<'a> {
    ty: &'a Type,
    entries: BTreeMap<String, Msgpack>,
    /// Key of a map entry whose value comes next.
    key: Option<String>,
    path: String,
}

impl Object<'_> {
    fn insert<T: Serialize + ?Sized>(&mut self, key: String, value: &T) -> Result<(), Error> {
        let (ty, path) = match self.ty {
            Type::Dynamic => (&Type::Dynamic, format!("{}.{key}", self.path)),
            Type::Map(element) => (&**element, format!("{}[{key:?}]", self.path)),
            Type::Object(attributes) => {
                let ty = attributes.get(&key).ok_or_else(|| {
                    Error::at(
                        &self.path,
                        format!("attribute {key:?} isn't part of the schema"),
                    )
                })?;
                (ty, format!("{}.{key}", self.path))
            }
            _ => unreachable!("objects are only built for map and object types"),
        };
        let value = encode(value, ty, &path)?;
        self.entries.insert(key, value);
        Ok(())
    }

    fn finish(mut self) -> Result<Msgpack, Error> {
        if self.ty == &Type::Dynamic {
            let mut types = BTreeMap::new();
            let mut entries = Vec::with_capacity(self.entries.len());
            for (name, value) in self.entries {
                let (ty, raw) = Dynamic::from_wire(value)?.into_parts();
                types.insert(name.clone(), ty);
                entries.push((name.into(), raw));
            }
            return Ok(dynamic::wire(&Type::Object(types), Msgpack::Map(entries)));
        }
        if let Type::Object(attributes) = self.ty {
            for name in attributes.keys() {
                self.entries.entry(name.clone()).or_insert(Msgpack::Nil);
            }
        }
        Ok(Msgpack::Map(
            self.entries
                .into_iter()
                .map(|(k, v)| (Msgpack::from(k), v))
                .collect(),
        ))
    }
}

impl SerializeStruct for Object<'_> {
    type Ok = Msgpack;
    type Error = Error;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Error> {
        self.insert(key.to_owned(), value)
    }

    fn end(self) -> Result<Msgpack, Error> {
        self.finish()
    }
}

impl SerializeMap for Object<'_> {
    type Ok = Msgpack;
    type Error = Error;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Error> {
        match serde_json::to_value(key) {
            Ok(Json::String(key)) => {
                self.key = Some(key);
                Ok(())
            }
            _ => Err(Error::at(&self.path, "map keys must be strings")),
        }
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Error> {
        let key = self
            .key
            .take()
            .expect("serialize_value after serialize_key");
        self.insert(key, value)
    }

    fn end(self) -> Result<Msgpack, Error> {
        self.finish()
    }
}
