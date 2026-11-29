//! A resource's declared planning rules, applied to Terraform's values at every depth: write-only values, computed
//! attributes that become unknown, attributes forcing replacement and deprecation warnings.
//!
//! Built once per schema at startup, from the protocol schema plus the `requires_replace` paths only the derive knows
//! about. Paths into nested values use list indices and map keys; set elements have no path of their own, so
//! anything inside one points at the set.

use std::collections::{BTreeMap, BTreeSet};

use eyre::{WrapErr, bail, ensure, eyre};
use rmpv::Value as Msgpack;

use crate::diagnostics::Diagnostics;
use crate::proto::tfplugin6::schema::{Attribute, Block, nested_block, object};
use crate::proto::tfplugin6::{AttributePath, Diagnostic, Schema};
use crate::value::{self, Type, Value, equivalent, same_members};

/// The rules of one object: the resource itself, a nested block, or a nested attribute's object.
#[derive(Debug, Default)]
pub(crate) struct Rules {
    attributes: BTreeMap<String, Rule>,
}

#[derive(Debug)]
struct Rule {
    ty: Type,
    computed: bool,
    write_only: bool,
    requires_replace: bool,
    /// Top level only.
    unknown_on_update: bool,
    deprecation: Option<String>,
    /// Nested attributes and blocks.
    nested: Option<Nested>,
}

#[derive(Debug)]
struct Nested {
    nesting: Nesting,
    rules: Rules,
    /// The type of one object, e.g. the element type of a list.
    object: Type,
    /// Whether an attribute inside is `requires_replace`.
    replace_inside: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Nesting {
    Single,
    List,
    Set,
    Map,
}

impl Rules {
    /// `replace` holds the `requires_replace` paths (attribute names from the top), `unknown_on_update` top level
    /// attribute names.
    pub(crate) fn new(
        schema: &Schema,
        replace: &[Vec<&str>],
        unknown_on_update: &[&str],
    ) -> eyre::Result<Self> {
        let mut rules = match &schema.block {
            Some(block) => Self::block(block, false)?,
            None => Self::default(),
        };
        for path in replace {
            rules
                .require_replace(path)
                .wrap_err_with(|| format!("`requires_replace` on {}", path.join(".")))?;
        }
        for name in unknown_on_update {
            let rule = rules
                .attributes
                .get_mut(*name)
                .filter(|rule| rule.computed)
                .ok_or_else(|| {
                    eyre!("`unknown_on_update` on {name:?} needs a computed attribute")
                })?;
            rule.unknown_on_update = true;
        }
        Ok(rules)
    }

    fn block(block: &Block, in_set: bool) -> eyre::Result<Self> {
        let mut attributes = BTreeMap::new();
        for attribute in &block.attributes {
            let rule = Rule::attribute(attribute, in_set)
                .wrap_err_with(|| format!("attribute {:?}", attribute.name))?;
            attributes.insert(attribute.name.clone(), rule);
        }
        for nested in &block.block_types {
            let nesting = match nested_block::NestingMode::try_from(nested.nesting) {
                Ok(nested_block::NestingMode::Single | nested_block::NestingMode::Group) => {
                    Nesting::Single
                }
                Ok(nested_block::NestingMode::List) => Nesting::List,
                Ok(nested_block::NestingMode::Set) => Nesting::Set,
                Ok(nested_block::NestingMode::Map) => Nesting::Map,
                _ => bail!("block {:?}: invalid nesting mode", nested.type_name),
            };
            let rules = match &nested.block {
                Some(block) => Self::block(block, in_set || nesting == Nesting::Set)
                    .wrap_err_with(|| format!("block {:?}", nested.type_name))?,
                None => Self::default(),
            };
            let ty = Type::implied_by_nested_block(nested)?;
            let rule = Rule {
                nested: Some(Nested::new(nesting, rules, &ty)),
                ty,
                computed: false,
                write_only: false,
                requires_replace: false,
                unknown_on_update: false,
                deprecation: None,
            };
            attributes.insert(nested.type_name.clone(), rule);
        }
        Ok(Self { attributes })
    }

