use std::collections::BTreeMap;
use std::sync::Arc;

use rmpv::Value as Msgpack;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::*;
use crate::TfSchema;
use crate::schema::TfType;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Model {
    id: Attr<String>,
    count: i64,
    ratio: f64,
    tags: BTreeMap<String, String>,
    zones: Set<String>,
    pair: (bool, String),
    extra: Option<Dynamic>,
    loose: Option<Json>,
    rule: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Rule {
    port: i64,
    protocol: Option<String>,
}

fn model_type() -> Type {
    Type::object([
        ("id", Type::String),
        ("count", Type::Number),
        ("ratio", Type::Number),
        ("tags", Type::map(Type::String)),
        ("zones", Type::set(Type::String)),
        ("pair", Type::Tuple(vec![Type::Bool, Type::String])),
        ("extra", Type::Dynamic),
        ("loose", Type::Dynamic),
        (
            "rule",
            Type::list(Type::object([
                ("port", Type::Number),
                ("protocol", Type::String),
            ])),
        ),
        ("missing", Type::Bool),
    ])
}

fn model() -> Model {
    Model {
        id: Attr::Unknown,
        count: 3,
        ratio: 0.25,
        tags: [("env".to_owned(), "test".to_owned())].into(),
        zones: Set::new(vec!["us".to_owned(), "eu".to_owned()]),
        pair: (true, "x".to_owned()),
        extra: Some(Dynamic::new(Type::list(Type::String), &["a", "b"]).unwrap()),
        loose: Some(json!({ "answer": 42, "list": ["x"] })),
        rule: vec![Rule {
            port: 22,
            protocol: None,
        }],
    }
}

fn roundtrip(raw: &Msgpack, ty: Type) -> Value {
    let bytes = to_dynamic_value(raw);
    Value::from_dynamic_value(Some(&bytes), Arc::new(ty)).unwrap()
}

#[test]
fn applied_state_must_preserve_known_parts_of_the_plan() {
    let ty = model_type();
    let mut raw = State::new(model()).encode(&ty).unwrap();
    let planned = Value::new(raw.clone(), Arc::new(ty));
    set_attribute(&mut raw, "id", "created".into());
    set_attribute(&mut raw, "count", "3.0".into());
    planned.check_applied(&raw).unwrap();

    set_attribute(&mut raw, "count", 4.into());
    let errors = planned.check_applied(&raw).unwrap_err();
    assert_eq!(
        errors[0].attribute,
        Some(crate::proto::tfplugin6::AttributePath::attribute("count"))
    );
}

#[test]
fn resolving_set_elements_may_reorder_or_collapse_but_cannot_invent_members() {
    // Both partially known elements can only resolve to a pair starting with "a".
    let pair = |key: &str, value: Msgpack| Msgpack::Array(vec![key.into(), value]);
    let planned = Msgpack::Array(vec![unknown(), pair("a", unknown()), pair("a", 1.into())]);
    let ty = Type::set(Type::Tuple(vec![Type::String, Type::Number]));
    let agrees = |values| equality::agrees_with_plan(&planned, &Msgpack::Array(values), &ty);
    assert!(agrees(vec![pair("a", 1.into()), pair("b", 2.into())]));
    assert!(agrees(vec![
        pair("a", 2.into()),
        pair("a", 1.into()),
        pair("b", 3.into())
    ]));
    assert!(!agrees(vec![
        pair("a", 1.into()),
        pair("b", 2.into()),
        pair("b", 3.into())
    ]));
}

#[test]
fn models_roundtrip() {
    let ty = model_type();
    let raw = State::new(model()).encode(&ty).unwrap();
    let value = roundtrip(&raw, ty);
    assert_eq!(value.decode::<Model>().unwrap(), model());
    // Attributes the model doesn't have are sent as null.
    assert_eq!(value.attribute("missing"), Some(&Msgpack::Nil));
}

#[test]
fn dynamic_types() {
    let raw = State::new(model()).encode(&model_type()).unwrap();
    let dynamic_type = |name| match value_attr(&raw, name) {
        Msgpack::Array(pair) => Type::from_json(pair[0].as_slice().unwrap()).unwrap(),
        other => panic!("{other}"),
    };
    // `Dynamic` keeps its type, plain JSON gets the type of an HCL literal.
    assert_eq!(dynamic_type("extra"), Type::list(Type::String));
    assert_eq!(
        dynamic_type("loose"),
        Type::object([
            ("answer", Type::Number),
            ("list", Type::Tuple(vec![Type::String]))
        ])
    );
}

#[test]
fn dynamic_typed_unknown_and_null() {
    let refined = Msgpack::Ext(0x0c, vec![0x81, 0x01, 0xc2]);
    for concrete in [Type::Dynamic, Type::String] {
        for payload in [Msgpack::Nil, refined.clone()] {
            let raw = dynamic::wire(&concrete, payload.clone());
            let value = roundtrip(&raw, Type::Dynamic);
            let dynamic = value.decode::<Dynamic>().unwrap();
            let tagged = concrete != Type::Dynamic;
            let null = payload.is_nil();
            assert_eq!(dynamic.ty(), &concrete);
            assert_eq!(dynamic.is_null(), !tagged && null);
            assert_eq!(dynamic.is_unknown(), !tagged && !null);
            assert_eq!(dynamic.is_underlying_value_null(), tagged && null);
            assert_eq!(dynamic.is_underlying_value_unknown(), tagged && !null);
            assert_eq!(dynamic.is_wholly_known(), null);
            let expected = if tagged {
                Attr::Known(Some(dynamic.clone()))
            } else if null {
                Attr::Known(None)
            } else {
                Attr::Unknown
            };
            assert_eq!(value.decode::<Attr<Option<Dynamic>>>().unwrap(), expected);
            assert_eq!(State::new(dynamic).encode(&Type::Dynamic).unwrap(), raw);
        }
    }
    assert_eq!(
        Dynamic::unknown(),
        Dynamic::from_raw(Type::Dynamic, refined).unwrap()
    );
    assert_eq!(Dynamic::default(), Dynamic::null());
}

#[test]
fn set_keeps_unknown_elements_until_apply() {
    let ty = Type::set(Type::String);
    let wire = Msgpack::Array(vec![unknown(), "known".into(), unknown()]);
    let set = roundtrip(&wire, ty.clone())
        .decode::<Set<Attr<String>>>()
        .unwrap();
    assert_eq!(
        set.elements(),
        &[Attr::Unknown, Attr::Known("known".into()), Attr::Unknown]
    );
    assert_eq!(State::new(set).encode(&ty).unwrap(), wire);
    let reordered = Msgpack::Array(vec!["known".into(), unknown(), unknown()]);
    assert_eq!(
        roundtrip(&wire, ty.clone()),
        roundtrip(&reordered, ty.clone())
    );
    let duplicate = Set::new(vec!["known", "known"]);
    assert!(
        State::new(duplicate)
            .encode(&ty)
            .unwrap_err()
            .to_string()
            .contains("duplicate set element")
    );
}

#[test]
fn partially_known_dynamic_roundtrips_without_losing_refinements() {
    let ty = Type::object([("ids", Type::list(Type::String))]);
    let ids = Msgpack::Array(vec![
        "known".into(),
        Msgpack::Ext(0x0c, vec![0x81, 1, 0xc2]),
        Msgpack::Nil,
    ]);
    let wire = dynamic::wire(&ty, Msgpack::Map(vec![("ids".into(), ids)]));
    let value = roundtrip(&wire, Type::Dynamic).decode::<Dynamic>().unwrap();
    assert_eq!(value.ty(), &ty);
    let view: BTreeMap<String, Vec<Attr<Option<String>>>> = value.decode().unwrap();
    assert_eq!(
        view["ids"],
        [
            Attr::Known(Some("known".into())),
            Attr::Unknown,
            Attr::Known(None)
        ]
    );
    let err = value.to_json().unwrap_err();
    assert!(err.is_unknown());
    assert!(err.to_string().starts_with(".ids[1]:"));
    assert!(serde_json::to_value(&value).is_err());
    assert_eq!(State::new(value).encode(&Type::Dynamic).unwrap(), wire);
}

#[test]
fn inferred_dynamic_keeps_unknown_children() {
    let fields = BTreeMap::from([(
        "ids",
        vec![Attr::Known(Some("ok")), Attr::Unknown, Attr::Known(None)],
    )]);
    let value = Dynamic::new(Type::Dynamic, &fields).unwrap();
    assert!(!value.is_wholly_known());
    assert_eq!(
        value.ty(),
        &Type::object([(
            "ids",
            Type::Tuple(vec![Type::String, Type::Dynamic, Type::Dynamic])
        )])
    );
    let view: BTreeMap<String, Vec<Attr<Option<String>>>> = value.decode().unwrap();
    assert_eq!(
        view["ids"],
        [
            Attr::Known(Some("ok".into())),
            Attr::Unknown,
            Attr::Known(None)
        ]
    );
}

#[test]
fn numeric_comparisons_follow_the_schema() {
    let ty = Arc::new(Type::object([
        ("n", Type::list(Type::Number)),
        ("s", Type::String),
    ]));
    let value = |n: Msgpack, s: &str| {
        Value::new(
            Msgpack::Map(vec![
                ("n".into(), Msgpack::Array(vec![n])),
                ("s".into(), s.into()),
            ]),
            ty.clone(),
        )
    };
    let prior = value(0.1f64.into(), "1");
    let equal = value("1e-1".into(), "1");
    assert_eq!(prior, equal);
    assert!(equivalent(
        prior.attribute("n").unwrap(),
        equal.attribute("n").unwrap(),
        &Type::list(Type::Number)
    ));
    assert_ne!(
        prior,
        value("0.100000000000000000000000000000000001".into(), "1")
    );
    assert_ne!(prior, value("0.1".into(), "1.0"));
}

#[test]
fn exact_numbers_roundtrip() {
    for text in [
        "18446744073709551617",
        "0.123456789012345678901234567890123456789",
        "1e-400",
    ] {
        let number: Number = text.parse().unwrap();
        let (wire, decoded) = encode_decode(number.clone(), &Type::Number);
        assert_eq!(wire, Msgpack::from(number.as_str()));
        assert_eq!(decoded.as_str(), text);
    }
    let adjacent = roundtrip(&Msgpack::from("18446744073709551617"), Type::Number);
    assert!(adjacent.decode::<f64>().is_err());
    let exact = roundtrip(&Msgpack::from("18446744073709551616"), Type::Number);
    assert_eq!(exact.decode::<f64>().unwrap(), 2f64.powi(64));
}

fn value_attr<'a>(raw: &'a Msgpack, name: &str) -> &'a Msgpack {
    attribute(raw, name).unwrap()
}

