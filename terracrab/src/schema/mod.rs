//! Schemas derived from model structs, so the schema, the serde model and the plan behaviour can't drift.
//!
//! ```
//! use terracrab::TfSchema;
//! use terracrab::schema::TfSchema as _;
//! use serde::{Deserialize, Serialize};
//!
//! /// A firewall rule.
//! #[derive(Serialize, Deserialize, TfSchema)]
//! struct Rule {
//!     #[tf(validate = valid_port)]
//!     port: i64,
//!     /// Defaults to all interfaces.
//!     interface: Option<String>,
//! }
//!
//! fn valid_port(port: &i64) -> Result<(), String> {
//!     (1..=65535).contains(port).then_some(()).ok_or_else(|| format!("{port} is not a valid port"))
//! }
//!
//! let schema = Rule::schema();
//! let path = Rule::path().port();
//! ```
//!
//! Resources use `#[derive(TfResource)]` instead, see [`TfResource`].
//!
//! Struct attributes:
//! - `#[tf(version = 1)]`: the state schema version, see [`crate::provider::TypedResource::upgrade_state`];
//! - `#[tf(name = "example_server")]`: the resource type name, `TfResource` only;
//! - doc comments become the description.
//!
//! Field attributes:
//! - `T` and `Attr<T>` are required; `Option<T>` and `Attr<Option<T>>` are optional.
//!   Use `Attr` for values that may be unknown during planning;
//! - `computed` makes an `Attr` read-only; `optional, computed` lets the user supply it instead.
//!   In either case `Attr<Option<T>>` allows the provider to return null;
//! - `sensitive`, `write_only`, `deprecated = "message"`;
//! - `validate = function`: `fn(&T) -> Result<(), String>` for `T`, `Option<T>`, `Attr<T>` or `Attr<Option<T>>`.
//!   Called for known, non-null values only; errors are reported as `Invalid <name>`;
//! - structs and data-carrying enums become nested attributes (`name = { ... }`), including inside a list, set or map;
//! - `block` or `block(min_items = 1, max_items = 3)`: a nested block (`name { ... }`). Nesting follows the field
//!   type: `Vec` is a list, sets a set, maps a map, `Option<T>` a single block.
//! - doc comments become the description; fields with `#[serde(skip)]` aren't part of the schema.
//!
//! - `requires_replace`: changing it replaces the resource, also inside nested attributes and blocks (adding or
//!   removing a list element or map entry that sets it counts as a change). Inside a set, any change of such an
//!   attribute replaces the resource and points at the whole set;
//!
//! Inside nested attributes and blocks, `computed` attributes are unknown in new objects (a new list element, map
//! entry, set element or nested object) and keep their prior value otherwise. Write-only attributes can't be inside a
//! set, which Terraform doesn't support.
//!
//! Top level fields of a `TfResource` also take:
//! - `default = value` (or `default = function`): implies `optional, computed`, the plan shows the value when the user
//!   leaves the attribute out;
//! - `unknown_on_update`: a computed attribute that changes on every in-place update.
//!
//! Attribute names are the field names, so `#[serde(rename)]`, `rename_all` and `flatten` are rejected on structs.
//!
//! Enums:
//! - **Unit enums** are string attributes holding the variant name (serde's names, so `rename_all` applies). With
//!   `#[tf(number)]` they're numbers instead: the variant index with serde's own derive, or the discriminant with
//!   `serde_repr`. Terraform has no enum constraint, so unknown values are rejected when decoding.
//! - **Enums with data** are objects with one optional attribute per variant, exactly one of which is set; that's
//!   serde's default externally tagged representation. Newtype variants inherit their payload's schema;
//!   struct variants are nested attributes whose fields take the usual flags. Variant
//!   names follow `#[serde(rename_all)]` and `#[serde(rename)]` and must be valid attribute names, so
//!   `rename_all = "snake_case"` is usually needed. Mixing unit variants in, and `tag`/`content`/`untagged`, are
//!   rejected.
//!
//! ```text
//! source = { image = { name = "nginx" } }   # Source::Image(Image { name: "nginx" })
//! source = { build = { context = "." } }    # Source::Build { context: ".", .. }
//! ```

use std::collections::{BTreeMap, HashMap};

use crate::diagnostics::Diagnostics;
use crate::proto::tfplugin6::schema::{Attribute, Block, Object, nested_block, object};
use crate::proto::tfplugin6::{AttributePath, Schema};
use crate::value::{Attr, Dynamic, Number, Set, Type};

mod resource;
mod validate;

