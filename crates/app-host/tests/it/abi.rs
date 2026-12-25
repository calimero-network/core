//! Reading the bundle's `calimero:abi` JSON into method attributes.

use std::time::Duration;

use calimero_app_host::{
    Abi, Budget, ComputeCaps, MethodKind, PrepareError, DEFAULT_ACTION_WALL_SECS,
    MAX_ACTION_WALL_SECS, MAX_COMPUTE_FUEL, SUPPORTED_ABI_VERSIONS,
};
use serde_json::{json, Value};

#[test]
fn abi_reads_method_attributes() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "world": "calimero:app@1.1.1",
        "methods": {
            "init": { "kind": "init", "params": [], "returns": null },
            "book": { "kind": "call", "params": [["roomId", "string"]], "returns": "string" },
            "availability": { "kind": "view" },
            "adminRelease": { "kind": "call", "confirm": true },
            "releaseNoShows": { "kind": "timer", "every": "1m", "allowSystem": true }
        }
    }))
    .unwrap();
    assert_eq!(abi.methods["init"].kind, MethodKind::Init);
    assert_eq!(abi.methods["book"].kind, MethodKind::Call);
    assert_eq!(abi.methods["availability"].kind, MethodKind::View);
    assert!(abi.methods["adminRelease"].confirm);
    let tick = &abi.methods["releaseNoShows"];
    assert_eq!(tick.every, Some(Duration::from_secs(60)));
    assert!(tick.allow_system);

    assert!(
        Abi::from_json(&json!({ "abiVersion": 1, "methods": { "x": { "kind": "timer" } } }))
            .is_err()
    );
    assert!(Abi::from_json(
        &json!({ "abiVersion": 1, "methods": { "x": { "kind": "call", "every": "1m" } } })
    )
    .is_err());
    assert!(Abi::from_json(&json!({ "abiVersion": 1 })).is_err());
}

/// `subscribable` marks a view clients may watch; it is refused on any other kind.
#[test]
fn only_a_view_is_subscribable() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "result": { "kind": "view", "subscribable": true },
            "plain": { "kind": "view" }
        }
    }))
    .unwrap();
    assert!(abi.methods["result"].subscribable);
    assert!(!abi.methods["plain"].subscribable);
    for kind in ["call", "init", "action"] {
        let err = Abi::from_json(&json!({
            "abiVersion": 1,
            "methods": { "x": { "kind": kind, "subscribable": true } }
        }))
        .unwrap_err();
        assert!(err.to_string().contains("only for views"), "{kind}: {err}");
    }
}

/// The app sets how often a watch of a view may be sent a new answer, within 250 ms–10 s.
#[test]
fn a_subscribable_view_carries_its_watch_interval() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "fast": { "kind": "view", "subscribable": true, "watchIntervalMs": 250 },
            "plain": { "kind": "view", "subscribable": true }
        }
    }))
    .unwrap();
    assert_eq!(
        abi.methods["fast"].watch_interval,
        Some(Duration::from_millis(250))
    );
    assert_eq!(abi.methods["plain"].watch_interval, None);
    for (method, why) in [
        (
            json!({ "kind": "view", "subscribable": true, "watchIntervalMs": 100 }),
            "250 to 10000",
        ),
        (
            json!({ "kind": "view", "subscribable": true, "watchIntervalMs": 20_000 }),
            "250 to 10000",
        ),
        (
            json!({ "kind": "view", "watchIntervalMs": 500 }),
            "only for subscribable",
        ),
    ] {
        let err =
            Abi::from_json(&json!({ "abiVersion": 1, "methods": { "x": method } })).unwrap_err();
        assert!(err.to_string().contains(why), "{err}");
    }
}

