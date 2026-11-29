//! The `tfplugin6.Provider` gRPC service, adapting Terraform's RPCs to [`Provider`] and [`Resource`].
//!
//! Rough call order for `terraform apply`:
//!
//! ```text
//! GetProviderSchema            schemas for the provider block and every resource type
//! ValidateProviderConfig       static checks on the provider block
//! ValidateResourceConfig       static checks on each resource block
//! ConfigureProvider            once: credentials, API client
//! UpgradeResourceState         per resource in state: migrate the raw JSON state to the current schema version
//! ReadResource                 per resource in state: refresh
//! PlanResourceChange           per resource: produce the plan
//! ── plan shown, user confirms ──
//! PlanResourceChange           again, now with more values known
//! ApplyResourceChange          per changed resource
//! StopProvider / Shutdown      cancel in-flight work / exit
//! ```
//!
//! Every Terraform command starts a fresh plugin process, so nothing is cached between runs. `terraform plan` stops
//! after the first round of planning, `terraform import` calls `ImportResourceState` followed by `ReadResource`.
//!
//! User facing failures (bad config, API errors, values that don't match the schema) are returned as diagnostics.
//! Features we don't offer (data sources, ephemeral resources, list resources, actions, state stores) answer
//! `Unimplemented`; Terraform only calls those for schemas we'd have announced, so it shouldn't happen.

use std::collections::HashMap;
use std::future::Future;
use std::sync::OnceLock;

use eyre::WrapErr;
use tokio_util::sync::CancellationToken;
use tonic::{Request, Response, Status, Streaming, async_trait};

use crate::diagnostics::Diagnostics;
use crate::proto::tfplugin6::{
    AttributePath, Diagnostic, DynamicValue, Schema, ServerCapabilities, apply_resource_change,
    call_function, close_ephemeral_resource, configure_provider, configure_state_store,
    delete_state, generate_resource_config, get_functions, get_metadata, get_provider_schema,
    get_resource_identity_schemas, get_states, import_resource_state, invoke_action, list_resource,
    lock_state, move_resource_state, open_ephemeral_resource, plan_action, plan_resource_change,
    provider_server, read_data_source, read_resource, read_state_bytes, renew_ephemeral_resource,
    stop_provider, unlock_state, upgrade_resource_identity, upgrade_resource_state,
    validate_action_config, validate_data_resource_config, validate_ephemeral_resource_config,
    validate_list_resource_config, validate_provider_config, validate_resource_config,
    validate_state_store, write_state_bytes,
};
use crate::provider::rules::Rules;
use crate::provider::{ApplyFailure, PlanRequest, Provider, Resource};
use crate::schema::{TfSchema, TfType, Validate};
use std::sync::Arc;

use crate::value::{self, State, Type, Value};

type RpcResult<T> = Result<Response<T>, Status>;

/// A schema together with the value type and rules it implies, computed once at startup.
struct ProviderSchema {
    schema: Schema,
    ty: Arc<Type>,
    rules: Rules,
}

impl ProviderSchema {
    fn new(
        schema: Schema,
        replace: &[Vec<&str>],
        unknown_on_update: &[&str],
    ) -> eyre::Result<Self> {
        Ok(Self {
            ty: Arc::new(Type::implied_by(&schema)?),
            rules: Rules::new(&schema, replace, unknown_on_update)?,
            schema,
        })
    }

    fn decode(&self, value: Option<&DynamicValue>) -> Result<Value, Diagnostics> {
        Value::from_dynamic_value(value, self.ty.clone())
            .map_err(|e| Diagnostic::error("Invalid value from Terraform", e.to_string()).into())
    }

    /// `planned` with the write-only values from `config`, which Terraform leaves out of plans.
    fn with_write_only(&self, mut planned: Value, config: &Value) -> Value {
        self.rules.with_write_only(planned.raw_mut(), config.raw());
        planned
    }

