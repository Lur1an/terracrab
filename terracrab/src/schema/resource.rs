//! The model of a managed resource, implemented by `#[derive(TfResource)]`.
//!
//! On top of the schema, the derive generates everything Terraform's planning rules need, so a resource only
//! implements its API calls ([`crate::provider::TypedResource`]):
//! - the type name and replacement rules;
//! - defaults, filled in when planning;
//! - which computed attributes change on update.

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::TfSchema;

/// A resource model. Implemented by `#[derive(TfResource)]`.
pub trait TfResource: TfSchema + Serialize + DeserializeOwned + Send + Sync + 'static {
    /// Resource type name as used in configuration, e.g. `example_server`.
    const TYPE_NAME: &'static str;
    /// Computed attributes marked `unknown_on_update`, planned unknown whenever the resource changes in place.
    const UNKNOWN_ON_UPDATE: &'static [&'static str];

    /// Fills in declared defaults for attributes the user left out of `config`.
    fn apply_defaults(&mut self, config: &crate::value::Value);
}