#[test]
fn an_action_declares_its_wall_clock_and_defaults_to_ten_seconds() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "plain": { "kind": "action" },
            "long": { "kind": "action", "action": { "wallSecs": 120 } },
            "most": { "kind": "action", "action": { "wallSecs": MAX_ACTION_WALL_SECS } }
        }
    }))
    .unwrap();
    let wall = |name: &str| match abi.methods[name].kind {
        MethodKind::Action { wall_secs } => wall_secs,
        ref other => panic!("{name} is {other:?}"),
    };
    assert_eq!(wall("plain"), DEFAULT_ACTION_WALL_SECS);
    assert_eq!(wall("long"), 120);
    assert_eq!(wall("most"), 300);
    assert_eq!(
        Budget::action(120).wall_clock,
        Duration::from_secs(120),
        "fuel and memory stay a call's"
    );
    assert_eq!(Budget::action(120).fuel, Budget::call().fuel);

    for action in [
        json!({ "wallSecs": 0 }),
        json!({ "wallSecs": MAX_ACTION_WALL_SECS + 1 }),
        json!({ "wallSecs": "60" }),
        json!({}),
        json!(60),
    ] {
        let bad =
            json!({ "abiVersion": 1, "methods": { "x": { "kind": "action", "action": action } } });
        assert!(
            matches!(Abi::from_json(&bad), Err(PrepareError::BadAbi(_))),
            "{bad}"
        );
    }
    let on_a_call = json!({ "abiVersion": 1, "methods": { "x": { "kind": "call", "action": { "wallSecs": 60 } } } });
    assert!(matches!(
        Abi::from_json(&on_a_call),
        Err(PrepareError::BadAbi(_))
    ));
}

#[test]
fn abi_ignores_unknown_keys_and_refuses_bad_known_ones() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "futureTopLevel": { "anything": true },
        "methods": { "x": { "kind": "call", "futureAttribute": 7 } }
    }))
    .unwrap();
    assert_eq!(abi.methods["x"].kind, MethodKind::Call);

    for bad in [
        json!({ "abiVersion": 1, "methods": { "x": { "kind": "call", "confirm": "yes" } } }),
        json!({ "abiVersion": 1, "methods": { "x": { "kind": 3 } } }),
        json!({ "abiVersion": 1, "methods": [] }),
        json!({ "abiVersion": "1", "methods": {} }),
        json!({ "abiVersion": 0, "methods": {} }),
        json!({ "abiVersion": 1, "methods": { "t": { "kind": "timer", "every": 5 } } }),
        json!({ "abiVersion": 1, "methods": { "x": { "kind": "migrate" } } }),
        json!({ "abiVersion": 1, "methods": { "x": { "kind": "action", "allowAction": 1 } } }),
    ] {
        assert!(
            matches!(Abi::from_json(&bad), Err(PrepareError::BadAbi(_))),
            "{bad}"
        );
    }
}

#[test]
fn abi_version_is_required_and_checked() {
    assert_eq!(SUPPORTED_ABI_VERSIONS, &[1]);
    assert!(Abi::from_json(&json!({ "abiVersion": 1, "methods": {} })).is_ok());
    assert!(matches!(
        Abi::from_json(&json!({ "abiVersion": 2, "methods": {} })),
        Err(PrepareError::UnsupportedAbiVersion(2))
    ));
    assert!(matches!(
        Abi::from_json(&json!({ "methods": {} })),
        Err(PrepareError::MissingAbiVersion)
    ));
}

#[test]
fn the_abi_reads_which_apps_a_method_allows() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "fromAny": { "kind": "call", "allowApps": ["*"] },
            "fromOne": { "kind": "call", "allowApps": ["app-a"] },
            "fromNone": { "kind": "call" },
        },
    }))
    .unwrap();
    assert!(abi.methods["fromAny"].allows_app("anything"));
    assert!(abi.methods["fromOne"].allows_app("app-a"));
    assert!(!abi.methods["fromOne"].allows_app("app-b"));
    assert!(!abi.methods["fromNone"].allows_app("app-a"));
}

fn abi(methods: Value) -> Result<Abi, PrepareError> {
    Abi::from_json(&json!({ "abiVersion": 1, "methods": methods }))
}

fn compute(fields: Value) -> Value {
    json!({
        "digest": { "kind": "compute", "compute": fields },
        "onDone": { "kind": "call", "computeResult": true },
    })
}

