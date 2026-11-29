//! Field validators declared with `#[tf(validate = function)]`.
//!
//! [`Validate`] walks a model and runs every declared validator, building the attribute path of each value on the
//! way so diagnostics point at the right line. Unknown and null values are skipped: there's nothing to check yet.

use std::collections::{BTreeMap, HashMap};

use crate::diagnostics::Diagnostics;
use crate::proto::tfplugin6::{AttributePath, Diagnostic};
use crate::value::{Attr, Set};

/// Runs the declared validators of a value and everything nested in it. Implemented by the derives for structs, and
/// here for containers (which recurse) and leaf types (which have nothing to check).
pub trait Validate {
    fn validate_at(&self, path: &AttributePath, diagnostics: &mut Diagnostics);

    /// Validates from the root of a resource or provider block.
    fn validate(&self) -> Diagnostics {
        let mut diagnostics = Diagnostics::new();
        self.validate_at(&AttributePath::default(), &mut diagnostics);
        diagnostics
    }
}

/// The known value of a field, which is what validators get: `T` for `T`, `Option<T>` and `Attr<T>`.
pub trait FieldValue {
    type Inner: ?Sized;

    fn known_value(&self) -> Option<&Self::Inner>;
}

impl<T: Validate> Validate for Option<T> {
    fn validate_at(&self, path: &AttributePath, diagnostics: &mut Diagnostics) {
        if let Some(value) = self {
            value.validate_at(path, diagnostics);
        }
    }
}

impl<T: Validate> Validate for Attr<T> {
    fn validate_at(&self, path: &AttributePath, diagnostics: &mut Diagnostics) {
        if let Attr::Known(value) = self {
            value.validate_at(path, diagnostics);
        }
    }
}

impl<T: Validate> Validate for Box<T> {
    fn validate_at(&self, path: &AttributePath, diagnostics: &mut Diagnostics) {
        (**self).validate_at(path, diagnostics);
    }
}

impl<T: Validate> Validate for Vec<T> {
    fn validate_at(&self, path: &AttributePath, diagnostics: &mut Diagnostics) {
        for (index, item) in (0..).zip(self) {
            item.validate_at(&path.clone().index(index), diagnostics);
        }
    }
}

/// Set elements have no path of their own, diagnostics point at the whole set.
impl<T: Validate> Validate for Set<T> {
    fn validate_at(&self, path: &AttributePath, diagnostics: &mut Diagnostics) {
        self.elements()
            .iter()
            .for_each(|item| item.validate_at(path, diagnostics));
    }
}

impl<T: Validate> Validate for BTreeMap<String, T> {
    fn validate_at(&self, path: &AttributePath, diagnostics: &mut Diagnostics) {
        for (key, value) in self {
            value.validate_at(&path.clone().key(key), diagnostics);
        }
    }
}

impl<T: Validate, S> Validate for HashMap<String, T, S> {
    fn validate_at(&self, path: &AttributePath, diagnostics: &mut Diagnostics) {
        for (key, value) in self {
            value.validate_at(&path.clone().key(key), diagnostics);
        }
    }
}

impl<T> FieldValue for Option<T> {
    type Inner = T;

    fn known_value(&self) -> Option<&T> {
        self.as_ref()
    }
}

impl<T: FieldValue> FieldValue for Attr<T> {
    type Inner = T::Inner;

    fn known_value(&self) -> Option<&Self::Inner> {
        self.known()?.known_value()
    }
}

impl<T> FieldValue for Box<T> {
    type Inner = T;

    fn known_value(&self) -> Option<&T> {
        Some(self)
    }
}

macro_rules! collection {
    ($($container:ty => [$($param:ident),*]),* $(,)?) => {
        $(impl<$($param),*> FieldValue for $container {
            type Inner = Self;

            fn known_value(&self) -> Option<&Self> {
                Some(self)
            }
        })*
    };
}

collection! {
    Vec<T> => [T],
    Set<T> => [T],
    BTreeMap<String, T> => [T],
    HashMap<String, T, S> => [T, S],
}

/// Runs one validator, reporting a failure at `path`. Called by the derives.
#[doc(hidden)]
pub fn check<F: FieldValue + ?Sized>(
    value: &F,
    name: &str,
    path: &AttributePath,
    diagnostics: &mut Diagnostics,
    validator: impl FnOnce(&F::Inner) -> Result<(), String>,
) {
    if let Some(value) = value.known_value()
        && let Err(message) = validator(value)
    {
        diagnostics.push(
            Diagnostic::error(format!("Invalid {name}"), message).with_attribute(path.clone()),
        );
    }
}