#[test]
fn unknowns_match_cty() {
    let raw = State::new(Attr::<String>::Unknown)
        .encode(&Type::String)
        .unwrap();
    assert_eq!(to_dynamic_value(&raw).msgpack, [0xd4, 0, 0]);
    // A refined unknown (ext 0x0c, {1: false} = "not null") as sent by Terraform for e.g. string templates.
    let refined = DynamicValue {
        msgpack: vec![0xc7, 3, 0x0c, 0x81, 0x01, 0xc2],
        json: Vec::new(),
    };
    let value = Value::from_dynamic_value(Some(&refined), Arc::new(Type::String)).unwrap();
    assert_eq!(value.decode::<Attr<String>>().unwrap(), Attr::Unknown);
}

#[test]
fn unknown_outside_attr_names_the_attribute() {
    let ty = Type::object([("rule", Type::list(Type::object([("port", Type::Number)])))]);
    let raw = Msgpack::Map(vec![(
        "rule".into(),
        Msgpack::Array(vec![Msgpack::Map(vec![("port".into(), unknown())])]),
    )]);
    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct Port {
        port: Option<i64>,
    }
    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct Rules {
        rule: Vec<Port>,
    }
    let error = roundtrip(&raw, ty)
        .decode::<Rules>()
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        ".rule[0].port: value is unknown; use `Attr<T>` or preserve the value with `Dynamic`"
    );
}

