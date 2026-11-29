//! Terraform values ("cty" values), their wire encodings, and serde support for typed models.
//!
//! Terraform sends every config, state and plan as a `DynamicValue`, a msgpack (or, rarely, JSON) blob. The blob is
//! not self-describing: decoding needs the [`Type`] implied by the schema, e.g. to decode `DynamicPseudoType`
//! attributes. See `docs/plugin-protocol/object-wire-format.md` in the Terraform repo and `cty/msgpack` in go-cty.
//!
//! Resources never touch msgpack. They decode a [`Value`] into their own serde model and hand back a [`State`]:
//!
//! ```
//! use terracrab::value::{Attr, State, Value};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Serialize, Deserialize)]
//! struct Fleet {
//!     id: Attr<String>,   // computed: unknown while planning a create
//!     name: Attr<String>, // required, but may be unknown when it references other resources
//!     description: Option<String>,
//! }
//!
//! fn create(planned: Value) -> Result<State, terracrab::diagnostics::Diagnostics> {
//!     let mut fleet: Fleet = planned.decode()?;
//!     fleet.id = Attr::Known("1234".into());
//!     Ok(State::new(fleet))
//! }
//! ```
//!
//! Mapping between cty and serde:
//! - lists, sets and tuples are sequences (`Vec`, [`Set`], tuples), maps and objects are maps or structs;
//! - **null** is `None`; use [`Attr`] for unknown typed fields, or [`Dynamic`] to retain a whole dynamic value;
//! - **dynamic** attributes keep their exact type with [`Dynamic`]; plain serde types (e.g. `serde_json::Value`) work
//!   too, but their type is then guessed on the way back (arrays become tuples, maps objects, like HCL literals).
//!
//! Wire details worth knowing:
//! - Unknowns are msgpack extension `0` (`d4 00 00`). Newer Terraform attaches refinements ("not null", string
//!   prefix) as extension `0x0c`; [`Dynamic`] preserves the extension, while [`Attr::Unknown`] drops refinements.
//! - Dynamic values are `[type as JSON bytes, value]`, including typed nulls and unknowns.
//!   A null or unknown without a concrete type is sent unwrapped.
//! - Numbers are msgpack ints, floats, or strings for numbers too big or too precise for either.
//!   Use [`Number`] for a model field that must preserve the full decimal value; `serde_json::Value` and
//!   `serde_json::Number` hold `i64`, `u64` or `f64` only.
//! - JSON only shows up for raw state read from disk (`UpgradeResourceState`), where dynamic values are
//!   `{"value": ..., "type": ...}`. It's converted to msgpack ([`from_json`]) so one deserializer handles both.

mod deserializer;
mod dynamic;
mod equality;
mod number;
mod serializer;
mod set;
mod r#type;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use rmpv::Value as Msgpack;
use serde::de::{DeserializeOwned, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value as Json;
use serde_json::value::RawValue;

pub use dynamic::Dynamic;
pub use number::Number;
pub use set::Set;
pub use r#type::Type;

pub(crate) use equality::{equivalent, same_members};

use crate::diagnostics::Diagnostics;
use crate::proto::tfplugin6::{AttributePath, Diagnostic, DynamicValue};

/// Newtype struct name [`Attr`] deserializes through, so our deserializer can hand it unknown values.
const ATTR: &str = "$terracrab::Attr";
/// Unit struct name [`Attr::Unknown`] serializes as, which our serializer turns into an unknown.
const UNKNOWN: &str = "$terracrab::Unknown";
/// Newtype struct name of [`Dynamic`].
const DYNAMIC: &str = "$terracrab::Dynamic";
/// Newtype struct name of [`Number`], carrying its digits.
const NUMBER: &str = "$terracrab::Number";

/// What cty's msgpack encoder writes for an unknown without refinements: fixext1, type 0, one zero byte.
pub(crate) fn unknown() -> Msgpack {
    Msgpack::Ext(0, vec![0])
}

/// A value that may be unknown while planning. Use `Attr<Option<T>>` when the known value may be null.
/// A null (e.g. an unconfigured computed attribute) becomes `Unknown` if `T` cannot represent it.
///
/// With other serde formats `Unknown` becomes null, so storing models as JSON (after apply, where nothing is unknown
/// anymore) round trips.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Attr<T> {
    #[default]
    Unknown,
    Known(T),
}

