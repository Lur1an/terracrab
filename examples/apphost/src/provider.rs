//! AppHost simulates application deployments without contacting a hosting service.
//!
//! Objects live in a JSON file (the `store` provider attribute), so they survive across the separate plugin processes
//! Terraform starts per command, and tests can tamper with them to simulate drift. Models are typed serde structs,
//! stored as they are.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use daft::Diffable;
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use terracrab::diagnostics::Diagnostics;
use terracrab::proto::tfplugin6::Diagnostic;
use terracrab::provider::{ApplyError, Provider, Resources, TypedPlan, TypedResource};
use terracrab::schema::TfSchema as _;
use terracrab::value::{Attr, Dynamic, Set};
use terracrab::{TfResource, TfSchema};

#[derive(Deserialize, TfSchema)]
pub struct ProviderConfig {
    /// Path of the JSON file holding all objects. Unknown during `terraform validate`, since it comes from a
    /// variable.
    #[tf(validate = not_empty)]
    store: Attr<String>,
    /// Prepended to `name` to build `full_name`.
    prefix: Option<String>,
}

/// `apphost_deployment`, as stored and sent to Terraform. Version 1 renamed `labels` to `tags`, see
/// [`TypedResource::upgrade_state`].
#[derive(Debug, Clone, Serialize, Deserialize, TfResource)]
#[tf(name = "apphost_deployment", version = 1)]
pub struct Deployment {
    #[tf(computed)]
    id: Attr<String>,
    /// May be unknown while planning, when it references another resource.
    #[tf(requires_replace, validate = not_empty)]
    name: Attr<String>,
    #[tf(computed)]
    full_name: Attr<String>,
    /// Bumped on every in-place update.
    #[tf(computed, unknown_on_update)]
    revision: Attr<i64>,
    enabled: Option<bool>,
    #[tf(default = 1)]
    size: Attr<i64>,
    #[tf(default = "eu")]
    region: Attr<String>,
    ratio: Option<f64>,
    tags: Option<BTreeMap<String, String>>,
    aliases: Option<Vec<String>>,
    zones: Attr<Option<Set<Attr<String>>>>,
    #[tf(sensitive)]
    secret: Option<String>,
    extra: Attr<Option<Dynamic>>,
    owner: Option<Owner>,
    endpoints: Option<Vec<Endpoint>>,
    #[tf(block(max_items = 4))]
    rule: Vec<Rule>,
    #[tf(block)]
    limits: Option<Limits>,
    /// A set of blocks.
    #[tf(block)]
    mount: Set<Mount>,
    /// A map of blocks, written `volume "name" { ... }`.
    #[tf(block)]
    volume: BTreeMap<String, Volume>,
    mode: Option<Mode>,
    level: Option<Level>,
    source: Option<Source>,
    #[tf(deprecated = "use `tags` instead")]
    legacy: Option<String>,
    /// Never stored, Terraform only passes it in the config.
    #[tf(write_only)]
    password: Option<String>,
    /// Makes an operation fail, to test error handling.
    fail_on: Option<FailOn>,
    /// Makes `create` take this long, to test cancellation.
    sleep_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TfSchema)]
struct Mount {
    path: String,
    read_only: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TfSchema)]
struct Volume {
    size: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TfSchema)]
#[serde(rename_all = "snake_case")]
enum FailOn {
    /// Fails before creating anything.
    Create,
    /// Creates the object, then fails.
    CreatePartially,
    Update,
    PlanDelete,
    Delete,
}

#[derive(Debug, Clone, Serialize, Deserialize, TfSchema)]
struct Owner {
    name: Option<String>,
    email: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TfSchema)]
struct Endpoint {
    host: String,
    port: Option<i64>,
    /// `host:port`, filled in when the endpoint is added.
    #[tf(computed)]
    address: Attr<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TfSchema)]
struct Rule {
    #[tf(validate = valid_port)]
    port: i64,
    /// Changing it replaces the deployment.
    #[tf(requires_replace)]
    protocol: Option<String>,
    /// Assigned when the rule is added.
    #[tf(computed)]
    id: Attr<String>,
    /// Never stored, Terraform only passes it in the config.
    #[tf(write_only)]
    token: Option<String>,
    /// The length of `token` when the rule was added, which shows that it reached the provider.
    #[tf(computed)]
    token_length: Attr<Option<i64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TfSchema)]
struct Limits {
    cpu: Option<i64>,
    memory: Option<i64>,
}

/// A unit enum: a string attribute.
#[derive(Debug, Clone, Serialize, Deserialize, TfSchema)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Fast,
    Safe,
}

/// A unit enum encoded as a number, the variant index.
#[derive(Debug, Clone, Serialize, Deserialize, TfSchema)]
#[tf(number)]
enum Level {
    Low,
    High,
}