#[test]
fn type_mismatch_reports_path() {
    let ty = Type::object([("rule", Type::list(Type::object([("port", Type::Number)])))]);
    let model = json!({ "rule": [{ "port": "22" }] });
    let error = State::new(model).encode(&ty).unwrap_err().to_string();
    assert_eq!(error, ".rule[0].port: string doesn't match type \"number\"");

    let error = State::new(json!({ "nope": 1 }))
        .encode(&ty)
        .unwrap_err()
        .to_string();
    assert_eq!(error, "<root>: attribute \"nope\" isn't part of the schema");
}

#[test]
fn json_state() {
    let ty = Type::object([("n", Type::Number), ("extra", Type::Dynamic)]);
    let state = json!({ "n": 1.5, "extra": { "value": ["a"], "type": ["list", "string"] }, "removed": true });
    let value = Value::new(from_json(&state, &ty).unwrap(), Arc::new(ty));

    #[derive(Debug, PartialEq, Deserialize)]
    struct Old {
        n: f64,
        extra: Dynamic,
    }
    let expected = Old {
        n: 1.5,
        extra: Dynamic::new(Type::list(Type::String), &["a"]).unwrap(),
    };
    assert_eq!(value.decode::<Old>().unwrap(), expected);
}

#[test]
fn attr_with_other_formats() {
    let attrs = vec![Attr::Known(Some(1)), Attr::Known(None), Attr::Unknown];
    let json = serde_json::to_value(&attrs).unwrap();
    assert_eq!(json, json!([1, null, null]));
    let back: Vec<Attr<Option<i64>>> = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(
        back,
        [Attr::Known(Some(1)), Attr::Known(None), Attr::Known(None)]
    );
    let non_nullable: Vec<Attr<i64>> = serde_json::from_value(json).unwrap();
    assert_eq!(non_nullable, [Attr::Known(1), Attr::Unknown, Attr::Unknown]);

    let dynamic = Dynamic::from_json(Type::Number, &json!(2)).unwrap();
    let json = serde_json::to_value(&dynamic).unwrap();
    assert_eq!(json, json!({ "type": "number", "value": 2 }));
    assert_eq!(serde_json::from_value::<Dynamic>(json).unwrap(), dynamic);

    let list = Dynamic::new(Type::list(Type::Dynamic), &["item"]).unwrap();
    assert_eq!(list.to_json().unwrap(), json!(["item"]));
    assert_eq!(
        serde_json::from_value::<Dynamic>(serde_json::to_value(&list).unwrap()).unwrap(),
        list
    );
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TfSchema)]
#[serde(rename_all = "snake_case")]
enum Source {
    Image(Image),
    Build {
        context: String,
        dockerfile: Option<String>,
    },
    Url(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TfSchema)]
