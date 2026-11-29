//! Snapshot of a `#[derive(TfSchema)]` schema covering every feature.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use terracrab::schema::{TfSchema, TfType};
use terracrab::value::{Attr, Dynamic, Set, Type};

/// A thing.
#[derive(Serialize, Deserialize, terracrab::TfSchema)]
#[tf(version = 1)]
struct Thing {
    /// Assigned on create.
    #[tf(computed)]
    id: Attr<String>,
    #[tf(requires_replace)]
    name: Attr<String>,
    #[tf(optional, computed)]
    size: Attr<i64>,
    tags: Option<BTreeMap<String, String>>,
    zones: Option<Set<String>>,
    #[tf(sensitive)]
    secret: Option<String>,
    #[tf(deprecated = "use `tags`")]
    labels: Option<Vec<String>>,
    extra: Option<Dynamic>,
    pair: Option<(bool, String)>,
    owner: Option<Owner>,
    endpoints: Option<Vec<Endpoint>>,
    #[tf(block(max_items = 3))]
    rule: Vec<Rule>,
    #[tf(block)]
    limits: Option<Limits>,
    #[serde(skip)]
    #[allow(dead_code)]
    cache: Option<String>,
}

#[derive(Serialize, Deserialize, terracrab::TfSchema)]
struct Owner {
    name: Option<String>,
}

#[derive(Serialize, Deserialize, terracrab::TfSchema)]
struct Endpoint {
    host: String,
    port: Option<u16>,
}

#[derive(Serialize, Deserialize, terracrab::TfSchema)]
struct Rule {
    port: i64,
}

#[derive(Serialize, Deserialize, terracrab::TfSchema)]
struct Limits {
    /// CPU cores.
    cpu: Option<f64>,
}

#[test]
fn derived_schema() {
    insta::assert_yaml_snapshot!(Thing::schema());
    assert_eq!(Thing::replace_paths(), [["name"]]);
    assert_eq!(Owner::tf_type(), Type::object([("name", Type::String)]));
}

/// Where a release's image comes from.
#[derive(Serialize, Deserialize, terracrab::TfSchema)]
#[serde(rename_all = "snake_case")]
enum Source {
    /// A prebuilt image.
    Image(Image),
    /// Built from a directory.
    Build {
        context: String,
        dockerfile: Option<String>,
    },
    #[serde(rename = "url")]
    Download(String),
}

#[derive(Serialize, Deserialize, terracrab::TfSchema)]
struct Image {
    name: String,
}

#[derive(Serialize, Deserialize, terracrab::TfSchema)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Fast,
    Safe,
}

#[derive(Serialize, Deserialize, terracrab::TfSchema)]
#[tf(number)]
enum Level {
    Low,
    High,
}

#[derive(Serialize, Deserialize, terracrab::TfSchema)]
struct Release {
    mode: Option<Mode>,
    level: Option<Level>,
    source: Source,
}

#[test]
fn derived_enum_schema() {
    insta::assert_yaml_snapshot!(Release::schema());
}