    /// Encodes a state going back to Terraform, which must never contain write-only values.
    fn encode(&self, state: &State) -> Result<rmpv::Value, Diagnostics> {
        let mut raw = state.encode(&self.ty).map_err(|e| {
            Diagnostics::from(Diagnostic::error(
                "Provider produced an invalid value",
                e.to_string(),
            ))
        })?;
        self.rules.strip_write_only(&mut raw);
        Ok(raw)
    }

    /// Encodes a state that must be wholly known: everything but plans.
    fn encode_known(&self, state: &State) -> Result<rmpv::Value, Diagnostics> {
        let raw = self.encode(state)?;
        match value::unknown_path(&raw, &self.ty) {
            None => Ok(raw),
            Some(path) => Err(unknown_in_state(path).into()),
        }
    }

    /// Encodes the state after an apply, successful or not. Unknown values are an error, but they're recorded as null
    /// rather than dropping the state, so Terraform keeps track of the object. `None` if the state doesn't fit the
    /// schema at all.
    fn settle(&self, state: &State, diagnostics: &mut Diagnostics) -> Option<rmpv::Value> {
        let mut raw = match self.encode(state) {
            Ok(raw) => raw,
            Err(errors) => {
                diagnostics.extend(errors);
                diagnostics.push(Diagnostic::error(
                    "Object may be untracked",
                    "The provider's state for the object doesn't fit its schema, so Terraform keeps the prior \
                     state. If the object was created or changed, import or fix it by hand.",
                ));
                return None;
            }
        };
        if let Some(path) = value::unknown_path(&raw, &self.ty) {
            diagnostics.push(unknown_in_state(path));
            value::null_unknowns(&mut raw);
        }
        Some(raw)
    }
}

fn unknown_in_state(path: AttributePath) -> Diagnostic {
    let diagnostic = Diagnostic::error(
        "Provider produced an invalid value",
        "Every value in the returned state must be known.",
    );
    if path.steps.is_empty() {
        diagnostic
    } else {
        diagnostic.with_attribute(path)
    }
}

struct RegisteredResource<P: Provider> {
    resource: Box<dyn Resource<P>>,
    typed: ProviderSchema,
}

pub struct ProviderService<P: Provider> {
    provider_schema: ProviderSchema,
    resources: HashMap<&'static str, RegisteredResource<P>>,
    /// Created by `ConfigureProvider` and shared by resource operations.
    provider: OnceLock<P>,
    /// Cancelled by `StopProvider`, aborts in-flight resource operations.
    stop: CancellationToken,
}

impl<P: Provider> ProviderService<P> {
    /// Fails if a schema is invalid or two resources share a type name.
    pub fn new(stop: CancellationToken) -> eyre::Result<Self> {
        eyre::ensure!(
            P::Config::replace_paths().is_empty(),
            "provider schema: `requires_replace` only applies to resources"
        );
        let provider_schema =
            ProviderSchema::new(P::Config::schema(), &[], &[]).wrap_err("provider schema")?;
        let mut resources = HashMap::new();
        for resource in P::resources() {
            let name = resource.type_name();
            let typed = ProviderSchema::new(
                resource.schema(),
                &resource.replace_paths(),
                resource.unknown_on_update(),
            )
            .wrap_err_with(|| format!("{name} schema"))?;
            let previous = resources.insert(name, RegisteredResource { resource, typed });
            eyre::ensure!(previous.is_none(), "resource type {name} registered twice");
        }
        Ok(Self {
            provider_schema,
            resources,
            provider: OnceLock::new(),
            stop,
        })
    }

    pub(super) async fn on_shutdown(&self) {
        if let Some(provider) = self.provider.get() {
            provider.on_shutdown().await;
        }
    }

    fn resource(&self, type_name: &str) -> Result<&RegisteredResource<P>, Diagnostics> {
        self.resources.get(type_name).ok_or_else(|| {
            Diagnostic::error(
                "Unknown resource type",
                format!("This provider doesn't implement {type_name:?}."),
            )
            .into()
        })
    }