    fn require_replace(&mut self, path: &[&str]) -> eyre::Result<()> {
        let [name, rest @ ..] = path else {
            bail!("empty attribute path");
        };
        let rule = self
            .attributes
            .get_mut(*name)
            .ok_or_else(|| eyre!("no attribute {name:?}"))?;
        if rest.is_empty() {
            rule.requires_replace = true;
            return Ok(());
        }
        let ty = &rule.ty;
        let nested = rule.nested.as_mut().ok_or_else(|| {
            eyre!(
                "{name:?} has the plain type {ty}, whose parts can't be told apart; mark {name:?} itself \
                 `requires_replace`"
            )
        })?;
        nested.replace_inside = true;
        nested.rules.require_replace(rest)
    }

    /// Terraform's proposal for a new object, with write-only values removed and the computed attributes the user
    /// didn't set unknown.
    pub(crate) fn plan_create(&self, mut proposed: Value, config: &Value) -> Value {
        self.strip_write_only(proposed.raw_mut());
        self.mark_unknown(proposed.raw_mut(), Some(config.raw()), None);
        proposed
    }

    /// Terraform's proposal for an existing object, and the `requires_replace` attributes that changed. Replacing
    /// plans like [`Self::plan_create`]. Otherwise, if anything changed, computed attributes are unknown in new nested
    /// objects and `unknown_on_update` attributes are unknown.
    pub(crate) fn plan_update(
        &self,
        prior: &Value,
        mut proposed: Value,
        config: &Value,
    ) -> (Value, Vec<AttributePath>) {
        self.strip_write_only(proposed.raw_mut());
        let mut replace = Vec::new();
        self.requires_replace(
            prior.raw(),
            proposed.raw(),
            &AttributePath::default(),
            &mut replace,
        );
        if !replace.is_empty() {
            self.mark_unknown(proposed.raw_mut(), Some(config.raw()), None);
        } else if *prior != proposed {
            self.mark_unknown(proposed.raw_mut(), Some(config.raw()), Some(prior.raw()));
            for (name, rule) in &self.attributes {
                if rule.unknown_on_update {
                    proposed.set_unknown(name);
                }
            }
        }
        (proposed, replace)
    }

    /// Removes write-only values, which Terraform passes in the config but never accepts in plans or states.
    pub(crate) fn strip_write_only(&self, raw: &mut Msgpack) {
        let Msgpack::Map(entries) = raw else {
            return;
        };
        for (key, value) in entries {
            let Some(rule) = key.as_str().and_then(|name| self.attributes.get(name)) else {
                continue;
            };
            if rule.write_only {
                *value = Msgpack::Nil;
            } else if let Some(nested) = &rule.nested {
                nested.for_each_object(value, |object| nested.rules.strip_write_only(object));
            }
        }
    }

    /// Puts the write-only values from `config` back into `planned`, for the resource to apply.
    pub(crate) fn with_write_only(&self, planned: &mut Msgpack, config: &Msgpack) {
        let Msgpack::Map(entries) = planned else {
            return;
        };
        for (key, value) in entries {
            let Some(name) = key.as_str() else {
                continue;
            };
            let Some(rule) = self.attributes.get(name) else {
                continue;
            };
            let config = value::attribute(config, name).unwrap_or(&Msgpack::Nil);
            if rule.write_only {
                value.clone_from(config);
                continue;
            }
            let Some(nested) = &rule.nested else {
                continue;
            };
            match (nested.nesting, value) {
                (Nesting::Single, value) => nested.rules.with_write_only(value, config),
                (Nesting::List, Msgpack::Array(items)) => {
                    for (i, item) in items.iter_mut().enumerate() {
                        nested.rules.with_write_only(item, element(config, i));
                    }
                }
                (Nesting::Map, Msgpack::Map(items)) => {
                    for (key, item) in items {
                        let config = entry(config, key).unwrap_or(&Msgpack::Nil);
                        nested.rules.with_write_only(item, config);
                    }
                }
                // Sets can't contain write-only attributes, see `Rule::attribute`.
                _ => {}
            }
        }
    }

