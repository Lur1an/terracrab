//! Typed attribute paths, so diagnostics can't point at attributes that don't exist.
//!
//! The derives generate a `<Struct>Path` type with one method per attribute. Lists step in with `index`, maps with
//! `key`, everything else ends in a plain [`AttributePath`]:
//!
//! ```text
//! Thing::path().rule().index(1).port()   // rule[1].port
//! Thing::path().tags().key("env")        // tags["env"]
//! ```

use std::collections::{BTreeMap, HashMap};
use std::marker::PhantomData;

use crate::proto::tfplugin6::AttributePath;
use crate::proto::tfplugin6::attribute_path::Step;
use crate::proto::tfplugin6::attribute_path::step::Selector;
use crate::value::{Attr, Set};

/// Builds attribute paths: `AttributePath::attribute("rule").index(0).then("port")` is `rule[0].port`.
impl AttributePath {
    pub fn attribute(name: impl Into<String>) -> Self {
        Self::default().then(name)
    }

    /// Steps into an attribute of an object or nested block.
    pub fn then(self, name: impl Into<String>) -> Self {
        self.step(Selector::AttributeName(name.into()))
    }

    /// Steps into an element of a list or tuple.
    pub fn index(self, index: i64) -> Self {
        self.step(Selector::ElementKeyInt(index))
    }

    /// Steps into an element of a map.
    pub fn key(self, key: impl Into<String>) -> Self {
        self.step(Selector::ElementKeyString(key.into()))
    }

    fn step(mut self, selector: Selector) -> Self {
        self.steps.push(Step {
            selector: Some(selector),
        });
        self
    }
}

/// The path type of a value of this type.
pub trait PathOf {
    type Path: From<AttributePath> + Into<AttributePath>;
}

/// A path to a list, stepping into its elements with [`Indexed::index`].
pub struct Indexed<P>(AttributePath, PhantomData<fn() -> P>);

/// A path to a map, stepping into its elements with [`Keyed::key`].
pub struct Keyed<P>(AttributePath, PhantomData<fn() -> P>);

impl<P: From<AttributePath>> Indexed<P> {
    pub fn index(self, index: i64) -> P {
        P::from(self.0.index(index))
    }
}

impl<P> From<AttributePath> for Indexed<P> {
    fn from(path: AttributePath) -> Self {
        Self(path, PhantomData)
    }
}

impl<P> From<Indexed<P>> for AttributePath {
    fn from(path: Indexed<P>) -> Self {
        path.0
    }
}

impl<P: From<AttributePath>> Keyed<P> {
    pub fn key(self, key: impl Into<String>) -> P {
        P::from(self.0.key(key))
    }
}

impl<P> From<AttributePath> for Keyed<P> {
    fn from(path: AttributePath) -> Self {
        Self(path, PhantomData)
    }
}

impl<P> From<Keyed<P>> for AttributePath {
    fn from(path: Keyed<P>) -> Self {
        path.0
    }
}

impl<T: PathOf> PathOf for Option<T> {
    type Path = T::Path;
}

impl<T: PathOf> PathOf for Attr<T> {
    type Path = T::Path;
}

impl<T: PathOf> PathOf for Box<T> {
    type Path = T::Path;
}

impl<T: PathOf> PathOf for Vec<T> {
    type Path = Indexed<T::Path>;
}

impl<T: PathOf> PathOf for BTreeMap<String, T> {
    type Path = Keyed<T::Path>;
}

impl<T: PathOf, S> PathOf for HashMap<String, T, S> {
    type Path = Keyed<T::Path>;
}

/// Set elements have no path of their own.
impl<T> PathOf for Set<T> {
    type Path = AttributePath;
}