    fn provider(&self) -> Result<&P, Diagnostics> {
        self.provider.get().ok_or_else(|| {
            Diagnostic::error(
                "Provider not configured",
                "Terraform called a resource operation before ConfigureProvider.",
            )
            .into()
        })
    }

    /// Runs a resource operation, giving up when Terraform sends `StopProvider`.
    async fn cancellable<T, E: From<Diagnostics>>(
        &self,
        operation: impl Future<Output = Result<T, E>>,
    ) -> Result<T, E> {
        tokio::select! {
            result = operation => result,
            () = self.stop.cancelled() => Err(Diagnostics::from(Diagnostic::error(
                "Operation cancelled",
                "Terraform asked the provider to stop.",
            )).into()),
        }
    }

    fn server_capabilities() -> ServerCapabilities {
        ServerCapabilities {
            // Let resources inspect the prior state in TypedResource::plan_delete.
            plan_destroy: true,
            ..Default::default()
        }
    }

    async fn plan(
        &self,
        request: &plan_resource_change::Request,
    ) -> Result<plan_resource_change::Response, Diagnostics> {
        let entry = self.resource(&request.type_name)?;
        let provider = self.provider()?;
        let rules = &entry.typed.rules;
        let prior = entry.typed.decode(request.prior_state.as_ref())?;
        let proposed = entry.typed.decode(request.proposed_new_state.as_ref())?;
        let config = entry.typed.decode(request.config.as_ref())?;
        let plan_request = match (prior.is_null(), proposed.is_null()) {
            (true, false) => PlanRequest::Create {
                planned: rules.plan_create(proposed, &config),
                config,
            },
            (false, false) => {
                let (planned, requires_replace) = rules.plan_update(&prior, proposed, &config);
                PlanRequest::Update {
                    prior,
                    planned,
                    config,
                    requires_replace,
                }
            }
            (false, true) => PlanRequest::Delete { prior },
            // Nothing exists and nothing should: there's nothing to plan.
            (true, true) => {
                return Ok(plan_resource_change::Response {
                    planned_state: request.proposed_new_state.clone(),
                    ..Default::default()
                });
            }
        };
        let plan = self
            .cancellable(entry.resource.plan(provider, plan_request))
            .await?;
        Ok(plan_resource_change::Response {
            planned_state: Some(value::to_dynamic_value(&entry.typed.encode(&plan.planned)?)),
            requires_replace: plan.requires_replace,
            planned_private: request.prior_private.clone(),
            diagnostics: plan.warnings,
            ..Default::default()
        })
    }

    /// The new state and diagnostics. Without a state, Terraform keeps the prior one.
    async fn apply(
        &self,
        request: &apply_resource_change::Request,
    ) -> (Option<DynamicValue>, Diagnostics) {
        let outcome = async {
            let entry = self.resource(&request.type_name)?;
            let provider = self.provider()?;
            let prior = entry.typed.decode(request.prior_state.as_ref())?;
            let planned = entry.typed.decode(request.planned_state.as_ref())?;
            let config = entry.typed.decode(request.config.as_ref())?;
            let input = entry.typed.with_write_only(planned.clone(), &config);
            let resource = &entry.resource;

            let state = match (prior.is_null(), planned.is_null()) {
                (true, true) => State::null(),
                (true, false) => self.cancellable(resource.create(provider, input)).await?,
                (false, true) => {
                    self.cancellable(resource.delete(provider, prior)).await?;
                    State::null()
                }
                (false, false) => {
                    self.cancellable(resource.update(provider, prior, input))
                        .await?
                }
            };
            Ok::<_, ApplyFailure>((entry, planned, state))
        }
        .await;

        let mut diagnostics = Diagnostics::new();
        let raw = match outcome {
            Ok((entry, planned, state)) => {
                let raw = entry.typed.settle(&state, &mut diagnostics);
                if let Some(raw) = &raw
                    && diagnostics.is_empty()
                    && let Err(errors) = planned.check_applied(raw)
                {
                    diagnostics.extend(errors);
                }
                raw
            }
            // What exists after a partial failure.
            Err(ApplyFailure {
                diagnostics: errors,
                state,
            }) => {
                diagnostics = errors;
                let entry = self.resource(&request.type_name).ok();
                state
                    .zip(entry)
                    .and_then(|(state, entry)| entry.typed.settle(&state, &mut diagnostics))
            }
        };
        match raw {
            Some(raw) => (Some(value::to_dynamic_value(&raw)), diagnostics),
            None => (request.prior_state.clone(), diagnostics),
        }
    }