impl<T> Attr<T> {
    pub fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }

    pub fn known(&self) -> Option<&T> {
        match self {
            Self::Known(value) => Some(value),
            _ => None,
        }
    }

    pub fn into_known(self) -> Option<T> {
        match self {
            Self::Known(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_ref(&self) -> Attr<&T> {
        match self {
            Self::Unknown => Attr::Unknown,
            Self::Known(value) => Attr::Known(value),
        }
    }
}

impl<T> From<T> for Attr<T> {
    fn from(value: T) -> Self {
        Self::Known(value)
    }
}

impl<T: Serialize> Serialize for Attr<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Unknown => serializer.serialize_unit_struct(UNKNOWN),
            Self::Known(value) => serializer.serialize_some(value),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Attr<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct AttrVisitor<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for AttrVisitor<T> {
            type Value = Attr<T>;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a value, null or unknown")
            }

            /// Only our deserializer calls this, for unknown values.
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(Attr::Unknown)
            }

            fn visit_newtype_struct<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                match Option::<T>::deserialize(deserializer)? {
                    Some(value) => Ok(Attr::Known(value)),
                    None => {
                        let null = serde::de::value::UnitDeserializer::<D::Error>::new();
                        Ok(T::deserialize(null).map_or(Attr::Unknown, Attr::Known))
                    }
                }
            }
        }

        deserializer.deserialize_newtype_struct(ATTR, AttrVisitor(std::marker::PhantomData))
    }
}

/// A value received from Terraform, together with its schema type. Decode it into a model with [`Value::decode`].
#[derive(Debug, Clone)]
pub struct Value {
    raw: Msgpack,
    ty: Arc<Type>,
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        self.ty == other.ty && equality::equivalent(&self.raw, &other.raw, &self.ty)
    }
}

impl Value {
    pub fn new(raw: Msgpack, ty: Arc<Type>) -> Self {
        Self { raw, ty }
    }

    /// Decodes a `DynamicValue` from Terraform. An absent or empty value is null.
    pub fn from_dynamic_value(value: Option<&DynamicValue>, ty: Arc<Type>) -> Result<Self, Error> {
        let raw = match value {
            Some(value) if !value.msgpack.is_empty() => {
                let mut bytes = value.msgpack.as_slice();
                let raw = rmpv::decode::read_value(&mut bytes).map_err(Error::message)?;
                if !bytes.is_empty() {
                    return Err(Error::message(format!(
                        "{} trailing bytes after msgpack value",
                        bytes.len()
                    )));
                }
                raw
            }
            Some(value) if !value.json.is_empty() => from_json_slice(&value.json, &ty)?,
            _ => Msgpack::Nil,
        };
        Ok(Self::new(raw, ty))
    }

    /// Decodes into any deserializable type, typically the resource's model struct.
    pub fn decode<T: DeserializeOwned>(&self) -> Result<T, Error> {
        T::deserialize(deserializer::Deserializer::new(&self.raw, &self.ty))
    }

    pub fn is_null(&self) -> bool {
        self.raw.is_nil()
    }

    /// A null value of the same type.
    pub fn null(&self) -> Self {
        Self::new(Msgpack::Nil, self.ty.clone())
    }

    pub fn ty(&self) -> &Type {
        &self.ty
    }

    pub fn raw(&self) -> &Msgpack {
        &self.raw
    }

    pub(crate) fn raw_mut(&mut self) -> &mut Msgpack {
        &mut self.raw
    }

    /// A top level attribute, `None` if this isn't an object or doesn't have it.
    pub fn attribute(&self, name: &str) -> Option<&Msgpack> {
        attribute(&self.raw, name)
    }