#[test]
fn compute_methods_read_their_caps_and_default_memory_and_wall() {
    let abi = abi(compute(json!({ "fuel": 5, "result": "onDone" }))).unwrap();
    assert_eq!(
        abi.methods["digest"].kind,
        MethodKind::Compute(ComputeCaps {
            fuel: 5,
            memory_mib: 4096,
            wall_secs: 900,
            result: "onDone".to_owned()
        })
    );
    assert!(abi.methods["onDone"].compute_result);
    assert!(!abi.methods["digest"].compute_result);
    let budget = match &abi.methods["digest"].kind {
        MethodKind::Compute(caps) => Budget::compute(caps),
        _ => unreachable!(),
    };
    assert_eq!((budget.fuel, budget.memory_pages), (5, 4096 * 16));
    assert_eq!(budget.wall_clock.as_secs(), 900);
}

#[test]
fn bad_compute_caps_are_refused() {
    let ok = json!({ "fuel": 5, "result": "onDone" });
    let with = |key: &str, value: Value| {
        let mut caps = ok.clone();
        caps[key] = value;
        caps
    };
    let mut bad = vec![
        with("fuel", json!(MAX_COMPUTE_FUEL + 1)),
        with("fuel", json!(0)),
        with("memoryMib", json!(4097)),
        with("wallSecs", json!(901)),
        with("wallSecs", json!("5")),
        with("result", json!("digest")),
        with("result", json!("missing")),
        json!({ "result": "onDone" }),
        json!({ "fuel": 5 }),
    ];
    bad.push(json!(3));
    for caps in bad {
        assert!(
            matches!(abi(compute(caps.clone())), Err(PrepareError::BadAbi(_))),
            "{caps}"
        );
    }
    let at_max =
        json!({ "fuel": MAX_COMPUTE_FUEL, "memoryMib": 4096, "wallSecs": 900, "result": "onDone" });
    assert!(abi(compute(at_max)).is_ok());
    assert!(matches!(
        abi(json!({ "x": { "kind": "compute" } })),
        Err(PrepareError::BadAbi(_))
    ));
    assert!(matches!(
        abi(json!({ "x": { "kind": "call", "compute": { "fuel": 1, "result": "x" } } })),
        Err(PrepareError::BadAbi(_))
    ));
}

#[test]
fn a_compute_world_abi_lists_compute_methods_without_their_result_methods() {
    let only_digest = json!({
        "abiVersion": 1,
        "world": "calimero:app/compute@1.1.1",
        "methods": { "digest": { "kind": "compute", "compute": { "fuel": 5, "result": "onDone" } } },
    });
    let abi = Abi::from_json(&only_digest).unwrap();
    assert!(matches!(abi.methods["digest"].kind, MethodKind::Compute(_)));
    let mut other = only_digest.clone();
    other["methods"]["bump"] = json!({ "kind": "call" });
    assert!(matches!(
        Abi::from_json(&other),
        Err(PrepareError::BadAbi(_))
    ));
    // A compute component built on the earlier minor names a world this host no longer runs.
    let mut older = only_digest.clone();
    older["world"] = json!("calimero:app/compute@0.7.0");
    assert!(matches!(
        Abi::from_json(&older),
        Err(PrepareError::BadAbi(_))
    ));
    let mut app_world = only_digest;
    app_world["world"] = json!("calimero:app@1.1.1");
    assert!(matches!(
        Abi::from_json(&app_world),
        Err(PrepareError::BadAbi(_))
    ));
}

#[test]
fn compute_keys_other_than_on_a_compute_method_are_refused() {
    let caps = json!({ "fuel": 1, "result": "onDone" });
    for kind in ["call", "view", "init"] {
        let methods = json!({
            "x": { "kind": kind, "compute": caps },
            "onDone": { "kind": "call", "computeResult": true },
        });
        assert!(
            matches!(abi(methods), Err(PrepareError::BadAbi(_))),
            "{kind}"
        );
    }
    let timer = json!({
        "x": { "kind": "timer", "every": "1m", "compute": caps },
        "onDone": { "kind": "call", "computeResult": true },
    });
    assert!(matches!(abi(timer), Err(PrepareError::BadAbi(_))));
}