    fn upgrade(
        &self,
        request: &upgrade_resource_state::Request,
    ) -> Result<DynamicValue, Diagnostics> {
        let entry = self.resource(&request.type_name)?;
        let current = entry.typed.schema.version;
        let raw = request.raw_state.clone().unwrap_or_default();
        if raw.json.is_empty() {
            return Err(Diagnostic::error(
                "Unsupported state format",
                "The state is in the legacy flatmap format, which this provider doesn't read.",
            )
            .into());
        }
        if request.version > current {
            return Err(Diagnostic::error(
                "State from a newer provider",
                format!(
                    "The state of this {} was written with schema version {}, this provider only knows up to {current}.",
                    request.type_name, request.version
                ),
            )
            .into());
        }
        // Only migrations see the state as `serde_json::Value`, otherwise numbers keep all their digits.
        let upgraded = if request.version < current {
            let state = serde_json::from_slice(&raw.json).map_err(|e| {
                Diagnostic::error("Invalid state", format!("State isn't valid JSON: {e}"))
            })?;
            Some(entry.resource.upgrade_state(request.version, state)?)
        } else {
            None
        };

        let raw = upgraded
            .map_or_else(
                || value::from_json_slice(&raw.json, &entry.typed.ty),
                |state| value::from_json(&state, &entry.typed.ty),
            )
            .map_err(|e| Diagnostic::error("Invalid state", e.to_string()))?;
        Ok(value::to_dynamic_value(&raw))
    }
}

fn diagnostics_of<T>(result: &Result<T, Diagnostics>) -> Diagnostics {
    result.as_ref().err().cloned().unwrap_or_default()
}

#[async_trait]
impl<P: Provider> provider_server::Provider for ProviderService<P> {
    // ── Schema & provider configuration ─────────────────────────────────────────────────────────────────────────

    /// Only used by terraform-plugin-mux, Terraform itself calls `GetProviderSchema`.
    async fn get_metadata(
        &self,
        _request: Request<get_metadata::Request>,
    ) -> RpcResult<get_metadata::Response> {
        let resources = self
            .resources
            .keys()
            .map(|name| get_metadata::ResourceMetadata {
                type_name: (*name).to_owned(),
            })
            .collect();
        Ok(Response::new(get_metadata::Response {
            server_capabilities: Some(Self::server_capabilities()),
            resources,
            ..Default::default()
        }))
    }

    /// First call of every run.
    async fn get_provider_schema(
        &self,
        _request: Request<get_provider_schema::Request>,
    ) -> RpcResult<get_provider_schema::Response> {
        let resource_schemas = self
            .resources
            .iter()
            .map(|(name, entry)| ((*name).to_owned(), entry.typed.schema.clone()))
            .collect();
        Ok(Response::new(get_provider_schema::Response {
            provider: Some(self.provider_schema.schema.clone()),
            resource_schemas,
            server_capabilities: Some(Self::server_capabilities()),
            ..Default::default()
        }))
    }

    /// Static validation of the provider block; values may still be unknown.
    async fn validate_provider_config(
        &self,
        request: Request<validate_provider_config::Request>,
    ) -> RpcResult<validate_provider_config::Response> {
        let diagnostics = match self
            .provider_schema
            .decode(request.get_ref().config.as_ref())
        {
            Ok(value) => {
                let mut diagnostics = self.provider_schema.rules.deprecations(&value);
                match value.decode::<P::Config>() {
                    Ok(config) => {
                        diagnostics.extend(config.validate());
                        diagnostics.extend(P::validate(&config).await);
                    }
                    // Unknown values (e.g. variables during `terraform validate`): nothing to check yet.
                    Err(error) if error.is_unknown() => {}
                    Err(error) => diagnostics.extend(Diagnostics::from(error)),
                }
                diagnostics
            }
            Err(diagnostics) => diagnostics,
        };
        Ok(Response::new(validate_provider_config::Response {
            diagnostics,
        }))
    }

