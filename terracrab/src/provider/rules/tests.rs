use std::collections::BTreeMap;
use std::sync::Arc;

use rmpv::Value as Msgpack;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use super::Rules;
use crate::proto::tfplugin6::AttributePath;
use crate::schema::{TfSchema, TfType};
use crate::value::{Attr, Set, Type, Value, from_json};

#[derive(Serialize, Deserialize, crate::TfSchema)]
struct Model {
    #[tf(computed)]
    id: Attr<String>,
    #[tf(block)]
    rule: Vec<Rule>,
    tags: Option<BTreeMap<String, Tag>>,
    owner: Option<Owner>,
    #[tf(block)]
    mount: Set<Mount>,
}

#[derive(Serialize, Deserialize, crate::TfSchema)]
struct Rule {
    port: i64,
    #[tf(requires_replace)]
    protocol: Option<String>,
    #[tf(computed)]
    id: Attr<String>,
    #[tf(write_only)]
    token: Option<String>,
    #[tf(deprecated = "gone")]
    legacy: Option<String>,
}

#[derive(Serialize, Deserialize, crate::TfSchema)]
struct Tag {
    value: String,
    #[tf(requires_replace)]
    kind: Option<String>,
    #[tf(computed)]
    id: Attr<String>,
}

#[derive(Serialize, Deserialize, crate::TfSchema)]
struct Owner {
    name: String,
    #[tf(write_only)]
    key: Option<String>,
    #[tf(computed)]
    id: Attr<String>,
}

#[derive(Serialize, Deserialize, crate::TfSchema)]
struct Mount {
    path: String,
    #[tf(requires_replace)]
    read_only: Option<bool>,
    #[tf(computed)]
    id: Attr<String>,
}

fn rules() -> Rules {
    Rules::new(&Model::schema(), &Model::replace_paths(), &[]).unwrap()
}

fn value(json: Json) -> Value {
    let ty = Arc::new(Model::tf_type());
    Value::new(from_json(&json, &ty).unwrap(), ty)
}

