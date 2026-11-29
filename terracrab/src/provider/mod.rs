//! The traits a provider implements. [`crate::server::service::ProviderService`] translates gRPC calls into calls on
//! these.
//!
//! The managed resource lifecycle, as Terraform drives it during `plan` and `apply`:
//!
//! ```text
//! Validate ──► Read (refresh) ──► Plan ──► (user confirms) ──► Plan again ──► Apply
//! ```
//!
//! Resources implement [`TypedResource`] on a `#[derive(TfResource)]` model. Everything the model declares (schema,
//! validators, defaults, replacement, unknown computed values) is applied for them; they only talk to the API.

use std::future::Future;

use serde_json::Value as Json;

use crate::diagnostics::Diagnostics;
use crate::proto::tfplugin6::{AttributePath, Diagnostic};
use crate::schema::{TfResource, TfSchema};
use crate::value::{self, State, Value};

mod resource;
pub(crate) mod rules;
pub use resource::Resource;

/// The configured provider, shared by resource operations.
pub trait Provider: Sized + Send + Sync + 'static {
    /// The provider block. Its schema and validators come from `#[derive(TfSchema)]`. Fields that may be unknown
    /// (values depending on resources that don't exist yet) need [`crate::value::Attr`], otherwise configuring
    /// fails with an error naming the attribute.
    type Config: TfSchema + serde::de::DeserializeOwned + Send + Sync;

    /// All managed resource types: `vec![Box::new(Fleet), Box::new(Release)]`.
    fn resources() -> Resources<Self>;

    /// Checks across attributes, after the declared validators ran. Skipped while values are unknown, e.g. during
    /// `terraform validate` with variables.
    fn validate(_config: &Self::Config) -> impl Future<Output = Diagnostics> + Send {
        async { Diagnostics::new() }
    }

    /// Constructs the provider from its configuration, before any resource is read, planned or applied.
    fn configure(config: Self::Config) -> impl Future<Output = Result<Self, Diagnostics>> + Send;

    /// Awaited once after the server drains if configuration succeeded, including after a graceful Ctrl-C.
    /// A forced process exit cannot run this hook.
    fn on_shutdown(&self) -> impl Future<Output = ()> + Send {
        async {}
    }
}

pub type Resources<P> = Vec<Box<dyn Resource<P>>>;

/// A managed resource on a typed model. The only methods without a default are the API calls.
///
/// Implement the hooks with ordinary `async fn`. Their futures must be `Send`
/// so the server can run resource operations on its multithreaded runtime.
pub trait TypedResource<P: Provider>: Send + Sync + 'static {
    type Model: TfResource;

    /// Checks across attributes, after the declared validators ran. Runs before `configure`, so no API access here.
    /// Skipped while values are unknown.
    fn validate(&self, _config: &Self::Model) -> impl Future<Output = Diagnostics> + Send {
        async { Diagnostics::new() }
    }

    /// Refreshes `state` from the real world. Returns `None` when the object no longer exists, which makes
    /// Terraform plan to create it again.
    fn read(
        &self,
        provider: &P,
        state: Self::Model,
    ) -> impl Future<Output = Result<Option<Self::Model>, Diagnostics>> + Send;

    /// Adjusts a create or update plan after the declared rules were applied. For destroys, see [`Self::plan_delete`].
    fn plan(
        &self,
        _provider: &P,
        _plan: &mut TypedPlan<Self::Model>,
    ) -> impl Future<Output = Result<(), Diagnostics>> + Send {
        async { Ok(()) }
    }

    /// Checks a proposed destroy against the prior state. Warnings accompany the null
    /// plan; an error blocks it. Leave the actual deletion to [`Self::delete`].
    fn plan_delete(
        &self,
        _provider: &P,
        _prior: &Self::Model,
    ) -> impl Future<Output = Diagnostics> + Send {
        async { Diagnostics::new() }
    }

    /// Creates the object and returns its state. Fill in unknowns and preserve values already known in `planned`.
    /// If it fails after the object was created, return [`ApplyError::partial`] so Terraform keeps track of it.
    fn create(
        &self,
        provider: &P,
        planned: Self::Model,
    ) -> impl Future<Output = Result<Self::Model, ApplyError<Self::Model>>> + Send;

    /// Updates the object in place and returns its state, with the same guarantees as [`Self::create`].
    /// Only called when no `requires_replace` attribute changed.
    fn update(
        &self,
        _provider: &P,
        _prior: Self::Model,
        _planned: Self::Model,
    ) -> impl Future<Output = Result<Self::Model, ApplyError<Self::Model>>> + Send {
        async {
            Err(Diagnostic::error(
                "Update not supported",
                format!("{} can't be updated in place.", Self::Model::TYPE_NAME),
            )
            .into())
        }
    }

    fn delete(
        &self,
        provider: &P,
        state: Self::Model,
    ) -> impl Future<Output = Result<(), Diagnostics>> + Send;

    /// `terraform import`: builds a state from a user supplied ID, `None` if there's no such object. Terraform calls
    /// `read` on it right after.
    fn import(
        &self,
        _provider: &P,
        _id: &str,
    ) -> impl Future<Output = Result<Option<Self::Model>, Diagnostics>> + Send {
        async {
            Err(Diagnostic::error(
                "Import not supported",
                format!("{} can't be imported.", Self::Model::TYPE_NAME),
            )
            .into())
        }
    }

    /// Migrates stored state (JSON, as in the state file) written with schema `version` to the current schema
    /// version. Only called when `version` is older than the model's `#[tf(version)]`.
    fn upgrade_state(&self, version: i64, _state: Json) -> Result<Json, Diagnostics> {
        Err(Diagnostic::error(
            "Unsupported state version",
            format!(
                "{} has no migration for state version {version}.",
                Self::Model::TYPE_NAME
            ),
        )
        .into())
    }
}