    /// Marks the computed attributes the user didn't set as unknown, in objects without a `prior` counterpart.
    /// `config` is `None` inside sets, whose elements can't be matched to the config; the proposal then stands in for
    /// it, as Terraform takes set values from the config.
    fn mark_unknown(
        &self,
        proposed: &mut Msgpack,
        config: Option<&Msgpack>,
        prior: Option<&Msgpack>,
    ) {
        let Msgpack::Map(entries) = proposed else {
            return;
        };
        let new = prior.is_none_or(Msgpack::is_nil);
        for (key, value) in entries {
            let Some(name) = key.as_str() else {
                continue;
            };
            let Some(rule) = self.attributes.get(name) else {
                continue;
            };
            let config =
                config.map(|config| value::attribute(config, name).unwrap_or(&Msgpack::Nil));
            if rule.computed && new && config.map_or(value.is_nil(), Msgpack::is_nil) {
                *value = value::unknown();
                continue;
            }
            if let Some(nested) = &rule.nested {
                let prior = prior.and_then(|prior| value::attribute(prior, name));
                nested.mark_unknown(value, config, prior);
            }
        }
    }

    fn requires_replace(
        &self,
        prior: &Msgpack,
        proposed: &Msgpack,
        path: &AttributePath,
        replace: &mut Vec<AttributePath>,
    ) {
        for (name, rule) in &self.attributes {
            let nested = rule.nested.as_ref().filter(|nested| nested.replace_inside);
            if !rule.requires_replace && nested.is_none() {
                continue;
            }
            let prior = value::attribute(prior, name).unwrap_or(&Msgpack::Nil);
            let proposed = value::attribute(proposed, name).unwrap_or(&Msgpack::Nil);
            let path = path.clone().then(name);
            if rule.requires_replace {
                if !equivalent(prior, proposed, &rule.ty) {
                    replace.push(path);
                }
            } else if let Some(nested) = nested {
                nested.requires_replace(prior, proposed, path, replace);
            }
        }
    }

    /// Only the `requires_replace` attributes of an object, everything else null.
    fn project(&self, raw: &Msgpack) -> Msgpack {
        let Msgpack::Map(entries) = raw else {
            return raw.clone();
        };
        let entries = entries.iter().map(|(key, value)| {
            let value = match key.as_str().and_then(|name| self.attributes.get(name)) {
                Some(rule) if rule.requires_replace => value.clone(),
                Some(Rule {
                    nested: Some(nested),
                    ..
                }) if nested.replace_inside => nested.project(value),
                _ => Msgpack::Nil,
            };
            (key.clone(), value)
        });
        Msgpack::Map(entries.collect())
    }

    /// Warnings for the deprecated attributes set in `config`.
    pub(crate) fn deprecations(&self, config: &Value) -> Diagnostics {
        let mut warnings = Diagnostics::new();
        self.deprecated(config.raw(), &AttributePath::default(), &mut warnings);
        warnings
    }