struct Image {
    name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TfSchema)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Fast,
    Safe,
}

/// Plain serde derive: numbers are variant indices.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TfSchema)]
#[tf(number)]
enum Level {
    Low,
    High,
}

/// `serde_repr`: numbers are the discriminants.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    serde_repr::Serialize_repr,
    serde_repr::Deserialize_repr,
    TfSchema,
)]
#[tf(number)]
#[repr(u8)]
enum Priority {
    Low = 10,
    High = 20,
}

fn encode_decode<T: Serialize + DeserializeOwned + Send + 'static>(
    value: T,
    ty: &Type,
) -> (Msgpack, T) {
    let raw = State::new(value).encode(ty).unwrap();
    let decoded = roundtrip(&raw, ty.clone()).decode().unwrap();
    (raw, decoded)
}

#[test]
fn enums_with_data() {
    let ty = Source::tf_type();
    assert_eq!(
        ty,
        Type::object([
            ("image", Type::object([("name", Type::String)])),
            (
                "build",
                Type::object([("context", Type::String), ("dockerfile", Type::String)])
            ),
            ("url", Type::String),
        ])
    );

    let image = Source::Image(Image {
        name: "nginx".into(),
    });
    let (raw, decoded) = encode_decode(image.clone(), &ty);
    assert_eq!(decoded, image);
    // The other variants are sent as null.
    assert_eq!(value_attr(&raw, "build"), &Msgpack::Nil);
    assert_eq!(value_attr(&raw, "url"), &Msgpack::Nil);

    let build = Source::Build {
        context: ".".into(),
        dockerfile: None,
    };
    assert_eq!(encode_decode(build.clone(), &ty).1, build);
    let url = Source::Url("https://example.com".into());
    assert_eq!(encode_decode(url.clone(), &ty).1, url);
}

#[test]
fn enums_need_exactly_one_variant() {
    let ty = Type::object([("source", Source::tf_type())]);
    #[derive(Debug, Deserialize)]
    #[allow(dead_code)]
    struct Model {
        source: Source,
    }
    let decode = |source: Msgpack| {
        let raw = Msgpack::Map(vec![("source".into(), source)]);
        roundtrip(&raw, ty.clone())
            .decode::<Model>()
            .unwrap_err()
            .to_string()
    };
    let variants = |url: Msgpack, image: Msgpack| {
        Msgpack::Map(vec![
            ("build".into(), Msgpack::Nil),
            ("image".into(), image),
            ("url".into(), url),
        ])
    };
    let expected = ".source: exactly one of build, image, url must be set";
    assert_eq!(decode(variants(Msgpack::Nil, Msgpack::Nil)), expected);
    let image = Msgpack::Map(vec![("name".into(), "x".into())]);
    assert_eq!(decode(variants("https://x".into(), image)), expected);
    for source in [
        variants(unknown(), unknown()),
        variants("url".into(), unknown()),
    ] {
        let raw = Msgpack::Map(vec![("source".into(), source)]);
        assert!(
            roundtrip(&raw, ty.clone())
                .decode::<Model>()
                .unwrap_err()
                .is_unknown()
        );
    }
    assert_eq!(
        decode(variants(unknown(), Msgpack::Nil)),
        ".source.url: value is unknown; use `Attr<T>` or preserve the value with `Dynamic`"
    );
}