/// An enum with data: one optional attribute per variant, exactly one set.
#[derive(Debug, Clone, Serialize, Deserialize, TfSchema)]
#[serde(rename_all = "snake_case")]
enum Source {
    Image(Image),
    Build {
        context: String,
        dockerfile: Option<String>,
    },
    Url(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, TfSchema)]
struct Image {
    name: String,
}

pub struct AppHost {
    path: PathBuf,
    prefix: String,
    /// Serializes read-modify-write cycles; Terraform applies independent resources concurrently.
    lock: Mutex<()>,
}

type Objects = BTreeMap<String, Deployment>;

impl AppHost {
    fn load(&self) -> Result<Objects, Diagnostics> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| store_error(&e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Objects::new()),
            Err(e) => Err(store_error(&e)),
        }
    }

    fn get(&self, id: &str) -> Result<Option<Deployment>, Diagnostics> {
        let _guard = self.lock.lock().expect("poisoned");
        Ok(self.load()?.remove(id))
    }

    fn put(&self, deployment: &Deployment) -> Result<(), Diagnostics> {
        let _guard = self.lock.lock().expect("poisoned");
        let mut objects = self.load()?;
        objects.insert(id_of(deployment).to_owned(), deployment.clone());
        self.save(&objects)
    }

    /// Sequential ids (`deployment-1`, `deployment-2`, ...), so test snapshots are stable. The counter lives next to the store.
    fn next_id(&self) -> Result<String, Diagnostics> {
        let _guard = self.lock.lock().expect("poisoned");
        let counter = self.path.with_extension("counter");
        let last: u64 = match std::fs::read_to_string(&counter) {
            Ok(text) => text.trim().parse().map_err(|e| store_error(&e))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => return Err(store_error(&e)),
        };
        std::fs::write(&counter, (last + 1).to_string()).map_err(|e| store_error(&e))?;
        Ok(format!("deployment-{}", last + 1))
    }

    fn remove(&self, id: &str) -> Result<(), Diagnostics> {
        let _guard = self.lock.lock().expect("poisoned");
        let mut objects = self.load()?;
        objects.remove(id);
        self.save(&objects)
    }

    fn save(&self, objects: &Objects) -> Result<(), Diagnostics> {
        let json = serde_json::to_vec_pretty(objects).map_err(|e| store_error(&e))?;
        std::fs::write(&self.path, json).map_err(|e| store_error(&e))
    }
}

fn store_error(error: &dyn std::fmt::Display) -> Diagnostics {
    Diagnostic::error("Store failure", error.to_string()).into()
}

fn id_of(deployment: &Deployment) -> &str {
    deployment.id.known().map_or("", String::as_str)
}

impl Provider for AppHost {
    type Config = ProviderConfig;

    fn resources() -> Resources<Self> {
        vec![Box::new(DeploymentResource)]
    }

    async fn configure(config: ProviderConfig) -> Result<Self, Diagnostics> {
        let path = config.store.into_known().ok_or_else(|| {
            Diagnostic::error(
                "Unknown store",
                "`store` must be known when configuring the provider.",
            )
        })?;
        Ok(Self {
            path: path.into(),
            prefix: config.prefix.unwrap_or_default(),
            lock: Mutex::new(()),
        })
    }

    async fn on_shutdown(&self) {
        if let Some(path) = std::env::var_os("APPHOST_SHUTDOWN_LOG") {
            let mut log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .expect("open shutdown log");
            let entry = format!("{}\n", std::process::id());
            log.write_all(entry.as_bytes()).expect("record shutdown");
        }
    }
}

/// `apphost_deployment`: one attribute of every kind of type, nested attributes, nested blocks of two nesting modes,
/// computed attributes, defaults and a forced replacement. Everything but the store access is declared on [`Deployment`].
pub struct DeploymentResource;

impl TypedResource<AppHost> for DeploymentResource {
    type Model = Deployment;

    async fn read(
        &self,
        provider: &AppHost,
        state: Deployment,
    ) -> Result<Option<Deployment>, Diagnostics> {
        provider.get(id_of(&state))
    }

    /// Warns about suspicious values, the declared validators cover hard errors.
    async fn validate(&self, config: &Deployment) -> Diagnostics {
        match config.ratio {
            Some(ratio) if ratio > 1.0 => vec![
                Diagnostic::warning("Ratio above 1", format!("A ratio of {ratio} is unusual."))
                    .with_attribute(Deployment::path().ratio()),
            ],
            _ => Vec::new(),
        }
    }