    fn deprecated(&self, config: &Msgpack, path: &AttributePath, warnings: &mut Diagnostics) {
        let Msgpack::Map(entries) = config else {
            return;
        };
        for (key, value) in entries {
            let Some(name) = key.as_str() else {
                continue;
            };
            let Some(rule) = self.attributes.get(name) else {
                continue;
            };
            if value.is_nil() {
                continue;
            }
            let path = path.clone().then(name);
            if let Some(message) = &rule.deprecation {
                let warning = Diagnostic::warning("Argument is deprecated", message.clone())
                    .with_attribute(path.clone());
                // Every element of a set reports at the set.
                if !warnings.contains(&warning) {
                    warnings.push(warning);
                }
            }
            if let Some(nested) = &rule.nested {
                nested.deprecated(value, &path, warnings);
            }
        }
    }
}

impl Rule {
    fn attribute(attribute: &Attribute, in_set: bool) -> eyre::Result<Self> {
        ensure!(
            !(attribute.write_only && in_set),
            "write-only attributes can't be inside a set, Terraform doesn't support it"
        );
        let ty = Type::implied_by_attribute(attribute)?;
        let nested = match &attribute.nested_type {
            None => None,
            Some(object) => {
                let nesting = match object::NestingMode::try_from(object.nesting) {
                    Ok(object::NestingMode::Single) => Nesting::Single,
                    Ok(object::NestingMode::List) => Nesting::List,
                    Ok(object::NestingMode::Set) => Nesting::Set,
                    Ok(object::NestingMode::Map) => Nesting::Map,
                    _ => bail!("invalid nesting mode"),
                };
                let in_set = in_set || nesting == Nesting::Set;
                let mut attributes = BTreeMap::new();
                for inner in &object.attributes {
                    let rule = Self::attribute(inner, in_set)
                        .wrap_err_with(|| format!("attribute {:?}", inner.name))?;
                    attributes.insert(inner.name.clone(), rule);
                }
                Some(Nested::new(nesting, Rules { attributes }, &ty))
            }
        };
        Ok(Self {
            ty,
            computed: attribute.computed,
            write_only: attribute.write_only,
            requires_replace: false,
            unknown_on_update: false,
            deprecation: attribute
                .deprecated
                .then(|| attribute.deprecation_message.clone()),
            nested,
        })
    }
}

impl Nested {
    fn new(nesting: Nesting, rules: Rules, ty: &Type) -> Self {
        let object = match (nesting, ty) {
            (Nesting::List, Type::List(object))
            | (Nesting::Set, Type::Set(object))
            | (Nesting::Map, Type::Map(object)) => object.as_ref().clone(),
            _ => ty.clone(),
        };
        Self {
            nesting,
            rules,
            object,
            replace_inside: false,
        }
    }

    /// Calls `f` with every object of a nested value. Null and unknown values have none.
    fn for_each_object(&self, raw: &mut Msgpack, mut f: impl FnMut(&mut Msgpack)) {
        match (self.nesting, raw) {
            (Nesting::Single, raw) => f(raw),
            (Nesting::List | Nesting::Set, Msgpack::Array(items)) => items.iter_mut().for_each(f),
            (Nesting::Map, Msgpack::Map(entries)) => entries.iter_mut().for_each(|(_, v)| f(v)),
            _ => {}
        }
    }

    /// Pairs every object with its config and prior counterparts: by index in lists, by key in maps and, for sets,
    /// the equal prior element (which only an unchanged element has).
    fn mark_unknown(
        &self,
        proposed: &mut Msgpack,
        config: Option<&Msgpack>,
        prior: Option<&Msgpack>,
    ) {
        let rules = &self.rules;
        match (self.nesting, proposed) {
            (Nesting::Single, proposed) => rules.mark_unknown(proposed, config, prior),
            (Nesting::List, Msgpack::Array(items)) => {
                for (i, item) in items.iter_mut().enumerate() {
                    let config = config.map(|config| element(config, i));
                    let prior = prior.and_then(|prior| prior.as_array()?.get(i));
                    rules.mark_unknown(item, config, prior);
                }
            }
            (Nesting::Map, Msgpack::Map(entries)) => {
                for (key, item) in entries {
                    let config = config.map(|config| entry(config, key).unwrap_or(&Msgpack::Nil));
                    let prior = prior.and_then(|prior| entry(prior, key));
                    rules.mark_unknown(item, config, prior);
                }
            }
            (Nesting::Set, Msgpack::Array(items)) => {
                for item in items {
                    let prior = prior.and_then(|prior| {
                        prior
                            .as_array()?
                            .iter()
                            .find(|prior| equivalent(prior, item, &self.object))
                    });
                    rules.mark_unknown(item, None, prior);
                }
            }
            _ => {}
        }
    }