    /// One-time setup.
    async fn configure_provider(
        &self,
        request: Request<configure_provider::Request>,
    ) -> RpcResult<configure_provider::Response> {
        let result = async {
            let config: P::Config = self
                .provider_schema
                .decode(request.get_ref().config.as_ref())?
                .decode()?;
            let provider = P::configure(config).await?;
            self.provider.set(provider).map_err(|_| {
                Diagnostic::error(
                    "Provider already configured",
                    "ConfigureProvider was called twice.",
                )
            })?;
            Ok(())
        }
        .await;
        Ok(Response::new(configure_provider::Response {
            diagnostics: diagnostics_of(&result),
        }))
    }

    /// Terraform is about to give up (Ctrl-C). Abort in-flight operations; `Shutdown` follows separately.
    async fn stop_provider(
        &self,
        _request: Request<stop_provider::Request>,
    ) -> RpcResult<stop_provider::Response> {
        self.stop.cancel();
        Ok(Response::new(stop_provider::Response::default()))
    }

    // ── Managed resources ───────────────────────────────────────────────────────────────────────────────────────

    async fn validate_resource_config(
        &self,
        request: Request<validate_resource_config::Request>,
    ) -> RpcResult<validate_resource_config::Response> {
        let request = request.get_ref();
        let result = async {
            let entry = self.resource(&request.type_name)?;
            let config = entry.typed.decode(request.config.as_ref())?;
            let mut diagnostics = entry.typed.rules.deprecations(&config);
            diagnostics.extend(entry.resource.validate(&config).await);
            Ok(diagnostics)
        }
        .await;
        Ok(Response::new(validate_resource_config::Response {
            diagnostics: result.unwrap_or_else(|diagnostics| diagnostics),
        }))
    }

    /// Stored state is JSON written by an older (or the same) schema version. Decode it and migrate it to the
    /// current schema before anything else touches it.
    async fn upgrade_resource_state(
        &self,
        request: Request<upgrade_resource_state::Request>,
    ) -> RpcResult<upgrade_resource_state::Response> {
        let response = match self.upgrade(request.get_ref()) {
            Ok(state) => upgrade_resource_state::Response {
                upgraded_state: Some(state),
                diagnostics: Vec::new(),
            },
            Err(diagnostics) => upgrade_resource_state::Response {
                upgraded_state: None,
                diagnostics,
            },
        };
        Ok(Response::new(response))
    }

    /// Refresh. `private` is opaque provider-owned data stored next to the state; passed through untouched.
    async fn read_resource(
        &self,
        request: Request<read_resource::Request>,
    ) -> RpcResult<read_resource::Response> {
        let request = request.into_inner();
        let result = async {
            let entry = self.resource(&request.type_name)?;
            let provider = self.provider()?;
            let state = entry.typed.decode(request.current_state.as_ref())?;
            let new_state = self
                .cancellable(entry.resource.read(provider, state))
                .await?;
            let new_state = entry
                .typed
                .encode_known(&new_state.unwrap_or_else(State::null))?;
            Ok(value::to_dynamic_value(&new_state))
        }
        .await;
        let response = match result {
            Ok(new_state) => read_resource::Response {
                new_state: Some(new_state),
                private: request.private,
                ..Default::default()
            },
            // Keep the current state, Terraform only forgets a resource when we return null.
            Err(diagnostics) => read_resource::Response {
                new_state: request.current_state,
                private: request.private,
                diagnostics,
                ..Default::default()
            },
        };
        Ok(Response::new(response))
    }

