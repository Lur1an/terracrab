//! What `#[derive(TfResource)]` generates on top of the schema: defaults, computed values, validators and paths.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use terracrab::TfResource;
use terracrab::proto::tfplugin6::{AttributePath, Diagnostic};
use terracrab::schema::{TfResource, TfSchema, TfType, Validate};
use terracrab::value::{Attr, Type, Value};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TfResource)]
#[tf(name = "test_fleet", version = 2)]
struct Fleet {
    #[tf(computed)]
    id: Attr<String>,
    #[tf(computed, unknown_on_update)]
    commit: Attr<String>,
    #[tf(requires_replace, validate = not_empty)]
    name: Attr<String>,
    #[tf(default = 3)]
    replicas: Attr<i64>,
    #[tf(default = default_region)]
    region: Attr<String>,
    labels: Option<BTreeMap<String, String>>,
    #[tf(block)]
    service: Vec<Service>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, terracrab::TfSchema)]
struct Service {
    #[tf(validate = not_empty)]
    image: String,
}

fn not_empty(value: &str) -> Result<(), String> {
    if value.is_empty() {
        Err("must not be empty".to_owned())
    } else {
        Ok(())
    }
}

fn default_region() -> String {
    "eu".to_owned()
}

fn fleet() -> Fleet {
    Fleet {
        id: Attr::Unknown,
        commit: Attr::Unknown,
        name: Attr::Known("fleet".to_owned()),
        replicas: Attr::Unknown,
        region: Attr::Known("us".to_owned()),
        labels: None,
        service: vec![Service {
            image: "nginx".to_owned(),
        }],
    }
}

#[test]
fn constants() {
    assert_eq!(Fleet::TYPE_NAME, "test_fleet");
    assert_eq!(Fleet::VERSION, 2);
    assert_eq!(Fleet::replace_paths(), [["name"]]);
    assert_eq!(Fleet::UNKNOWN_ON_UPDATE, ["commit"]);

    let block = Fleet::block();
    let replicas = block
        .attributes
        .iter()
        .find(|a| a.name == "replicas")
        .unwrap();
    assert!(
        replicas.optional && replicas.computed && !replicas.required,
        "a default implies optional, computed"
    );
}

#[test]
fn nullable_attributes_and_computed_writability_are_independent() {
    type Nullable = Attr<Option<String>>;

    #[derive(Debug, Clone, Serialize, Deserialize, TfResource)]
    #[tf(name = "test_nullable")]
    struct NullableFields {
        #[tf(validate = not_empty)]
        input: Nullable,
        #[tf(computed)]
        output: Nullable,
        #[tf(optional, computed)]
        region: Attr<String>,
    }

    let attrs = NullableFields::block().attributes;
    assert_eq!(
        attrs
            .iter()
            .map(|a| (a.required, a.optional, a.computed))
            .collect::<Vec<_>>(),
        [
            (false, true, false),
            (false, false, true),
            (false, true, true)
        ]
    );
    let mut model = NullableFields {
        input: Attr::Known(None),
        output: Attr::Unknown,
        region: Attr::Unknown,
    };
    assert!(model.validate().is_empty());
    model.input = Attr::Known(Some(String::new()));
    assert_eq!(model.validate()[0].summary, "Invalid input");
}

#[test]
fn defaults_only_fill_what_the_user_left_out() {
    let ty = Type::object([("replicas", Type::Number), ("region", Type::String)]);
    let config = |replicas, region| {
        Value::new(
            rmpv::Value::Map(vec![
                ("replicas".into(), replicas),
                ("region".into(), region),
            ]),
            ty.clone().into(),
        )
    };
    let mut planned = fleet();
    planned.apply_defaults(&config(rmpv::Value::Nil, "us".into()));
    assert_eq!(planned.replicas, Attr::Known(3));
    assert_eq!(
        planned.region,
        Attr::Known("us".to_owned()),
        "set by the user"
    );

    planned.replicas = Attr::Unknown;
    planned.apply_defaults(&config(rmpv::Value::Ext(0, vec![0]), rmpv::Value::Nil));
    assert_eq!(
        planned.replicas,
        Attr::Unknown,
        "an unknown expression is not omitted"
    );
    assert_eq!(
        planned.region,
        Attr::Known("eu".to_owned()),
        "from the default function"
    );
}

#[test]
fn validators_report_at_the_attribute() {
    let mut config = fleet();
    config.name = Attr::Known(String::new());
    config.service.push(Service {
        image: String::new(),
    });

    let diagnostics = config.validate();
    let summaries: Vec<_> = diagnostics
        .iter()
        .map(|d| (d.summary.as_str(), d.attribute.clone()))
        .collect();
    assert_eq!(
        summaries,
        [
            ("Invalid name", Some(AttributePath::attribute("name"))),
            (
                "Invalid image",
                Some(AttributePath::attribute("service").index(1).then("image"))
            ),
        ]
    );
    assert!(diagnostics.iter().all(Diagnostic::is_error));

    // Unknown values aren't checked.
    config.name = Attr::Unknown;
    assert_eq!(config.validate().len(), 1);
}

#[test]
fn typed_paths() {
    let image: AttributePath = Fleet::path().service().index(2).image();
    assert_eq!(
        image,
        AttributePath::attribute("service").index(2).then("image")
    );
    let label: AttributePath = Fleet::path().labels().key("env");
    assert_eq!(label, AttributePath::attribute("labels").key("env"));
}
