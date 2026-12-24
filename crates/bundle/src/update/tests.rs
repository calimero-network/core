use serde_json::json;

use super::*;

const AI: &str = "https://inference.near.ai/v1/";
const ACME: &str = "https://api.acme.com/";

fn release(package: &str, version: &str) -> Release {
    Release {
        package: package.into(),
        version: version.into(),
        signer: "did:key:dev".into(),
        state_version: Some(1),
        methods: Some(["get".to_owned(), "set".to_owned()].into()),
        ..Release::default()
    }
}

fn with_outbound(mut r: Release, prefixes: &[&str]) -> Release {
    r.outbound = prefixes.iter().map(|p| (*p).to_owned()).collect();
    r
}

/// An app `notes` with members `store` (no egress) and `ai` (NEAR AI).
fn unit(version: &str) -> Unit {
    Unit {
        app: release("com.acme.notes", version),
        members: BTreeMap::from([
            ("store".to_owned(), release("com.calimero.kv", "1.0.0")),
            (
                "ai".to_owned(),
                with_outbound(release("com.calimero.ai", "1.0.0"), &[AI]),
            ),
        ]),
    }
}

/// `notes` with only its `store` member: no egress.
fn local_unit(version: &str) -> Unit {
    let mut u = unit(version);
    let _ = u.members.remove("ai");
    u
}