    async fn plan_resource_change(
        &self,
        request: Request<plan_resource_change::Request>,
    ) -> RpcResult<plan_resource_change::Response> {
        let response = self
            .plan(request.get_ref())
            .await
            .unwrap_or_else(|diagnostics| plan_resource_change::Response {
                diagnostics,
                ..Default::default()
            });
        Ok(Response::new(response))
    }

    /// A failing apply returns what exists: the state of a partial failure, or else the prior state.
    async fn apply_resource_change(
        &self,
        request: Request<apply_resource_change::Request>,
    ) -> RpcResult<apply_resource_change::Response> {
        let request = request.into_inner();
        let (new_state, diagnostics) = self.apply(&request).await;
        Ok(Response::new(apply_resource_change::Response {
            new_state,
            private: request.planned_private,
            diagnostics,
            ..Default::default()
        }))
    }

    async fn import_resource_state(
        &self,
        request: Request<import_resource_state::Request>,
    ) -> RpcResult<import_resource_state::Response> {
        let request = request.get_ref();
        let result = async {
            let entry = self.resource(&request.type_name)?;
            let provider = self.provider()?;
            let state = self
                .cancellable(entry.resource.import(provider, &request.id))
                .await?
                .ok_or_else(|| {
                    Diagnostic::error(
                        "Cannot import non-existent remote object",
                        format!("No {} with ID {:?} exists.", request.type_name, request.id),
                    )
                })?;
            Ok(import_resource_state::ImportedResource {
                type_name: request.type_name.clone(),
                state: Some(value::to_dynamic_value(&entry.typed.encode_known(&state)?)),
                ..Default::default()
            })
        }
        .await;
        let response = match result {
            Ok(imported) => import_resource_state::Response {
                imported_resources: vec![imported],
                ..Default::default()
            },
            Err(diagnostics) => import_resource_state::Response {
                diagnostics,
                ..Default::default()
            },
        };
        Ok(Response::new(response))
    }

    /// `moved {}` blocks across resource types. Not needed until we rename resources.
    async fn move_resource_state(
        &self,
        _request: Request<move_resource_state::Request>,
    ) -> RpcResult<move_resource_state::Response> {
        Err(Status::unimplemented("move_resource_state"))
    }

    /// `terraform plan -generate-config-out`.
    async fn generate_resource_config(
        &self,
        _request: Request<generate_resource_config::Request>,
    ) -> RpcResult<generate_resource_config::Response> {
        Err(Status::unimplemented("generate_resource_config"))
    }

    // ── Resource identity (Terraform 1.12+) ─────────────────────────────────────────────────────────────────────

    /// Identity schemas let `import` blocks use structured identities instead of an ID string. We have none.
    async fn get_resource_identity_schemas(
        &self,
        _request: Request<get_resource_identity_schemas::Request>,
    ) -> RpcResult<get_resource_identity_schemas::Response> {
        Ok(Response::new(
            get_resource_identity_schemas::Response::default(),
        ))
    }

    async fn upgrade_resource_identity(
        &self,
        _request: Request<upgrade_resource_identity::Request>,
    ) -> RpcResult<upgrade_resource_identity::Response> {
        Err(Status::unimplemented("upgrade_resource_identity"))
    }

    // ── Functions: none, but Terraform may ask ──────────────────────────────────────────────────────────────────

    async fn get_functions(
        &self,
        _request: Request<get_functions::Request>,
    ) -> RpcResult<get_functions::Response> {
        Ok(Response::new(get_functions::Response::default()))
    }

    async fn call_function(
        &self,
        _request: Request<call_function::Request>,
    ) -> RpcResult<call_function::Response> {
        Err(Status::unimplemented("functions"))
    }

    // ── Not offered ─────────────────────────────────────────────────────────────────────────────────────────────

    async fn validate_data_resource_config(
        &self,
        _request: Request<validate_data_resource_config::Request>,
    ) -> RpcResult<validate_data_resource_config::Response> {
        Err(Status::unimplemented("data sources"))
    }

    async fn read_data_source(
        &self,
        _request: Request<read_data_source::Request>,
    ) -> RpcResult<read_data_source::Response> {
        Err(Status::unimplemented("data sources"))
    }