#[test]
fn compute_result_is_only_for_call_methods() {
    for kind in ["view", "init", "compute"] {
        let mut method = json!({ "kind": kind, "computeResult": true });
        if kind == "compute" {
            method["compute"] = json!({ "fuel": 1, "result": "x" });
        }
        assert!(
            matches!(abi(json!({ "x": method })), Err(PrepareError::BadAbi(_))),
            "{kind}"
        );
    }
    let timer = json!({ "x": { "kind": "timer", "every": "1m", "computeResult": true } });
    assert!(matches!(abi(timer), Err(PrepareError::BadAbi(_))));
}

/// `acceptsBody` marks a call that takes the request's byte body; it is refused on any other kind.
#[test]
fn only_a_call_accepts_a_body() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "upload": { "kind": "call", "acceptsBody": true },
            "plain": { "kind": "call" }
        }
    }))
    .unwrap();
    assert!(abi.methods["upload"].accepts_body);
    assert!(!abi.methods["plain"].accepts_body);
    for kind in ["view", "init", "action"] {
        let err = Abi::from_json(&json!({
            "abiVersion": 1,
            "methods": { "x": { "kind": kind, "acceptsBody": true } }
        }))
        .unwrap_err();
        assert!(err.to_string().contains("only for call"), "{kind}: {err}");
    }
}

/// `visitorBody` names the largest body a public `acceptsBody` call takes from a visitor, as a
/// decimal string of 1 to 16 MiB; `acceptsBody: true` alone takes no visitor's body, and the key
/// on any other method, or with another value, is refused.
#[test]
fn a_public_body_method_declares_the_largest_body_it_takes_from_a_visitor() {
    use calimero_app_host::MAX_VISITOR_BODY_BYTES;
    let with = |extra: Value| {
        let mut m = json!({ "kind": "call", "public": true, "acceptsBody": true });
        m.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        abi(json!({ "x": m }))
    };
    let read = with(json!({ "visitorBody": { "maxBytes": "10485760" } })).unwrap();
    assert_eq!(read.methods["x"].visitor_body, Some(10 << 20));
    assert_eq!(with(json!({})).unwrap().methods["x"].visitor_body, None);
    let max = MAX_VISITOR_BODY_BYTES.to_string();
    assert!(with(json!({ "visitorBody": { "maxBytes": max } })).is_ok());
    for bad in [
        json!({ "visitorBody": true }),
        json!({ "visitorBody": {} }),
        json!({ "visitorBody": { "maxBytes": 1024 } }),
        json!({ "visitorBody": { "maxBytes": "0" } }),
        json!({ "visitorBody": { "maxBytes": "01" } }),
        json!({ "visitorBody": { "maxBytes": (MAX_VISITOR_BODY_BYTES + 1).to_string() } }),
        json!({ "visitorBody": { "maxBytes": "1" }, "public": false }),
        json!({ "visitorBody": { "maxBytes": "1" }, "acceptsBody": false }),
    ] {
        assert!(
            matches!(with(bad.clone()), Err(PrepareError::BadAbi(_))),
            "{bad}"
        );
    }
}

/// A `confirm` call's body would be lost across the step-up, so the ABI refuses both flags.
#[test]
fn a_confirm_method_cannot_accept_a_body() {
    let err = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": { "x": { "kind": "call", "confirm": true, "acceptsBody": true } }
    }))
    .unwrap_err();
    assert!(err.to_string().contains("`confirm`"), "{err}");
}

/// `publicView` marks a view served to anyone; the ABI refuses it on any other kind and beside `confirm`.
#[test]
fn only_a_view_is_public() {
    let abi = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "shown": { "kind": "view", "publicView": true },
            "plain": { "kind": "view" }
        }
    }))
    .unwrap();
    assert!(abi.methods["shown"].public_view);
    assert!(!abi.methods["plain"].public_view);
    for kind in ["call", "init", "action"] {
        let err = Abi::from_json(&json!({
            "abiVersion": 1,
            "methods": { "x": { "kind": kind, "publicView": true } }
        }))
        .unwrap_err();
        assert!(err.to_string().contains("only for views"), "{kind}: {err}");
    }
    let err = Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": { "x": { "kind": "view", "confirm": true, "publicView": true } }
    }))
    .unwrap_err();
    assert!(err.to_string().contains("`confirm`"), "{err}");
}