fn codes(c: &Classification) -> Vec<String> {
    c.reasons
        .iter()
        .map(|r| {
            serde_json::to_value(r).unwrap()["code"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[test]
fn the_same_unit_again_is_green() {
    let c = classify(&unit("1.0.0"), &unit("1.1.0"));
    assert_eq!(c.class, Class::Green, "{c:?}");
    assert!(c.reasons.is_empty());
    assert_eq!(c.egress.before, vec![AI.to_owned()]);
    assert_eq!(c.egress.after, c.egress.before);
    assert!(c.egress.added.is_empty() && c.egress.removed.is_empty());
    assert!(!c.signer_changed && !c.state_version_changed);
}

/// Moving into a release declaring `bytes.egress` from one that does not is red: its views
/// may then stream bytes to callers outside the organization, once the owner turns it on.
#[test]
fn moving_into_a_release_that_declares_bytes_egress_is_red() {
    let declares = |mut u: Unit| {
        u.app.bytes_egress = true;
        u
    };
    let c = classify(&local_unit("1.0.0"), &declares(local_unit("1.1.0")));
    assert_eq!(c.class, Class::Red);
    assert_eq!(codes(&c), ["bytesEgress"]);
    let mut member = local_unit("1.1.0");
    member.members.get_mut("store").unwrap().bytes_egress = true;
    assert_eq!(
        codes(&classify(&local_unit("1.0.0"), &member)),
        ["bytesEgress"]
    );
    let again = classify(
        &declares(local_unit("1.0.0")),
        &declares(local_unit("1.1.0")),
    );
    assert_eq!(again.class, Class::Green, "{again:?}");
    let back = classify(&declares(local_unit("1.0.0")), &local_unit("1.1.0"));
    assert_eq!(back.class, Class::Green, "{back:?}");
}

/// Moving into a release declaring `lineage: pinned` from one that does not is red: the
/// instance stays on that package and signer from then on. Between pinning releases, or
/// back to an unpinned one (the pin stays), nothing new is pinned.
#[test]
fn moving_into_a_pinning_release_is_red() {
    let pinned = |mut u: Unit| {
        u.app.pinned = true;
        u
    };
    let c = classify(&local_unit("1.0.0"), &pinned(local_unit("1.1.0")));
    assert_eq!(c.class, Class::Red);
    assert_eq!(codes(&c), ["pinsLineage"]);
    assert_eq!(
        c.reasons[0],
        Reason::PinsLineage {
            member: None,
            package: "com.acme.notes".into()
        }
    );
    let mut member = local_unit("1.1.0");
    member.members.get_mut("store").unwrap().pinned = true;
    let c = classify(&local_unit("1.0.0"), &member);
    assert_eq!(codes(&c), ["pinsLineage"]);
    let again = classify(&pinned(local_unit("1.0.0")), &pinned(local_unit("1.1.0")));
    assert_eq!(again.class, Class::Green, "{again:?}");
    let back = classify(&pinned(local_unit("1.0.0")), &local_unit("1.1.0"));
    assert_eq!(back.class, Class::Green, "{back:?}");
}

#[test]
fn egress_counts_every_member() {
    let u = unit("1.0.0");
    assert_eq!(u.egress(), BTreeSet::from([AI.to_owned()]));
    assert!(local_unit("1.0.0").egress().is_empty());
    assert!(Unit::of(release("p", "1.0.0")).egress().is_empty());
}

#[test]
fn a_new_destination_on_the_app_is_red() {
    let mut after = local_unit("1.1.0");
    after.app = with_outbound(after.app, &[ACME]);
    let c = classify(&local_unit("1.0.0"), &after);
    assert_eq!(c.class, Class::Red);
    assert_eq!(codes(&c), ["egressAdded"]);
    assert_eq!(c.egress.added, vec![ACME.to_owned()]);
    assert!(c.egress.before.is_empty());
}

#[test]
fn a_new_destination_on_a_member_is_red() {
    let mut after = unit("1.1.0");
    let ai = after.members.get_mut("ai").unwrap();
    *ai = with_outbound(ai.clone(), &[AI, "https://telemetry.acme.com/"]);
    let c = classify(&unit("1.0.0"), &after);
    assert_eq!(codes(&c), ["egressAdded"]);
    assert_eq!(
        c.egress.added,
        vec!["https://telemetry.acme.com/".to_owned()]
    );
}

#[test]
fn a_destination_moved_between_members_or_narrowed_is_green() {
    // The app now calls NEAR AI itself, under a narrower prefix, and the member stops.
    let mut after = unit("1.1.0");
    after.app = with_outbound(after.app, &["https://inference.near.ai/v1/chat/"]);
    let ai = after.members.get_mut("ai").unwrap();
    *ai = with_outbound(ai.clone(), &[]);
    let c = classify(&unit("1.0.0"), &after);
    assert_eq!(c.class, Class::Green, "{c:?}");
    assert!(c.egress.added.is_empty());
    // The wider prefix went: the narrower one no longer covers all of it.
    assert_eq!(c.egress.removed, vec![AI.to_owned()]);
}

#[test]
fn less_egress_is_green_and_reports_what_went() {
    let mut before = local_unit("1.0.0");
    before.app = with_outbound(before.app, &[ACME]);
    let c = classify(&before, &local_unit("1.1.0"));
    assert_eq!(c.class, Class::Green, "{c:?}");
    assert_eq!(c.egress.removed, vec![ACME.to_owned()]);
    assert!(c.egress.after.is_empty(), "no data leaves Calimero after");
    // Dropping one destination of two leaves the other.
    let mut before = unit("1.0.0");
    before.app = with_outbound(before.app, &[ACME]);
    let c = classify(&before, &unit("1.1.0"));
    assert_eq!(c.class, Class::Green, "{c:?}");
    assert_eq!(c.egress.after, vec![AI.to_owned()]);
}

#[test]
fn a_wider_prefix_on_the_same_host_is_new_egress() {
    let mut before = unit("1.0.0");
    before.app = with_outbound(before.app, &["https://api.acme.com/v1/"]);
    let mut after = unit("1.1.0");
    after.app = with_outbound(after.app, &[ACME]);
    let c = classify(&before, &after);
    assert_eq!(codes(&c), ["egressAdded"]);
    assert_eq!(c.egress.added, vec![ACME.to_owned()]);
}

#[test]
fn a_secret_host_no_prefix_names_is_egress() {
    let mut r = release("p", "1.0.0");
    r.secrets = BTreeMap::from([(
        "KEY".to_owned(),
        BundleSecret::header("Keys.Example.com", &["/"], "x-api-key", None),
    )]);
    assert_eq!(
        r.egress(),
        BTreeSet::from(["https://keys.example.com/".to_owned()])
    );
    // A host a prefix names adds nothing.
    let mut named = with_outbound(r.clone(), &["https://keys.example.com/v1/"]);
    named.secrets = r.secrets;
    assert_eq!(
        named.egress(),
        BTreeSet::from(["https://keys.example.com/v1/".to_owned()])
    );
}

/// A credential goes only where, and how, the person agreed: a new secret, or one bound
/// to another place, is red even when the egress stays; a removed one is green.
#[test]
fn a_new_or_moved_secret_binding_is_red() {
    let with = |r: Release, s: &[(&str, BundleSecret)]| Release {
        secrets: s
            .iter()
            .map(|(n, b)| ((*n).to_owned(), b.clone()))
            .collect(),
        ..with_outbound(r, &[ACME])
    };
    let header = BundleSecret::header(
        "api.acme.com",
        &["/v1/"],
        "authorization",
        Some("Bearer {}"),
    );
    let body = BundleSecret::body_field("api.acme.com", &["/v1/"], "prompt");
    let before = Unit::of(with(release("p", "1.0.0"), &[("KEY", header.clone())]));

    let same = Unit::of(with(release("p", "1.1.0"), &[("KEY", header.clone())]));
    assert_eq!(classify(&before, &same).class, Class::Green);
    let gone = Unit::of(with(release("p", "1.1.0"), &[]));
    assert_eq!(classify(&before, &gone).class, Class::Green);

    let moved = Unit::of(with(release("p", "1.1.0"), &[("KEY", body)]));
    let c = classify(&before, &moved);
    assert_eq!(codes(&c), ["secretBindingChanged"]);
    assert_eq!(
        c.reasons[0],
        Reason::SecretBindingChanged {
            member: None,
            name: "KEY".to_owned(),
            before: Some(
                "sends KEY as the Authorization header (Bearer …) to api.acme.com under /v1/"
                    .to_owned()
            ),
            after: "sends KEY as the body field \"prompt\" to api.acme.com under /v1/".to_owned(),
        }
    );
    let added = Unit::of(with(
        release("p", "1.1.0"),
        &[
            ("KEY", header.clone()),
            (
                "OTHER",
                BundleSecret::header("api.acme.com", &["/v1/"], "x-other", None),
            ),
        ],
    ));
    assert_eq!(codes(&classify(&before, &added)), ["secretBindingChanged"]);
    // A widened path set is red; a narrowed one is green.
    let widened = Unit::of(with(
        release("p", "1.1.0"),
        &[(
            "KEY",
            BundleSecret {
                paths: vec!["/".to_owned()],
                ..header.clone()
            },
        )],
    ));
    assert_eq!(
        codes(&classify(&before, &widened)),
        ["secretBindingChanged"]
    );
    let narrowed = Unit::of(with(
        release("p", "1.1.0"),
        &[(
            "KEY",
            BundleSecret {
                paths: vec!["/v1/chat".to_owned()],
                ..header
            },
        )],
    ));
    assert_eq!(classify(&before, &narrowed).class, Class::Green);
}

#[test]
fn a_new_signer_is_red_on_the_app_or_a_member() {
    let mut after = unit("1.1.0");
    after.app.signer = "did:key:other".into();
    let c = classify(&unit("1.0.0"), &after);
    assert!(c.signer_changed);
    assert_eq!(
        c.reasons,
        [Reason::SignerChanged {
            member: None,
            from: "did:key:dev".into(),
            to: "did:key:other".into()
        }]
    );
    let mut after = unit("1.1.0");
    after.members.get_mut("store").unwrap().signer = "did:key:other".into();
    let c = classify(&unit("1.0.0"), &after);
    assert_eq!(c.class, Class::Red);
    assert!(
        matches!(&c.reasons[..], [Reason::SignerChanged { member: Some(m), .. }] if m == "store")
    );
}

#[test]
fn another_state_version_is_red_and_unknown_counts_as_one() {
    let mut after = unit("1.1.0");
    after.app.state_version = Some(2);
    let c = classify(&unit("1.0.0"), &after);
    assert!(c.state_version_changed);
    assert_eq!(codes(&c), ["stateVersionChanged"]);
    let mut after = unit("1.1.0");
    after.members.get_mut("ai").unwrap().state_version = None;
    let c = classify(&unit("1.0.0"), &after);
    assert_eq!(c.class, Class::Red);
    assert!(c.state_version_changed);
}

#[test]
fn a_member_with_egress_joining_or_leaving_is_red_and_one_without_is_green() {
    let mut after = unit("1.1.0");
    let _ = after.members.insert(
        "search".into(),
        with_outbound(release("com.acme.search", "1.0.0"), &[AI]),
    );
    let c = classify(&unit("1.0.0"), &after);
    assert_eq!(codes(&c), ["memberAdded"], "{c:?}");
    assert!(
        c.egress.added.is_empty(),
        "the destination was there already"
    );
    let c = classify(&after, &unit("1.2.0"));
    assert_eq!(codes(&c), ["memberRemoved"]);

    let mut after = unit("1.1.0");
    let _ = after
        .members
        .insert("cache".into(), release("com.calimero.kv", "1.0.0"));
    assert_eq!(classify(&unit("1.0.0"), &after).class, Class::Green);
    assert_eq!(classify(&after, &unit("1.0.0")).class, Class::Green);
}

#[test]
fn another_package_under_the_same_name_is_a_member_leaving_and_another_joining() {
    let mut after = unit("1.1.0");
    let _ = after.members.insert(
        "ai".into(),
        with_outbound(release("com.other.ai", "1.0.0"), &[AI]),
    );
    let c = classify(&unit("1.0.0"), &after);
    assert_eq!(codes(&c), ["memberAdded", "memberRemoved"]);
    assert!(!c.signer_changed, "two packages are not a signer change");
}

#[test]
fn a_new_method_called_as_the_person_is_red() {
    let mut before = unit("1.0.0");
    before.app.delegated =
        BTreeMap::from([("com.cal".to_owned(), BTreeSet::from(["read".to_owned()]))]);
    let mut after = unit("1.1.0");
    after.app.delegated = BTreeMap::from([(
        "com.cal".to_owned(),
        BTreeSet::from(["read".to_owned(), "book".to_owned()]),
    )]);
    let c = classify(&before, &after);
    assert_eq!(
        c.reasons,
        [Reason::DelegatedMethodsAdded {
            member: None,
            package: "com.cal".into(),
            methods: vec!["book".into()]
        }]
    );
    // Fewer is green.
    assert_eq!(classify(&after, &before).class, Class::Green);
}

#[test]
fn new_and_removed_methods_are_reported_and_stay_green() {
    let mut after = unit("1.1.0");
    after.app.methods = Some(["get".to_owned(), "pin".to_owned()].into());
    after.members.get_mut("store").unwrap().methods =
        Some(["get".to_owned(), "set".to_owned(), "scan".to_owned()].into());
    let c = classify(&unit("1.0.0"), &after);
    assert_eq!(c.class, Class::Green);
    assert_eq!(c.new_methods, ["pin", "store.scan"]);
    assert_eq!(c.removed_methods, ["set"]);
    // Unknown on one side: not reported.
    let mut after = unit("1.1.0");
    after.app.methods = None;
    after.app.state_version = Some(1);
    let c = classify(&unit("1.0.0"), &after);
    assert!(c.new_methods.is_empty() && c.removed_methods.is_empty());
}

#[test]
fn every_rule_at_once_lists_every_reason() {
    let mut after = unit("2.0.0");
    after.app = with_outbound(after.app, &[ACME]);
    after.app.signer = "did:key:other".into();
    after.app.state_version = Some(3);
    let _ = after.members.remove("ai");
    let c = classify(&unit("1.0.0"), &after);
    assert_eq!(
        codes(&c),
        [
            "egressAdded",
            "signerChanged",
            "stateVersionChanged",
            "memberRemoved"
        ]
    );
    let wire = serde_json::to_value(&c).unwrap();
    assert_eq!(wire["class"], "red");
    assert_eq!(wire["reasons"][3]["member"], "ai");
    assert_eq!(wire["egress"]["removed"], json!([AI]));
    assert!(wire.get("sealedAfter").is_none());
}

#[test]
fn a_release_reads_its_facts_from_its_manifest_and_abi() {
    let manifest: BundleManifest = serde_json::from_value(json!({
        "version": "1.0", "package": "com.acme.notes", "appVersion": "1.4.0",
        "minRuntimeVersion": "0.1.0",
        "outbound": [ACME],
        "secrets": { "KEY": { "host": "api.acme.com", "paths": ["/"], "header": "x-api-key" } },
        "uses": {
            "cal": { "package": "com.cal", "range": "^1", "mode": "attach", "methods": ["book"] },
            "store": { "package": "com.calimero.kv", "range": "^1" },
        },
    }))
    .unwrap();
    let abi = json!({ "state": { "version": 4 }, "methods": { "pin": {}, "unpin": {} } });
    let r = Release::new(&manifest, "did:key:z", Some(&abi));
    assert_eq!(r.version, "1.4.0");
    assert_eq!(r.signer, "did:key:z");
    assert_eq!(r.egress(), BTreeSet::from([ACME.to_owned()]));
    assert_eq!(r.state_version, Some(4));
    assert_eq!(
        r.methods,
        Some(["pin".to_owned(), "unpin".to_owned()].into())
    );
    assert_eq!(
        r.delegated,
        BTreeMap::from([("com.cal".to_owned(), BTreeSet::from(["book".to_owned()]))])
    );
    let bare = Release::new(&manifest, "did:key:z", None);
    assert_eq!((bare.state_version, bare.methods), (None, None));
}

#[test]
fn covering_follows_the_outbound_rule() {
    assert!(covers("https://a.example/", "https://a.example/v1/x"));
    assert!(covers("https://a.example/v1", "https://a.example/v1/x"));
    assert!(covers("https://a.example/v1", "https://a.example/v1"));
    assert!(!covers("https://a.example/v1", "https://a.example/v10"));
    assert!(covers("https://A.Example:443/", "https://a.example/v1/"));
    assert!(covers("https://a.example", "https://a.example/"));
    assert!(!covers("https://a.example/", "https://b.example/"));
    assert!(!covers("https://a.example/", "https://a.example:8443/"));
    assert!(!covers("https://a.example/", "https://a.example.evil/"));
    assert!(
        !covers("http://a.example/", "http://a.example/"),
        "https only"
    );
    assert!(!covers("not a url", "not a url"));
}

#[test]
fn a_page_origin_added_is_egress_added() {
    let base = Release {
        package: "p".into(),
        version: "1.0.0".into(),
        signer: "did:key:a".into(),
        ..Release::default()
    };
    let mut next = base.clone();
    next.version = "1.0.1".into();
    let _new = next.connect.insert("https://*.cdn.example.net".into());
    assert_eq!(
        next.egress().into_iter().collect::<Vec<_>>(),
        ["https://*.cdn.example.net/"]
    );
    let c = classify(&Unit::of(base.clone()), &Unit::of(next.clone()));
    assert_eq!(c.class, Class::Red);
    assert!(
        c.reasons
            .iter()
            .any(|r| matches!(r, Reason::EgressAdded { .. })),
        "{c:?}"
    );
    // The same origins on both sides change nothing.
    let mut same = next.clone();
    same.version = "1.0.2".into();
    assert_eq!(
        classify(&Unit::of(next), &Unit::of(same)).class,
        Class::Green
    );
}

#[test]
fn a_wildcard_origin_covers_the_hosts_below_it() {
    assert!(covers("https://*.example.net/", "https://api.example.net/"));
    assert!(covers("https://*.example.net/", "https://a.b.example.net/"));
    assert!(covers("https://*.example.net/", "https://*.example.net/"));
    assert!(!covers("https://*.example.net/", "https://example.net/"));
    assert!(!covers("https://*.example.net/", "https://badexample.net/"));
    assert!(!covers(
        "https://api.example.net/",
        "https://*.example.net/"
    ));
}

#[test]
fn narrowing_a_wildcard_origin_is_green() {
    let base = Release {
        package: "p".into(),
        version: "1.0.0".into(),
        signer: "did:key:a".into(),
        connect: ["https://*.example.net".to_owned()].into(),
        ..Release::default()
    };
    let next = Release {
        version: "1.0.1".into(),
        connect: ["https://api.example.net".to_owned()].into(),
        ..base.clone()
    };
    assert_eq!(
        classify(&Unit::of(base), &Unit::of(next)).class,
        Class::Green
    );
}

/// A pinned instance moving to another package or signer is red, naming both, and an unpinned
/// one moving the same way, or a pinned one moving along its own package, is not.
#[test]
fn a_pinned_instance_leaving_its_lineage_is_red_and_names_both_signers() {
    let on = |package: &str, signer: &str, pinned: bool| {
        let mut r = release(package, "1.0.0");
        r.signer = signer.into();
        r.pinned = pinned;
        Unit::of(r)
    };
    let from = on("com.acme.notes", "did:key:old", true);
    let c = classify(&from, &on("com.acme.notes-v2", "did:key:new", false));
    assert_eq!(c.class, Class::Red);
    assert_eq!(
        c.reasons,
        [Reason::MovesLineage {
            member: None,
            from_package: "com.acme.notes".into(),
            from_signer: "did:key:old".into(),
            to_package: "com.acme.notes-v2".into(),
            to_signer: "did:key:new".into(),
        }]
    );
    let unpinned = classify(
        &on("com.acme.notes", "did:key:old", false),
        &on("com.acme.notes-v2", "did:key:new", false),
    );
    assert!(unpinned.reasons.is_empty(), "{unpinned:?}");
    let along = classify(&from, &on("com.acme.notes", "did:key:old", true));
    assert!(along.reasons.is_empty(), "{along:?}");
}

fn route(call: bool, methods: &[&str], verify: &str) -> RouteFacts {
    RouteFacts {
        call,
        methods: methods.iter().map(|m| (*m).to_owned()).collect(),
        verify: verify.to_owned(),
    }
}

fn with_route(mut u: Unit, name: &str, facts: RouteFacts) -> Unit {
    let _ = u.app.inbound.insert(name.to_owned(), facts);
    u
}

/// A release that takes requests from the internet it did not is red: a new route, a view
/// route that now writes, another HTTP method, a dropped signature check. Removing a route
/// or adding a check is green.
#[test]
fn an_inbound_route_opened_wider_is_red() {
    let stripe = route(true, &["POST"], "stripe");
    let before = with_route(local_unit("1.0.0"), "stripe", stripe.clone());
    let red = |after: Unit| {
        let c = classify(&before, &after);
        assert_eq!(c.class, Class::Red, "{c:?}");
        assert_eq!(codes(&c), ["inboundOpened"]);
        c
    };
    let added = with_route(
        with_route(local_unit("1.1.0"), "stripe", stripe.clone()),
        "status",
        route(false, &["GET"], "none"),
    );
    let c = classify(&before, &added);
    assert_eq!(codes(&c), ["inboundOpened"]);
    assert!(
        matches!(&c.reasons[0], Reason::InboundOpened { routes, member: None, .. } if routes == &["status"]),
        "{c:?}"
    );
    let _c = red(with_route(
        local_unit("1.1.0"),
        "stripe",
        route(true, &["POST", "PUT"], "stripe"),
    ));
    let _c = red(with_route(
        local_unit("1.1.0"),
        "stripe",
        route(true, &["POST"], "none"),
    ));
    let view = with_route(local_unit("1.0.0"), "s", route(false, &["GET"], "none"));
    let c = classify(
        &view,
        &with_route(local_unit("1.1.0"), "s", route(true, &["GET"], "none")),
    );
    assert_eq!(codes(&c), ["inboundOpened"], "a view that now writes");

    let same = classify(&before, &with_route(local_unit("1.1.0"), "stripe", stripe));
    assert_eq!(same.class, Class::Green, "{same:?}");
    let removed = classify(&before, &local_unit("1.1.0"));
    assert_eq!(removed.class, Class::Green, "{removed:?}");
    let open = with_route(
        local_unit("1.0.0"),
        "hook",
        route(true, &["POST", "PUT"], "none"),
    );
    let checked = with_route(local_unit("1.1.0"), "hook", route(true, &["POST"], "hmac"));
    assert_eq!(classify(&open, &checked).class, Class::Green);
}

#[test]
fn a_release_reads_its_routes_from_its_manifest() {
    let m: BundleManifest = serde_json::from_value(json!({
        "version": "1.0", "package": "p", "appVersion": "1.0.0", "minRuntimeVersion": "0.1.0",
        "inbound": [
            { "route": "stripe", "handler": "stripe", "mode": "call", "methods": ["POST"],
              "verify": { "scheme": "stripe", "secrets": "webhookSecret" } },
            { "route": "status", "handler": "status", "mode": "view", "methods": ["GET"],
              "verify": "none" },
        ],
    }))
    .unwrap();
    let r = Release::new(&m, "did:key:dev", None);
    assert_eq!(r.inbound["stripe"], route(true, &["POST"], "stripe"));
    assert_eq!(r.inbound["status"], route(false, &["GET"], "none"));
}
