use std::future::Future;
use std::pin::Pin;

use serde_json::Value as Json;

use super::{ApplyFailure, Plan, PlanRequest, Provider, TypedPlan, TypedResource};
use crate::diagnostics::{Diagnostics, has_errors};
use crate::proto::tfplugin6::Schema;
use crate::schema::{TfResource, TfSchema, TfType, Validate};
use crate::value::{State, Value};

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A resource as the server sees it, operating on Terraform values.
///
/// Every [`TypedResource`] implements it, which is what resources normally implement. Implement it directly only to
/// work on Terraform values without a typed model.
pub trait Resource<P: Provider>: Send + Sync + 'static {
    fn type_name(&self) -> &'static str;
    fn schema(&self) -> Schema;
    /// Attributes whose change replaces the resource, as attribute names from the top, e.g. `[["rule", "port"]]`.
    fn replace_paths(&self) -> Vec<Vec<&'static str>> {
        Vec::new()
    }
    /// Top level computed attributes that are unknown whenever the resource changes in place.
    fn unknown_on_update(&self) -> &'static [&'static str] {
        &[]
    }
    fn validate<'a>(&'a self, config: &'a Value) -> BoxFuture<'a, Diagnostics>;
    fn read<'a>(
        &'a self,
        provider: &'a P,
        state: Value,
    ) -> BoxFuture<'a, Result<Option<State>, Diagnostics>>;
    /// Adjusts a plan, which already follows the rules declared in the schema (see [`PlanRequest`]).
    fn plan<'a>(
        &'a self,
        provider: &'a P,
        request: PlanRequest,
    ) -> BoxFuture<'a, Result<Plan, Diagnostics>>;
    fn create<'a>(
        &'a self,
        provider: &'a P,
        planned: Value,
    ) -> BoxFuture<'a, Result<State, ApplyFailure>>;
    fn update<'a>(
        &'a self,
        provider: &'a P,
        prior: Value,
        planned: Value,
    ) -> BoxFuture<'a, Result<State, ApplyFailure>>;
    fn delete<'a>(
        &'a self,
        provider: &'a P,
        state: Value,
    ) -> BoxFuture<'a, Result<(), Diagnostics>>;
    fn import<'a>(
        &'a self,
        provider: &'a P,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Option<State>, Diagnostics>>;
    fn upgrade_state(&self, version: i64, state: Json) -> Result<Json, Diagnostics>;
}

impl<P: Provider, R: TypedResource<P>> Resource<P> for R {
    fn type_name(&self) -> &'static str {
        R::Model::TYPE_NAME
    }

    fn schema(&self) -> Schema {
        R::Model::schema()
    }

    fn replace_paths(&self) -> Vec<Vec<&'static str>> {
        R::Model::replace_paths()
    }

    fn unknown_on_update(&self) -> &'static [&'static str] {
        R::Model::UNKNOWN_ON_UPDATE
    }

    fn validate<'a>(&'a self, config: &'a Value) -> BoxFuture<'a, Diagnostics> {
        Box::pin(async move {
            match config.decode::<R::Model>() {
                Ok(config) => {
                    let mut diagnostics = config.validate();
                    diagnostics.extend(TypedResource::validate(self, &config).await);
                    diagnostics
                }
                Err(error) if error.is_unknown() => Diagnostics::new(),
                Err(error) => error.into(),
            }
        })
    }

    fn read<'a>(
        &'a self,
        provider: &'a P,
        state: Value,
    ) -> BoxFuture<'a, Result<Option<State>, Diagnostics>> {
        Box::pin(async move {
            let state = TypedResource::read(self, provider, state.decode()?).await?;
            Ok(state.map(State::new))
        })
    }

    fn plan<'a>(
        &'a self,
        provider: &'a P,
        request: PlanRequest,
    ) -> BoxFuture<'a, Result<Plan, Diagnostics>> {
        Box::pin(async move {
            let (prior, planned, config, requires_replace) = match request {
                PlanRequest::Create { planned, config } => (None, planned, config, Vec::new()),
                PlanRequest::Update {
                    prior,
                    planned,
                    config,
                    requires_replace,
                } => (Some(prior), planned, config, requires_replace),
                PlanRequest::Delete { prior } => {
                    let prior = prior.decode()?;
                    let diagnostics = self.plan_delete(provider, &prior).await;
                    if has_errors(&diagnostics) {
                        return Err(diagnostics);
                    }
                    return Ok(Plan {
                        planned: State::null(),
                        requires_replace: Vec::new(),
                        warnings: diagnostics,
                    });
                }
            };

            let mut planned: R::Model = planned.decode()?;
            planned.apply_defaults(&config);
            let mut plan = TypedPlan {
                prior: prior.map(|prior| prior.decode()).transpose()?,
                config: config.decode()?,
                planned,
                requires_replace,
            };
            TypedResource::plan(self, provider, &mut plan).await?;

            Ok(Plan {
                planned: State::new(plan.planned),
                requires_replace: plan.requires_replace,
                warnings: Diagnostics::new(),
            })
        })
    }

    fn create<'a>(
        &'a self,
        provider: &'a P,
        planned: Value,
    ) -> BoxFuture<'a, Result<State, ApplyFailure>> {
        Box::pin(async move {
            let state = TypedResource::create(self, provider, planned.decode()?).await?;
            Ok(State::new(state))
        })
    }

    fn update<'a>(
        &'a self,
        provider: &'a P,
        prior: Value,
        planned: Value,
    ) -> BoxFuture<'a, Result<State, ApplyFailure>> {
        Box::pin(async move {
            let state =
                TypedResource::update(self, provider, prior.decode()?, planned.decode()?).await?;
            Ok(State::new(state))
        })
    }

    fn delete<'a>(
        &'a self,
        provider: &'a P,
        state: Value,
    ) -> BoxFuture<'a, Result<(), Diagnostics>> {
        Box::pin(async move { TypedResource::delete(self, provider, state.decode()?).await })
    }

    fn import<'a>(
        &'a self,
        provider: &'a P,
        id: &'a str,
    ) -> BoxFuture<'a, Result<Option<State>, Diagnostics>> {
        Box::pin(async move {
            Ok(TypedResource::import(self, provider, id)
                .await?
                .map(State::new))
        })
    }

    fn upgrade_state(&self, version: i64, state: Json) -> Result<Json, Diagnostics> {
        TypedResource::upgrade_state(self, version, state)
    }
}