/// A name starting with `__` belongs to the node (`__secrets`, `__run`): no release declares one,
/// public or not.
#[test]
fn an_abi_declaring_a_node_reserved_name_is_refused() {
    for name in ["__secrets", "__run", "__anything"] {
        for method in [
            json!({ "kind": "view" }),
            json!({ "kind": "view", "publicView": true }),
            json!({ "kind": "call" }),
        ] {
            let abi = json!({ "abiVersion": 1, "methods": { name: method } });
            assert!(
                matches!(Abi::from_json(&abi), Err(PrepareError::BadAbi(_))),
                "{name}"
            );
        }
    }
    let plain = json!({ "abiVersion": 1, "methods": { "a__b": { "kind": "view" } } });
    assert!(Abi::from_json(&plain).is_ok());
}

/// A public method's `rate` reads as calls per second, minute or hour; any other shape, and a
/// `rate` on a method that is not public, is a bad ABI.
#[test]
fn a_public_methods_rate_is_read_and_checked() {
    use calimero_app_host::Rate;
    let abi = |m: Value| Abi::from_json(&json!({ "abiVersion": 1, "methods": { "m": m } }));
    let rated = abi(json!({ "kind": "call", "public": true, "rate": "5/min" })).unwrap();
    assert_eq!(
        rated.methods["m"].rate,
        Some(Rate {
            calls: 5,
            per: Duration::from_secs(60)
        })
    );
    let plain = abi(json!({ "kind": "view", "public": true })).unwrap();
    assert_eq!(plain.methods["m"].rate, None);
    for bad in ["0/s", "05/s", "5/day", "5", "x/s", "-1/s"] {
        assert!(
            abi(json!({ "kind": "call", "public": true, "rate": bad })).is_err(),
            "{bad}"
        );
    }
    assert!(abi(json!({ "kind": "call", "rate": "5/s" })).is_err());
}

/// `jobDelivery` marks the one call a job's delivered file reaches; only the node runs it, so it
/// takes no caller-facing flag and no other kind carries it.
#[test]
fn job_delivery_is_one_plain_call_only_the_node_reaches() {
    let read = abi(json!({
        "onDelivered": { "kind": "call", "jobDelivery": true },
        "plain": { "kind": "call" },
    }))
    .unwrap();
    assert!(read.methods["onDelivered"].job_delivery);
    assert!(!read.methods["plain"].job_delivery);
    assert_eq!(read.job_delivery_method(), Some("onDelivered"));
    for kind in ["view", "init", "action"] {
        let methods = json!({ "x": { "kind": kind, "jobDelivery": true } });
        assert!(
            matches!(abi(methods), Err(PrepareError::BadAbi(_))),
            "{kind}"
        );
    }
    let timer = json!({ "x": { "kind": "timer", "every": "1m", "jobDelivery": true } });
    assert!(matches!(abi(timer), Err(PrepareError::BadAbi(_))));
    for (flag, value) in [
        ("acceptsBody", json!(true)),
        ("computeResult", json!(true)),
        ("public", json!(true)),
        ("allowSystem", json!(true)),
        ("allowAction", json!(true)),
        ("confirm", json!(true)),
        ("allowApps", json!(["*"])),
    ] {
        let mut method = json!({ "kind": "call", "jobDelivery": true });
        method[flag] = value;
        assert!(
            matches!(abi(json!({ "x": method })), Err(PrepareError::BadAbi(_))),
            "{flag}"
        );
    }
    let two = json!({
        "a": { "kind": "call", "jobDelivery": true },
        "b": { "kind": "call", "jobDelivery": true },
    });
    assert!(matches!(abi(two), Err(PrepareError::BadAbi(_))));
    assert_eq!(
        abi(json!({ "plain": { "kind": "call" } }))
            .unwrap()
            .job_delivery_method(),
        None
    );
}