    async fn validate_ephemeral_resource_config(
        &self,
        _request: Request<validate_ephemeral_resource_config::Request>,
    ) -> RpcResult<validate_ephemeral_resource_config::Response> {
        Err(Status::unimplemented("ephemeral resources"))
    }

    async fn open_ephemeral_resource(
        &self,
        _request: Request<open_ephemeral_resource::Request>,
    ) -> RpcResult<open_ephemeral_resource::Response> {
        Err(Status::unimplemented("ephemeral resources"))
    }

    async fn renew_ephemeral_resource(
        &self,
        _request: Request<renew_ephemeral_resource::Request>,
    ) -> RpcResult<renew_ephemeral_resource::Response> {
        Err(Status::unimplemented("ephemeral resources"))
    }

    async fn close_ephemeral_resource(
        &self,
        _request: Request<close_ephemeral_resource::Request>,
    ) -> RpcResult<close_ephemeral_resource::Response> {
        Err(Status::unimplemented("ephemeral resources"))
    }

    type ListResourceStream = tokio_stream::Empty<Result<list_resource::Event, Status>>;

    async fn list_resource(
        &self,
        _request: Request<list_resource::Request>,
    ) -> RpcResult<Self::ListResourceStream> {
        Err(Status::unimplemented("list resources"))
    }

    async fn validate_list_resource_config(
        &self,
        _request: Request<validate_list_resource_config::Request>,
    ) -> RpcResult<validate_list_resource_config::Response> {
        Err(Status::unimplemented("list resources"))
    }

    async fn validate_state_store_config(
        &self,
        _request: Request<validate_state_store::Request>,
    ) -> RpcResult<validate_state_store::Response> {
        Err(Status::unimplemented("state stores"))
    }

    async fn configure_state_store(
        &self,
        _request: Request<configure_state_store::Request>,
    ) -> RpcResult<configure_state_store::Response> {
        Err(Status::unimplemented("state stores"))
    }

    type ReadStateBytesStream = tokio_stream::Empty<Result<read_state_bytes::Response, Status>>;

    async fn read_state_bytes(
        &self,
        _request: Request<read_state_bytes::Request>,
    ) -> RpcResult<Self::ReadStateBytesStream> {
        Err(Status::unimplemented("state stores"))
    }

    async fn write_state_bytes(
        &self,
        _request: Request<Streaming<write_state_bytes::RequestChunk>>,
    ) -> RpcResult<write_state_bytes::Response> {
        Err(Status::unimplemented("state stores"))
    }

    async fn lock_state(
        &self,
        _request: Request<lock_state::Request>,
    ) -> RpcResult<lock_state::Response> {
        Err(Status::unimplemented("state stores"))
    }

    async fn unlock_state(
        &self,
        _request: Request<unlock_state::Request>,
    ) -> RpcResult<unlock_state::Response> {
        Err(Status::unimplemented("state stores"))
    }

    async fn get_states(
        &self,
        _request: Request<get_states::Request>,
    ) -> RpcResult<get_states::Response> {
        Err(Status::unimplemented("state stores"))
    }

    async fn delete_state(
        &self,
        _request: Request<delete_state::Request>,
    ) -> RpcResult<delete_state::Response> {
        Err(Status::unimplemented("state stores"))
    }

    async fn plan_action(
        &self,
        _request: Request<plan_action::Request>,
    ) -> RpcResult<plan_action::Response> {
        Err(Status::unimplemented("actions"))
    }

    type InvokeActionStream = tokio_stream::Empty<Result<invoke_action::Event, Status>>;

    async fn invoke_action(
        &self,
        _request: Request<invoke_action::Request>,
    ) -> RpcResult<Self::InvokeActionStream> {
        Err(Status::unimplemented("actions"))
    }

    async fn validate_action_config(
        &self,
        _request: Request<validate_action_config::Request>,
    ) -> RpcResult<validate_action_config::Response> {
        Err(Status::unimplemented("actions"))
    }
}