    /// Validates a successful apply. Partial failures may legitimately report
    /// known state that differs from the plan.
    pub(crate) fn check_applied(&self, state: &Msgpack) -> Result<(), Diagnostics> {
        if self.is_null() && state.is_nil() {
            return Ok(());
        }
        if let Type::Object(fields) = self.ty() {
            for (name, ty) in fields {
                let agrees = self
                    .attribute(name)
                    .zip(attribute(state, name))
                    .is_some_and(|(planned, actual)| {
                        equality::agrees_with_plan(planned, actual, ty)
                    });
                if !agrees {
                    return Err(Diagnostic::error(
                        "Provider produced inconsistent result after apply",
                        format!("The returned state for {name} differs from its planned value."),
                    )
                    .with_attribute(crate::proto::tfplugin6::AttributePath::attribute(
                        name.clone(),
                    ))
                    .into());
                }
            }
        }
        Ok(())
    }

    /// Sets a top level attribute to unknown. Does nothing if this isn't an object.
    pub fn set_unknown(&mut self, name: &str) {
        self.set_attribute(name, unknown());
    }

    /// Sets a top level attribute. Does nothing if this isn't an object.
    pub fn set_attribute(&mut self, name: &str, value: Msgpack) {
        set_attribute(&mut self.raw, name, value);
    }
}

/// A value going back to Terraform: a model (anything serializable) or a [`Value`] passed through.
pub struct State(StateInner);

enum StateInner {
    Raw(Msgpack),
    Model(Box<dyn Encode>),
}

impl State {
    pub fn new<T: Serialize + Send + 'static>(model: T) -> Self {
        Self(StateInner::Model(Box::new(model)))
    }

    pub fn null() -> Self {
        Self(StateInner::Raw(Msgpack::Nil))
    }

    /// Encodes against the schema type, failing with the attribute path when the model doesn't fit.
    pub fn encode(&self, ty: &Type) -> Result<Msgpack, Error> {
        match &self.0 {
            StateInner::Raw(raw) => Ok(raw.clone()),
            StateInner::Model(model) => model.encode(ty),
        }
    }
}

impl From<Value> for State {
    fn from(value: Value) -> Self {
        Self(StateInner::Raw(value.raw))
    }
}

impl fmt::Debug for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            StateInner::Raw(raw) => f.debug_tuple("State").field(raw).finish(),
            StateInner::Model(_) => f.write_str("State(<model>)"),
        }
    }
}

/// Object safe encoding, so [`State`] can hold any model.
trait Encode: Send {
    fn encode(&self, ty: &Type) -> Result<Msgpack, Error>;
}

impl<T: Serialize + Send> Encode for T {
    fn encode(&self, ty: &Type) -> Result<Msgpack, Error> {
        serializer::encode(self, ty, "")
    }
}

/// Serializes msgpack the way Terraform expects it in a `DynamicValue`.
pub fn to_dynamic_value(raw: &Msgpack) -> DynamicValue {
    let mut msgpack = Vec::new();
    rmpv::encode::write_value(&mut msgpack, raw).expect("writing to a Vec can't fail");
    DynamicValue {
        msgpack,
        json: Vec::new(),
    }
}

/// Whether neither this value nor anything nested in it is unknown.
pub fn is_wholly_known(raw: &Msgpack) -> bool {
    match raw {
        Msgpack::Ext(..) => false,
        Msgpack::Array(items) => items.iter().all(is_wholly_known),
        Msgpack::Map(entries) => entries.iter().all(|(_, v)| is_wholly_known(v)),
        _ => true,
    }
}

/// Sets a top level attribute of an encoded object. Does nothing for anything else.
pub fn set_attribute(raw: &mut Msgpack, name: &str, value: Msgpack) {
    if let Msgpack::Map(entries) = raw {
        match entries
            .iter_mut()
            .find(|(key, _)| key.as_str() == Some(name))
        {
            Some((_, slot)) => *slot = value,
            None => entries.push((Msgpack::from(name), value)),
        }
    }
}