/// Shows a value as JSON, unknowns as `"?"` and without nulls, so expectations stay short.
fn show(raw: &Msgpack) -> Json {
    match raw {
        Msgpack::Ext(..) => json!("?"),
        Msgpack::Boolean(b) => json!(b),
        Msgpack::Integer(i) => json!(i.as_i64()),
        Msgpack::String(s) => json!(s.as_str()),
        Msgpack::Array(items) => items.iter().map(show).collect(),
        Msgpack::Map(entries) => entries
            .iter()
            .filter(|(_, v)| !v.is_nil())
            .map(|(k, v)| (k.as_str().unwrap().to_owned(), show(v)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
        _ => Json::Null,
    }
}

#[test]
fn write_only_values_are_left_out_of_plans_at_every_depth_and_applied() {
    let config = value(json!({
        "rule": [{ "port": 1, "token": "t" }],
        "owner": { "name": "o", "key": "k" },
    }));
    let planned = rules().plan_create(config.clone(), &config);
    assert_eq!(
        show(planned.raw()),
        json!({
            "id": "?",
            "rule": [{ "port": 1, "id": "?" }],
            "owner": { "name": "o", "id": "?" },
        })
    );

    let mut input = planned.raw().clone();
    rules().with_write_only(&mut input, config.raw());
    assert_eq!(show(&input)["rule"][0]["token"], "t");
    assert_eq!(show(&input)["owner"]["key"], "k");
}

#[test]
fn computed_attributes_are_unknown_in_new_nested_objects_only() {
    let prior = value(json!({
        "id": "x",
        "rule": [{ "port": 1, "id": "r1" }],
        "tags": { "a": { "value": "v", "id": "t1" } },
        "owner": { "name": "o", "id": "o1" },
        "mount": [{ "path": "/a", "id": "m1" }],
    }));
    // Terraform's proposal carries computed values over to existing objects.
    let proposed = value(json!({
        "id": "x",
        "rule": [{ "port": 1, "id": "r1" }, { "port": 2 }],
        "tags": { "a": { "value": "v", "id": "t1" }, "b": { "value": "w" } },
        "owner": { "name": "o", "id": "o1" },
        "mount": [{ "path": "/b" }, { "path": "/a", "id": "m1" }],
    }));
    let config = value(json!({
        "rule": [{ "port": 1 }, { "port": 2 }],
        "tags": { "a": { "value": "v" }, "b": { "value": "w" } },
        "owner": { "name": "o" },
        "mount": [{ "path": "/b" }, { "path": "/a" }],
    }));
    let (planned, replace) = rules().plan_update(&prior, proposed, &config);
    assert_eq!(replace, []);
    assert_eq!(
        show(planned.raw()),
        json!({
            "id": "x",
            "rule": [{ "port": 1, "id": "r1" }, { "port": 2, "id": "?" }],
            "tags": { "a": { "value": "v", "id": "t1" }, "b": { "value": "w", "id": "?" } },
            "owner": { "name": "o", "id": "o1" },
            "mount": [{ "path": "/b", "id": "?" }, { "path": "/a", "id": "m1" }],
        })
    );

    // Without changes, nothing is unknown.
    let (planned, _) = rules().plan_update(&prior, prior.clone(), &config);
    assert_eq!(planned, prior);
}

#[test]
fn requires_replace_at_every_depth() {
    let prior = json!({
        "id": "x",
        "rule": [{ "port": 1, "protocol": "tcp", "id": "r1" }],
        "tags": { "a": { "value": "v", "kind": "k", "id": "t1" } },
        "mount": [{ "path": "/a", "read_only": true, "id": "m1" }],
    });
    let replace = |change: &dyn Fn(&mut Json)| {
        let mut proposed = prior.clone();
        change(&mut proposed);
        // The config has no computed values.
        let mut config = proposed.clone();
        config.as_object_mut().unwrap().remove("id");
        let (planned, replace) =
            rules().plan_update(&value(prior.clone()), value(proposed), &value(config));
        (replace, show(planned.raw())["id"].clone())
    };
    let path = AttributePath::attribute;

    assert_eq!(
        replace(&|p| p["rule"][0]["protocol"] = json!("udp")),
        (vec![path("rule").index(0).then("protocol")], json!("?")),
        "a new object is planned, with computed attributes unknown"
    );
    assert_eq!(
        replace(&|p| p["rule"][0]["port"] = json!(2)),
        (vec![], json!("x"))
    );
    assert_eq!(
        replace(&|p| p["rule"].as_array_mut().unwrap().push(json!({ "port": 2 }))).0,
        [],
        "a new element without the attribute"
    );
    assert_eq!(
        replace(&|p| p["rule"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "port": 2, "protocol": "udp" })))
        .0,
        [path("rule").index(1).then("protocol")],
        "a new element setting it"
    );
    assert_eq!(
        replace(&|p| p["tags"] = json!({})).0,
        [path("tags").key("a").then("kind")]
    );
    assert_eq!(replace(&|p| p["tags"]["a"]["value"] = json!("w")).0, []);
    assert_eq!(
        replace(&|p| p["mount"][0]["read_only"] = json!(false)).0,
        [path("mount")],
        "set elements have no path of their own"
    );
    assert_eq!(replace(&|p| p["mount"][0]["path"] = json!("/b")).0, []);
}

#[test]
fn deprecations_point_into_nested_values() {
    let config = value(json!({ "rule": [{ "port": 1 }, { "port": 2, "legacy": "x" }] }));
    let warnings = rules().deprecations(&config);
    assert_eq!(warnings.len(), 1);
    assert_eq!(
        warnings[0].attribute,
        Some(AttributePath::attribute("rule").index(1).then("legacy"))
    );
}

#[test]
fn rules_terraform_cannot_follow_fail_at_startup() {
    #[derive(Serialize, Deserialize, crate::TfSchema)]
    struct Secrets {
        #[tf(block)]
        key: Set<Key>,
    }
    #[derive(Serialize, Deserialize, crate::TfSchema)]
    struct Key {
        #[tf(write_only)]
        value: Option<String>,
    }
    let error = Rules::new(&Secrets::schema(), &[], &[]).unwrap_err();
    assert!(format!("{error:#}").contains("write-only attributes can't be inside a set"));

    // A list of lists of objects is a plain type, whose attributes Terraform doesn't know.
    #[derive(Serialize, Deserialize, crate::TfSchema)]
    struct Grid {
        rows: Option<Vec<Vec<Tag>>>,
    }
    assert_eq!(Grid::replace_paths(), [["rows", "kind"]]);
    let error = Rules::new(&Grid::schema(), &Grid::replace_paths(), &[]).unwrap_err();
    assert!(format!("{error:#}").contains("\"rows\" has the plain type"));
    assert_eq!(
        Grid::tf_type(),
        Type::object([("rows", Type::list(Type::list(Tag::tf_type())))])
    );
}