#[test]
fn unit_enums() {
    assert_eq!(Mode::tf_type(), Type::String);
    let (raw, decoded) = encode_decode(Mode::Safe, &Type::String);
    assert_eq!((raw, decoded), (Msgpack::from("safe"), Mode::Safe));

    assert_eq!(Level::tf_type(), Type::Number);
    let (raw, decoded) = encode_decode(Level::High, &Type::Number);
    assert_eq!((raw, decoded), (Msgpack::from(1), Level::High));

    assert_eq!(Priority::tf_type(), Type::Number);
    let (raw, decoded) = encode_decode(Priority::High, &Type::Number);
    assert_eq!((raw, decoded), (Msgpack::from(20), Priority::High));

    let error = roundtrip(&Msgpack::from("slow"), Type::String)
        .decode::<Mode>()
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "<root>: unknown variant `slow`, expected `fast` or `safe`"
    );
}

#[test]
fn numbers_keep_every_digit_without_arbitrary_precision() {
    let ty = Type::object([("n", Type::Number), ("m", Type::Number)]);
    let raw = from_json_slice(br#"{"n": 18446744073709551617.5, "m": "1e400"}"#, &ty).unwrap();
    assert_eq!(
        value_attr(&raw, "n"),
        &Msgpack::from("18446744073709551617.5")
    );

    #[derive(Debug, Deserialize, Serialize)]
    struct Exact {
        n: Number,
        m: Number,
    }
    let exact: Exact = roundtrip(&raw, ty.clone()).decode().unwrap();
    assert_eq!(exact.n.as_str(), "18446744073709551617.5");
    assert_eq!(exact.m, "10e399".parse().unwrap());
    assert_eq!(State::new(exact).encode(&ty).unwrap(), raw);

    // Other formats get a number when one is exact, the digits otherwise.
    let json = |text: &str| serde_json::to_value(text.parse::<Number>().unwrap()).unwrap();
    assert_eq!(json("0.1"), json!(0.1));
    assert_eq!(json("1e3"), json!(1000));
    assert_eq!(
        json("0.1000000000000000000001"),
        json!("0.1000000000000000000001")
    );
    assert_eq!(
        serde_json::from_value::<Vec<Number>>(json!([5, 0.5, "1e400"])).unwrap(),
        ["5", "0.5", "1e400"].map(|n| n.parse::<Number>().unwrap())
    );

    // Integral floats, as cty sends integers beyond i64, decode into integer fields.
    let big = roundtrip(&Msgpack::F64(2f64.powi(63)), Type::Number);
    assert_eq!(big.decode::<u64>().unwrap(), 1 << 63);
}

#[test]
fn enums_in_dynamic_values() {
    for source in [
        Source::Url("https://example.com".into()),
        Source::Image(Image { name: "x".into() }),
    ] {
        let (_, decoded) = encode_decode(source.clone(), &Type::Dynamic);
        assert_eq!(decoded, source);
    }
    assert_eq!(encode_decode(Mode::Fast, &Type::Dynamic).1, Mode::Fast);
}

#[test]
fn unknown_paths() {
    let ty = model_type();
    let mut raw = State::new(model()).encode(&ty).unwrap();
    assert_eq!(
        unknown_path(&raw, &ty),
        Some(crate::proto::tfplugin6::AttributePath::attribute("id"))
    );
    set_attribute(&mut raw, "id", "x".into());
    assert_eq!(unknown_path(&raw, &ty), None);
    set_attribute(&mut raw, "zones", Msgpack::Array(vec![unknown()]));
    assert_eq!(
        unknown_path(&raw, &ty),
        Some(crate::proto::tfplugin6::AttributePath::attribute("zones"))
    );
    null_unknowns(&mut raw);
    assert_eq!(unknown_path(&raw, &ty), None);
}

#[test]
fn dynamic_json_storage_keeps_every_digit() {
    let ty = Type::object([("n", Type::Number)]);
    let dynamic = Dynamic::from_json(ty, &json!({ "n": "18446744073709551617" })).unwrap();
    let stored = serde_json::to_value(&dynamic).unwrap();
    assert_eq!(
        stored,
        json!({ "type": ["object", { "n": "number" }], "value": { "n": "18446744073709551617" } })
    );
    assert_eq!(serde_json::from_value::<Dynamic>(stored).unwrap(), dynamic);
}