pub(crate) fn attribute<'a>(raw: &'a Msgpack, name: &str) -> Option<&'a Msgpack> {
    match raw {
        Msgpack::Map(entries) => entries
            .iter()
            .find(|(key, _)| key.as_str() == Some(name))
            .map(|(_, v)| v),
        _ => None,
    }
}

/// Where the first unknown inside `raw` is, `None` if it's wholly known. Set elements have no path of their own, so
/// an unknown inside a set points at the set.
pub(crate) fn unknown_path(raw: &Msgpack, ty: &Type) -> Option<AttributePath> {
    fn walk(raw: &Msgpack, ty: &Type, path: AttributePath) -> Option<AttributePath> {
        match (raw, ty) {
            (Msgpack::Ext(..), _) => Some(path),
            (Msgpack::Array(items), Type::List(element)) => (0..)
                .zip(items)
                .find_map(|(i, item)| walk(item, element, path.clone().index(i))),
            (Msgpack::Array(items), Type::Tuple(types)) => (0..)
                .zip(items.iter().zip(types))
                .find_map(|(i, (item, ty))| walk(item, ty, path.clone().index(i))),
            (Msgpack::Map(entries), Type::Object(fields)) => entries.iter().find_map(|(key, v)| {
                let name = key.as_str()?;
                walk(v, fields.get(name)?, path.clone().then(name))
            }),
            (Msgpack::Map(entries), Type::Map(element)) => entries
                .iter()
                .find_map(|(key, v)| walk(v, element, path.clone().key(key.as_str()?))),
            _ => (!is_wholly_known(raw)).then_some(path),
        }
    }
    walk(raw, ty, AttributePath::default())
}

/// Replaces every unknown inside `raw` with null.
pub(crate) fn null_unknowns(raw: &mut Msgpack) {
    match raw {
        Msgpack::Ext(..) => *raw = Msgpack::Nil,
        Msgpack::Array(items) => items.iter_mut().for_each(null_unknowns),
        Msgpack::Map(entries) => entries.iter_mut().for_each(|(_, v)| null_unknowns(v)),
        _ => {}
    }
}

/// Converts JSON as written to state files into msgpack of type `ty`. Attributes that aren't part of `ty` are
/// dropped, so state written by an older schema with since removed attributes still converts.
///
/// `serde_json::Value` holds numbers as `i64`, `u64` or `f64`; use [`from_json_slice`] to keep every digit.
pub fn from_json(json: &Json, ty: &Type) -> Result<Msgpack, Error> {
    let raw = serde_json::value::to_raw_value(json).map_err(Error::message)?;
    from_raw_json(&raw, ty, "")
}

/// Like [`from_json`], straight from the JSON text, so numbers keep all their digits.
pub fn from_json_slice(json: &[u8], ty: &Type) -> Result<Msgpack, Error> {
    let raw: &RawValue = serde_json::from_slice(json).map_err(Error::message)?;
    from_raw_json(raw, ty, "")
}