pub use crate::diagnostics::{Indexed, Keyed, PathOf};
pub use resource::TfResource;
#[doc(hidden)]
pub use validate::check;
pub use validate::{FieldValue, Validate};

/// A model struct with a schema. Implemented by `#[derive(TfSchema)]` and `#[derive(TfResource)]`.
pub trait TfSchema: TfType + Validate + PathOf {
    /// State schema version.
    const VERSION: i64;

    fn block() -> Block;

    fn schema() -> Schema {
        Schema {
            version: Self::VERSION,
            block: Some(Self::block()),
        }
    }

    /// Typed attribute paths for diagnostics: `Thing::path().rule().index(0).port()`.
    fn path() -> Self::Path {
        Self::Path::from(AttributePath::default())
    }
}

/// The cty type a Rust type is encoded as.
pub trait TfType {
    const OPTIONAL: bool = false;
    /// Whether the type has nested blocks, which nested attributes can't contain.
    const HAS_BLOCKS: bool = false;

    fn tf_type() -> Type;

    fn nested_object(_field: &str) -> Option<Object> {
        None
    }

    /// Attributes marked `requires_replace` inside the type, as attribute names from the type down, e.g.
    /// `[["rule", "protocol"]]`.
    fn replace_paths() -> Vec<Vec<&'static str>> {
        Vec::new()
    }
}

/// How a `#[tf(block)]` field nests its blocks, derived from the field's type.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't hold nested blocks",
    label = "use `Vec<T>`, a set, a map or `Option<T>` of a `#[derive(TfSchema)]` struct"
)]
pub trait BlockNesting {
    type Item: TfSchema;
    const NESTING: nested_block::NestingMode;
}

/// Implemented only by [`Attr`]: computed attributes are unknown until applied, which only `Attr` can hold.
#[diagnostic::on_unimplemented(
    message = "computed attributes must be `Attr<T>`, `{Self}` can't hold unknown values",
    label = "change this to `Attr<...>`"
)]
pub trait IsAttr {
    type Inner;
}

impl<T> IsAttr for Attr<T> {
    type Inner = T;
}

#[doc(hidden)]
pub fn assert_attr<T: IsAttr>() {}

/// A nested attribute's element schema, which can't contain blocks.
#[doc(hidden)]
pub fn nested_object<T: TfSchema>(field: &str) -> Object {
    let block = T::block();
    // The derives check `HAS_BLOCKS` at compile time.
    debug_assert!(
        block.block_types.is_empty(),
        "nested attribute {field:?} can't contain blocks"
    );
    Object {
        attributes: block.attributes,
        nesting: object::NestingMode::Single.into(),
        ..Default::default()
    }
}

/// Supplies exactly one of the protocol's `type` and `nested_type` fields.
#[doc(hidden)]
pub fn attribute_type<T: TfType>(field: &str) -> Attribute {
    match T::nested_object(field) {
        Some(object) => Attribute {
            nested_type: Some(object),
            ..Default::default()
        },
        None => Attribute {
            r#type: T::tf_type().to_json(),
            ..Default::default()
        },
    }
}

/// Leaf types: their own cty type, nothing nested to validate, and paths that end at them.
macro_rules! primitive {
    ($ty:expr => $($rust:ty),*) => {
        $(
            impl TfType for $rust {
                fn tf_type() -> Type {
                    $ty
                }
            }

            impl Validate for $rust {
                fn validate_at(&self, _path: &AttributePath, _diagnostics: &mut Diagnostics) {}
            }

            impl FieldValue for $rust {
                type Inner = Self;

                fn known_value(&self) -> Option<&Self> {
                    Some(self)
                }
            }

            impl PathOf for $rust {
                type Path = AttributePath;
            }
        )*
    };
}

primitive!(Type::Bool => bool);
primitive!(Type::String => String, char);
primitive!(Type::Number => i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64, Number, serde_json::Number);
primitive!(Type::Dynamic => Dynamic, serde_json::Value);

impl<T: TfType> TfType for Option<T> {
    const OPTIONAL: bool = true;
    const HAS_BLOCKS: bool = T::HAS_BLOCKS;

    fn replace_paths() -> Vec<Vec<&'static str>> {
        T::replace_paths()
    }

    fn nested_object(field: &str) -> Option<Object> {
        T::nested_object(field)
    }

    fn tf_type() -> Type {
        T::tf_type()
    }
}

impl<T: TfType> TfType for Attr<T> {
    const OPTIONAL: bool = T::OPTIONAL;
    const HAS_BLOCKS: bool = T::HAS_BLOCKS;