/// A failed `create` or `update`.
///
/// Without a state, Terraform keeps the prior state: nothing on create, the old object on update. With one (see
/// [`ApplyError::partial`]), Terraform records it, and marks a created object as tainted, so the next apply replaces
/// it instead of leaving it behind.
pub struct ApplyError<M: TfResource> {
    pub diagnostics: Diagnostics,
    pub state: Option<M>,
}

/// A failed apply as the server sees it, see [`ApplyError`].
pub struct ApplyFailure {
    pub diagnostics: Diagnostics,
    pub state: Option<State>,
}

/// A plan as [`TypedResource::plan`] sees it.
pub struct TypedPlan<R> {
    /// Current state, `None` when creating.
    pub prior: Option<R>,
    pub config: R,
    /// Terraform's proposal with the declared rules applied: defaults filled in, write-only values removed, computed
    /// attributes unknown where they'll change.
    pub planned: R,
    /// Attributes forcing replacement. When not empty, Terraform plans the new object again as a create.
    pub requires_replace: Vec<AttributePath>,
}

/// What Terraform asks a resource to plan, with the declared schema rules already applied to `planned`: Terraform's
/// proposal (the config, with computed attributes the user didn't set taken from the prior state) without write-only
/// values, and computed attributes unknown where they'll change.
#[derive(Debug, Clone)]
pub enum PlanRequest {
    Create {
        planned: Value,
        config: Value,
    },
    Update {
        prior: Value,
        planned: Value,
        config: Value,
        /// The `requires_replace` attributes that changed. When not empty, `planned` is planned like a new object.
        requires_replace: Vec<AttributePath>,
    },
    Delete {
        prior: Value,
    },
}

/// The planned state, replacement paths, and warnings returned by [`Resource::plan`].
pub struct Plan {
    pub planned: State,
    /// Attributes whose change can't be done in place, so Terraform destroys and recreates the resource instead.
    pub requires_replace: Vec<AttributePath>,
    /// Non-fatal diagnostics returned alongside the planned state.
    pub warnings: Diagnostics,
}

impl<M: TfResource> ApplyError<M> {
    /// Fails, but reports the fully known `state` of the object that now exists.
    pub fn partial(state: M, diagnostics: impl Into<Diagnostics>) -> Self {
        Self {
            diagnostics: diagnostics.into(),
            state: Some(state),
        }
    }
}

impl<M: TfResource> From<Diagnostics> for ApplyError<M> {
    fn from(diagnostics: Diagnostics) -> Self {
        Self {
            diagnostics,
            state: None,
        }
    }
}

impl<M: TfResource> From<Diagnostic> for ApplyError<M> {
    fn from(diagnostic: Diagnostic) -> Self {
        Diagnostics::from(diagnostic).into()
    }
}

impl<M: TfResource> From<value::Error> for ApplyError<M> {
    fn from(error: value::Error) -> Self {
        Diagnostics::from(error).into()
    }
}

impl From<Diagnostics> for ApplyFailure {
    fn from(diagnostics: Diagnostics) -> Self {
        Self {
            diagnostics,
            state: None,
        }
    }
}

impl From<value::Error> for ApplyFailure {
    fn from(error: value::Error) -> Self {
        Diagnostics::from(error).into()
    }
}

impl<M: TfResource> From<ApplyError<M>> for ApplyFailure {
    fn from(error: ApplyError<M>) -> Self {
        Self {
            diagnostics: error.diagnostics,
            state: error.state.map(State::new),
        }
    }
}