    /// Lists compare by index and maps by key, so adding or removing an object that sets a `requires_replace`
    /// attribute counts as a change. Sets compare as a whole.
    fn requires_replace(
        &self,
        prior: &Msgpack,
        proposed: &Msgpack,
        path: AttributePath,
        replace: &mut Vec<AttributePath>,
    ) {
        if matches!(prior, Msgpack::Ext(..)) || matches!(proposed, Msgpack::Ext(..)) {
            // Terraform compares the values at the path itself, and an unknown may well differ.
            replace.push(path);
            return;
        }
        let rules = &self.rules;
        match self.nesting {
            Nesting::Single => rules.requires_replace(prior, proposed, &path, replace),
            Nesting::List => {
                let (prior, proposed) = (elements(prior), elements(proposed));
                for i in 0..prior.len().max(proposed.len()) {
                    rules.requires_replace(
                        prior.get(i).unwrap_or(&Msgpack::Nil),
                        proposed.get(i).unwrap_or(&Msgpack::Nil),
                        &path.clone().index(i as i64),
                        replace,
                    );
                }
            }
            Nesting::Map => {
                let keys: BTreeSet<&str> = [prior, proposed]
                    .into_iter()
                    .filter_map(Msgpack::as_map)
                    .flatten()
                    .filter_map(|(key, _)| key.as_str())
                    .collect();
                for key in keys {
                    let get = |raw| value::attribute(raw, key).unwrap_or(&Msgpack::Nil);
                    rules.requires_replace(
                        get(prior),
                        get(proposed),
                        &path.clone().key(key),
                        replace,
                    );
                }
            }
            Nesting::Set => {
                // Elements without any `requires_replace` value don't count, as for lists and maps.
                let project = |raw| -> Vec<Msgpack> {
                    elements(raw)
                        .iter()
                        .map(|element| rules.project(element))
                        .filter(|projected| !is_blank(projected))
                        .collect()
                };
                let equal = |a: &Msgpack, b: &Msgpack| equivalent(a, b, &self.object);
                if !same_members(&project(prior), &project(proposed), equal) {
                    replace.push(path);
                }
            }
        }
    }

    fn project(&self, raw: &Msgpack) -> Msgpack {
        match (self.nesting, raw) {
            (Nesting::Single, raw) => self.rules.project(raw),
            (Nesting::List | Nesting::Set, Msgpack::Array(items)) => {
                Msgpack::Array(items.iter().map(|item| self.rules.project(item)).collect())
            }
            (Nesting::Map, Msgpack::Map(entries)) => Msgpack::Map(
                entries
                    .iter()
                    .map(|(key, item)| (key.clone(), self.rules.project(item)))
                    .collect(),
            ),
            (_, raw) => raw.clone(),
        }
    }

    fn deprecated(&self, config: &Msgpack, path: &AttributePath, warnings: &mut Diagnostics) {
        let rules = &self.rules;
        match (self.nesting, config) {
            (Nesting::Single, config) => rules.deprecated(config, path, warnings),
            (Nesting::List, Msgpack::Array(items)) => {
                for (i, item) in (0..).zip(items) {
                    rules.deprecated(item, &path.clone().index(i), warnings);
                }
            }
            (Nesting::Set, Msgpack::Array(items)) => {
                for item in items {
                    rules.deprecated(item, path, warnings);
                }
            }
            (Nesting::Map, Msgpack::Map(entries)) => {
                for (key, item) in entries {
                    if let Some(key) = key.as_str() {
                        rules.deprecated(item, &path.clone().key(key), warnings);
                    }
                }
            }
            _ => {}
        }
    }
}

fn elements(raw: &Msgpack) -> &[Msgpack] {
    raw.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn element(raw: &Msgpack, index: usize) -> &Msgpack {
    elements(raw).get(index).unwrap_or(&Msgpack::Nil)
}

fn entry<'a>(raw: &'a Msgpack, key: &Msgpack) -> Option<&'a Msgpack> {
    raw.as_map()?
        .iter()
        .find(|(candidate, _)| candidate == key)
        .map(|(_, value)| value)
}

/// Null, or made of nulls only.
fn is_blank(raw: &Msgpack) -> bool {
    match raw {
        Msgpack::Nil => true,
        Msgpack::Map(entries) => entries.iter().all(|(_, value)| is_blank(value)),
        Msgpack::Array(items) => items.iter().all(is_blank),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