    fn replace_paths() -> Vec<Vec<&'static str>> {
        T::replace_paths()
    }

    fn nested_object(field: &str) -> Option<Object> {
        T::nested_object(field)
    }

    fn tf_type() -> Type {
        T::tf_type()
    }
}

impl<T: TfType> TfType for Box<T> {
    const OPTIONAL: bool = T::OPTIONAL;
    const HAS_BLOCKS: bool = T::HAS_BLOCKS;

    fn replace_paths() -> Vec<Vec<&'static str>> {
        T::replace_paths()
    }

    fn nested_object(field: &str) -> Option<Object> {
        T::nested_object(field)
    }

    fn tf_type() -> Type {
        T::tf_type()
    }
}

// The protocol supports one collection layer around a nested object. For deeper
// collections keep the full cty type (e.g. list(list(object(...)))).
fn nested_collection<T: TfType>(field: &str, mode: object::NestingMode) -> Option<Object> {
    let mut object = T::nested_object(field)?;
    if object.nesting() != object::NestingMode::Single {
        return None;
    }
    object.nesting = mode.into();
    Some(object)
}

impl<T: TfType> TfType for Vec<T> {
    const HAS_BLOCKS: bool = T::HAS_BLOCKS;

    fn replace_paths() -> Vec<Vec<&'static str>> {
        T::replace_paths()
    }

    fn nested_object(field: &str) -> Option<Object> {
        nested_collection::<T>(field, object::NestingMode::List)
    }

    fn tf_type() -> Type {
        Type::list(T::tf_type())
    }
}

impl<T: TfType> TfType for Set<T> {
    const HAS_BLOCKS: bool = T::HAS_BLOCKS;

    fn replace_paths() -> Vec<Vec<&'static str>> {
        T::replace_paths()
    }

    fn nested_object(field: &str) -> Option<Object> {
        nested_collection::<T>(field, object::NestingMode::Set)
    }

    fn tf_type() -> Type {
        Type::set(T::tf_type())
    }
}

impl<T: TfType> TfType for BTreeMap<String, T> {
    const HAS_BLOCKS: bool = T::HAS_BLOCKS;

    fn replace_paths() -> Vec<Vec<&'static str>> {
        T::replace_paths()
    }

    fn nested_object(field: &str) -> Option<Object> {
        nested_collection::<T>(field, object::NestingMode::Map)
    }

    fn tf_type() -> Type {
        Type::map(T::tf_type())
    }
}

impl<T: TfType, S> TfType for HashMap<String, T, S> {
    const HAS_BLOCKS: bool = T::HAS_BLOCKS;

    fn replace_paths() -> Vec<Vec<&'static str>> {
        T::replace_paths()
    }

    fn nested_object(field: &str) -> Option<Object> {
        nested_collection::<T>(field, object::NestingMode::Map)
    }

    fn tf_type() -> Type {
        Type::map(T::tf_type())
    }
}

macro_rules! tuple {
    ($($name:ident),+) => {
        impl<$($name: TfType),+> TfType for ($($name,)+) {
            fn tf_type() -> Type {
                Type::Tuple(vec![$($name::tf_type()),+])
            }
        }

        impl<$($name),+> Validate for ($($name,)+) {
            fn validate_at(&self, _path: &AttributePath, _diagnostics: &mut Diagnostics) {}
        }

        impl<$($name),+> FieldValue for ($($name,)+) {
            type Inner = Self;

            fn known_value(&self) -> Option<&Self> {
                Some(self)
            }
        }

        impl<$($name),+> PathOf for ($($name,)+) {
            type Path = AttributePath;
        }
    };
}

tuple!(A);
tuple!(A, B);
tuple!(A, B, C);
tuple!(A, B, C, D);
tuple!(A, B, C, D, E);
tuple!(A, B, C, D, E, F);

/// Nesting impls for collections; derived structs nest as `Single` (via the derive) and `Option` passes through.
macro_rules! nesting {
    ($($container:ty => $mode:ident),* $(,)?) => {
        $(
            impl<T: TfSchema> BlockNesting for $container {
                type Item = T;
                const NESTING: nested_block::NestingMode = nested_block::NestingMode::$mode;
            }

        )*
    };
}

nesting! {
    Vec<T> => List,
    Set<T> => Set,
    BTreeMap<String, T> => Map,
}

impl<T: TfSchema, S> BlockNesting for HashMap<String, T, S> {
    type Item = T;
    const NESTING: nested_block::NestingMode = nested_block::NestingMode::Map;
}

impl<C: BlockNesting> BlockNesting for Option<C> {
    type Item = C::Item;
    const NESTING: nested_block::NestingMode = C::NESTING;
}