fn from_raw_json(json: &RawValue, ty: &Type, path: &str) -> Result<Msgpack, Error> {
    let text = json.get();
    if text == "null" {
        return Ok(Msgpack::Nil);
    }
    fn parse<'t, T: Deserialize<'t>>(text: &'t str, ty: &Type, path: &str) -> Result<T, Error> {
        serde_json::from_str(text)
            .map_err(|_| Error::at(path, format!("expected {ty}, got {text}")))
    }
    Ok(match ty {
        Type::Bool => Msgpack::Boolean(parse(text, ty, path)?),
        Type::String => Msgpack::from(parse::<String>(text, ty, path)?),
        Type::Number => {
            // Strings holding numbers are accepted too, like cty does.
            let digits = if text.starts_with('"') {
                parse::<String>(text, ty, path)?
            } else {
                text.to_owned()
            };
            digits
                .parse::<Number>()
                .map_err(|e| Error::at(path, e.message))?
                .wire()
        }
        Type::List(element) | Type::Set(element) => Msgpack::Array(
            (0..)
                .zip(parse::<Vec<&RawValue>>(text, ty, path)?)
                .map(|(i, item)| from_raw_json(item, element, &format!("{path}[{i}]")))
                .collect::<Result<_, _>>()?,
        ),
        Type::Tuple(types) => {
            let items = parse::<Vec<&RawValue>>(text, ty, path)?;
            if types.len() != items.len() {
                return Err(Error::at(
                    path,
                    format!("expected {} tuple elements", types.len()),
                ));
            }
            Msgpack::Array(
                (0..)
                    .zip(items.into_iter().zip(types))
                    .map(|(i, (item, ty))| from_raw_json(item, ty, &format!("{path}[{i}]")))
                    .collect::<Result<_, _>>()?,
            )
        }
        Type::Map(element) => Msgpack::Map(
            parse::<BTreeMap<String, &RawValue>>(text, ty, path)?
                .into_iter()
                .map(|(key, value)| {
                    let value = from_raw_json(value, element, &format!("{path}[{key:?}]"))?;
                    Ok((Msgpack::from(key), value))
                })
                .collect::<Result<_, Error>>()?,
        ),
        Type::Object(types) => {
            let entries = parse::<BTreeMap<String, &RawValue>>(text, ty, path)?;
            Msgpack::Map(
                types
                    .iter()
                    .map(|(name, ty)| {
                        let value = match entries.get(name) {
                            Some(value) => from_raw_json(value, ty, &format!("{path}.{name}"))?,
                            None => Msgpack::Nil,
                        };
                        Ok((Msgpack::from(name.as_str()), value))
                    })
                    .collect::<Result<_, Error>>()?,
            )
        }
        Type::Dynamic => {
            #[derive(Deserialize)]
            struct Tagged<'a> {
                #[serde(rename = "type", borrow)]
                ty: &'a RawValue,
                #[serde(borrow)]
                value: &'a RawValue,
            }
            let tagged: Tagged = serde_json::from_str(text)
                .map_err(|_| Error::at(path, "dynamic value must have \"type\" and \"value\""))?;
            let ty = Type::from_json(tagged.ty.get().as_bytes()).map_err(|e| Error::at(path, e))?;
            dynamic::wire(&ty, from_raw_json(tagged.value, &ty, path)?)
        }
    })
}

/// A value that doesn't fit its type, with the location inside the value, e.g. `.rule[0].port`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    /// `None` until the innermost (de)serializer that saw the error records where it was.
    path: Option<String>,
    message: String,
    /// The value was unknown where the target type can't hold unknowns.
    unknown: bool,
}

impl Error {
    /// Whether decoding failed only because a value isn't known yet, e.g. during `terraform validate`, which treats
    /// every variable as unknown.
    pub fn is_unknown(&self) -> bool {
        self.unknown
    }

    pub(crate) fn message(message: impl fmt::Display) -> Self {
        Self {
            path: None,
            message: message.to_string(),
            unknown: false,
        }
    }

    fn unknown_at(path: &str) -> Self {
        Self {
            unknown: true,
            ..Self::at(
                path,
                "value is unknown; use `Attr<T>` or preserve the value with `Dynamic`",
            )
        }
    }

    fn at(path: &str, message: impl fmt::Display) -> Self {
        Self::message(message).located(path)
    }

    /// Records `path` unless a more precise one is already known.
    fn located(mut self, path: &str) -> Self {
        self.path.get_or_insert_with(|| path.to_owned());
        self
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.path.as_deref() {
            None | Some("") => write!(f, "<root>: {}", self.message),
            Some(path) => write!(f, "{path}: {}", self.message),
        }
    }
}

impl std::error::Error for Error {}

impl serde::de::Error for Error {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self::message(message)
    }
}

impl serde::ser::Error for Error {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self::message(message)
    }
}

impl From<Error> for Diagnostic {
    fn from(error: Error) -> Self {
        Diagnostic::error("Invalid value", error.to_string())
    }
}

impl From<Error> for Diagnostics {
    fn from(error: Error) -> Self {
        vec![error.into()]
    }
}

#[cfg(test)]
mod tests;