    async fn create(
        &self,
        provider: &AppHost,
        mut planned: Deployment,
    ) -> Result<Deployment, ApplyError<Deployment>> {
        if planned.fail_on == Some(FailOn::Create) {
            return Err(failure("create").into());
        }
        if let Some(ms) = planned.sleep_ms {
            // Tells the test that we're in the middle of creating.
            std::fs::write(
                provider.path.with_extension("sleeping"),
                std::process::id().to_string(),
            )
            .map_err(|e| store_error(&e))?;
            tokio::time::sleep(std::time::Duration::from_millis(ms.unsigned_abs())).await;
        }
        planned.id = provider.next_id()?.into();
        let name = planned.name.known().cloned().unwrap_or_default();
        planned.full_name = format!("{}{name}", provider.prefix).into();
        planned.revision = 1.into();
        planned.password = None;
        complete_nested(&mut planned);
        provider.put(&planned)?;
        if planned.fail_on == Some(FailOn::CreatePartially) {
            return Err(ApplyError::partial(planned, failure("create")));
        }
        Ok(planned)
    }

    async fn plan(
        &self,
        _provider: &AppHost,
        plan: &mut TypedPlan<Deployment>,
    ) -> Result<(), Diagnostics> {
        if let Some(prior) = &plan.prior {
            // AppHost can attach volumes in place, but detaching one requires a new deployment.
            let volumes = prior.volume.diff(&plan.planned.volume);
            for name in volumes.removed.keys() {
                plan.requires_replace
                    .push(Deployment::path().volume().key(name.as_str()).into());
            }
        }
        Ok(())
    }

    async fn update(
        &self,
        provider: &AppHost,
        prior: Deployment,
        mut planned: Deployment,
    ) -> Result<Deployment, ApplyError<Deployment>> {
        if planned.fail_on == Some(FailOn::Update) {
            return Err(failure("update").into());
        }
        if planned.revision.is_unknown() {
            planned.revision = (prior.revision.known().copied().unwrap_or_default() + 1).into();
        }
        planned.password = None;
        complete_nested(&mut planned);
        provider.put(&planned)?;
        Ok(planned)
    }

    async fn plan_delete(&self, _provider: &AppHost, prior: &Deployment) -> Diagnostics {
        if prior.fail_on == Some(FailOn::PlanDelete) {
            return failure("plan_delete");
        }
        if prior
            .tags
            .as_ref()
            .is_some_and(|tags| tags.contains_key("warn_on_delete"))
        {
            return Diagnostic::warning(
                "Planned deletion",
                format!("{} will be deleted.", id_of(prior)),
            )
            .into();
        }
        Diagnostics::new()
    }

    async fn delete(&self, provider: &AppHost, state: Deployment) -> Result<(), Diagnostics> {
        if state.fail_on == Some(FailOn::Delete) {
            return Err(failure("delete"));
        }
        provider.remove(id_of(&state))
    }

    async fn import(
        &self,
        provider: &AppHost,
        id: &str,
    ) -> Result<Option<Deployment>, Diagnostics> {
        provider.get(id)
    }

    fn upgrade_state(&self, version: i64, mut state: Json) -> Result<Json, Diagnostics> {
        match version {
            0 => {
                if let Some(attributes) = state.as_object_mut()
                    && let Some(labels) = attributes.remove("labels")
                {
                    attributes.insert("tags".to_owned(), labels);
                }
                Ok(state)
            }
            _ => Err(Diagnostic::error(
                "Unsupported state version",
                format!("No migration from {version}."),
            )
            .into()),
        }
    }
}

/// Fills in the computed attributes of rules and endpoints added since the last apply, and drops write-only values.
fn complete_nested(deployment: &mut Deployment) {
    for rule in &mut deployment.rule {
        if rule.id.is_unknown() {
            rule.id = format!("rule-{}", rule.port).into();
        }
        if rule.token_length.is_unknown() {
            let length = rule.token.as_ref().map(|token| token.len() as i64);
            rule.token_length = length.into();
        }
        rule.token = None;
    }
    for endpoint in deployment.endpoints.iter_mut().flatten() {
        if endpoint.address.is_unknown() {
            endpoint.address = match endpoint.port {
                Some(port) => format!("{}:{port}", endpoint.host),
                None => endpoint.host.clone(),
            }
            .into();
        }
    }
}

/// The error `fail_on` produces.
fn failure(operation: &str) -> Diagnostics {
    Diagnostic::error(
        format!("Failing {operation}"),
        format!("`fail_on` asked to fail {operation}."),
    )
    .into()
}

fn not_empty(value: &str) -> Result<(), String> {
    if value.is_empty() {
        Err("must not be empty.".to_owned())
    } else {
        Ok(())
    }
}

fn valid_port(port: &i64) -> Result<(), String> {
    if (1..=65535).contains(port) {
        Ok(())
    } else {
        Err(format!("{port} is not a valid port."))
    }
}
