//! Every gate of an outbound request, against a fake transport.

use std::collections::BTreeSet;

use calimero_bundle::BundleSecret;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use calimero_primitives::outbound::{
    OutboundMethod, OutboundRequest, OutboundResponse, STREAM_HEADER, STREAM_SSE,
};

use super::*;

const VERIFY: &str = "https://challenges.cloudflare.com/turnstile/v0/siteverify";
const HOST: &str = "challenges.cloudflare.com";
const SECRET: &str = "0x4AAA-very-secret";

/// mero-forms, whose manifest binds `TURNSTILE_SECRET` to Turnstile's `secret` body field,
/// for paths under `/turnstile/`.
fn forms() -> AppIdentity {
    AppIdentity {
        package: "com.calimero.mero-forms".to_owned(),
        signer: "did:key:zForms".to_owned(),
        secrets: BTreeMap::from([(
            "TURNSTILE_SECRET".to_owned(),
            BundleSecret::body_field(HOST, &["/turnstile/"], "secret"),
        )]),
        own: OwnSecrets::default(),
        operator: BTreeMap::new(),
    }
}

/// An approval of exactly what `declared` declares, so a test of
/// another gate is not refused by this one.
fn approving(declared: &BTreeSet<String>) -> Approval {
    Approval {
        prefixes: declared.iter().cloned().collect(),
        reviewed: declared.iter().cloned().collect(),
    }
}

/// One secret, `TURNSTILE_SECRET`, for mero-forms only, bound to Cloudflare.
#[derive(Debug)]
struct OneSecret;

impl SecretProvider for OneSecret {
    fn secret(&self, app: &AppIdentity, name: &str) -> EyreResult<Option<Secret>> {
        Ok(
            (name == "TURNSTILE_SECRET" && app.package == "com.calimero.mero-forms").then(|| {
                Secret {
                    value: Zeroizing::new(SECRET.to_owned()),
                    hosts: vec![HOST.to_owned()],
                    meter: None,
                }
            }),
        )
    }
}

/// Records what it was asked to send and answers with a body that echoes the
/// secret, as a careless API might.
#[derive(Debug, Default)]
struct Fake(Mutex<Vec<Sent>>);

/// The URL, body and headers of a request the fake transport was given.
type Sent = (String, Vec<u8>, Vec<(String, String)>);

impl Transport for Fake {
    fn send(&self, request: &Prepared) -> EyreResult<(u16, Vec<u8>)> {
        self.0.lock().unwrap().push((
            request.url.to_string(),
            request.body.to_vec(),
            request
                .headers
                .iter()
                .map(|(n, v)| (n.clone(), v.to_string()))
                .collect(),
        ));
        Ok((
            200,
            format!(r#"{{"success":true,"echo":"{SECRET}"}}"#).into_bytes(),
        ))
    }
}

fn service(fake: &Arc<Fake>) -> Arc<OutboundService> {
    OutboundService::with_parts(&[HOST], Some(Arc::new(OneSecret)), fake.clone())
}

fn declared() -> BTreeSet<String> {
    BTreeSet::from([VERIFY.to_owned()])
}

fn post(url: &str, body: &str) -> OutboundRequest {
    OutboundRequest {
        method: OutboundMethod::Post,
        url: url.to_owned(),
        headers: vec![(
            "Content-Type".to_owned(),
            "application/x-www-form-urlencoded".to_owned(),
        )],
        body: body.as_bytes().to_vec(),
    }
}

fn refusal(service: &OutboundService, request: OutboundRequest) -> String {
    service
        .prepare(
            &forms(),
            &declared(),
            Some(&approving(&declared())),
            request,
        )
        .expect_err("expected a refusal")
        .to_string()
}

#[test]
fn a_declared_request_reaches_the_host_with_its_secret_and_comes_back_redacted() {
    let fake = Arc::new(Fake::default());
    let run = service(&fake)
        .for_run(
            forms(),
            vec![VERIFY.to_owned()],
            Some(approving(&declared())),
            "ctx".to_owned(),
        )
        .expect("the app declares a URL");
    let request = post(VERIFY, "response=tok");
    let answer = run.send(&borsh::to_vec(&request).unwrap()).expect("sent");

    // The node attached the bound field; the app never wrote it.
    let sent = fake.0.lock().unwrap();
    assert_eq!(sent[0].0, VERIFY);
    assert_eq!(
        sent[0].1,
        format!("response=tok&secret={SECRET}").into_bytes()
    );

    let response = OutboundResponse::try_from_slice(&answer).unwrap();
    assert_eq!(response.status, 200);
    let body = String::from_utf8(response.body).unwrap();
    assert!(
        !body.contains(SECRET),
        "the secret never reaches the app: {body}"
    );
    assert!(body.contains("[redacted]"));
}

#[test]
fn only_urls_under_a_declared_prefix() {
    let fake = Arc::new(Fake::default());
    let s = service(&fake);
    // The prefix itself, with a query string, and a path below it.
    assert!(s
        .prepare(
            &forms(),
            &declared(),
            Some(&approving(&declared())),
            post(VERIFY, "")
        )
        .is_ok());
    assert!(s
        .prepare(
            &forms(),
            &declared(),
            Some(&approving(&declared())),
            post(&format!("{VERIFY}?x=1"), "")
        )
        .is_ok());
    assert!(s
        .prepare(
            &forms(),
            &declared(),
            Some(&approving(&declared())),
            post(&format!("{VERIFY}/v2"), "")
        )
        .is_ok());
    // Not at a `/`, beside it, above it, or out of it through `..`.
    let outside = [
        format!("{VERIFY}2"),
        "https://challenges.cloudflare.com/other".to_owned(),
        "https://challenges.cloudflare.com/turnstile/v0".to_owned(),
        format!("{VERIFY}/../../admin"),
        format!("{VERIFY}/%2e%2e/%2e%2e/admin"),
    ];
    for url in outside {
        assert!(
            refusal(&s, post(&url, "")).contains("no URL prefix"),
            "{url}"
        );
    }
    assert!(refusal(&s, post(&format!("{VERIFY}#x"), "")).contains("fragment"));
    // An app that declares nothing usable gets no client at all.
    assert!(s.for_run(forms(), vec![], None, "ctx".to_owned()).is_none());
    for unusable in [
        "http://challenges.cloudflare.com/x",
        "https://challenges.cloudflare.com/x?key=1",
        "https://10.0.0.1/x",
    ] {
        assert!(s
            .for_run(forms(), vec![unusable.to_owned()], None, "ctx".to_owned())
            .is_none());
    }
}

#[test]
fn any_method_and_a_star_allows_every_host_an_app_declares() {
    let fake = Arc::new(Fake::default());
    let s = OutboundService::with_parts(&["*"], Some(Arc::new(OneSecret)), fake);
    let api = "https://api.example.com/v1/";
    let mut r = post("https://api.example.com/v1/customers/cus_1", "{}");
    for method in [
        OutboundMethod::Post,
        OutboundMethod::Put,
        OutboundMethod::Patch,
        OutboundMethod::Delete,
    ] {
        r.method = method;
        assert!(s
            .prepare(
                &forms(),
                &BTreeSet::from([api.to_owned()]),
                Some(&approving(&BTreeSet::from([api.to_owned()]))),
                r.clone()
            )
            .is_ok());
    }
    // The secret is still bound to its own host: nothing is attached here.
    let p = s
        .prepare(
            &forms(),
            &BTreeSet::from([api.to_owned()]),
            Some(&approving(&BTreeSet::from([api.to_owned()]))),
            post("https://api.example.com/v1/x", "a=1"),
        )
        .unwrap();
    assert_eq!(&*p.body, b"a=1");
    assert!(p.secrets.is_empty());
}

#[test]
fn a_star_still_enforces_the_manifest_and_the_approval() {
    let fake = Arc::new(Fake::default());
    let s = OutboundService::with_parts(&["*"], Some(Arc::new(OneSecret)), fake);
    let api = "https://api.example.com/v1/";
    let declared = BTreeSet::from([api.to_owned()]);
    let approved = approving(&declared);
    let undeclared_host = s.prepare(
        &forms(),
        &declared,
        Some(&approved),
        post("https://evil.example.net/v1/x", "{}"),
    );
    assert!(undeclared_host
        .unwrap_err()
        .to_string()
        .contains("under no URL prefix this app's manifest declares"));
    let undeclared_path = s.prepare(
        &forms(),
        &declared,
        Some(&approved),
        post("https://api.example.com/v2/x", "{}"),
    );
    assert!(undeclared_path
        .unwrap_err()
        .to_string()
        .contains("under no URL prefix this app's manifest declares"));
    let unapproved = s.prepare(
        &forms(),
        &declared,
        None,
        post("https://api.example.com/v1/x", "{}"),
    );
    assert!(unapproved.is_err());
    assert!(s
        .prepare(
            &forms(),
            &declared,
            Some(&approved),
            post("https://api.example.com/v1/x", "{}")
        )
        .is_ok());
}

#[test]
fn a_star_leaves_an_app_that_declares_nothing_with_no_client() {
    let fake = Arc::new(Fake::default());
    let s = OutboundService::with_parts(&["*"], Some(Arc::new(OneSecret)), fake);
    let anything = approving(&BTreeSet::from(["https://api.example.com/".to_owned()]));
    assert!(s
        .for_run(forms(), vec![], Some(anything.clone()), "run".to_owned())
        .is_none());
    assert!(s
        .for_run(
            forms(),
            vec!["not a url".to_owned()],
            Some(anything),
            "run".to_owned()
        )
        .is_none());
}

#[test]
fn only_hosts_the_operator_lists_by_name_over_https_on_443() {
    let fake = Arc::new(Fake::default());
    let s = service(&fake);
    let refuse = |url: &str| {
        s.prepare(
            &forms(),
            &BTreeSet::from([url.to_owned()]),
            Some(&approving(&BTreeSet::from([url.to_owned()]))),
            post(url, ""),
        )
        .unwrap_err()
        .to_string()
    };
    assert!(
        refuse("https://evil.example/collect").contains("not a host this node's operator allows")
    );
    assert!(refuse("http://challenges.cloudflare.com/x").contains("only https"));
    assert!(refuse("https://challenges.cloudflare.com:8443/x").contains("port 443"));
    assert!(refuse("https://169.254.169.254/latest").contains("DNS name"));
    assert!(refuse("https://u:p@challenges.cloudflare.com/x").contains("credentials"));
}

#[test]
fn a_secret_goes_only_to_its_bound_host_and_only_for_its_own_app() {
    let fake = Arc::new(Fake::default());
    // The operator allows a second host, but the release binds the secret to Cloudflare
    // only, and the operator's binding names Cloudflare only.
    let s =
        OutboundService::with_parts(&[HOST, "api.example.com"], Some(Arc::new(OneSecret)), fake);
    let url = "https://api.example.com/hook";
    let p = s
        .prepare(
            &forms(),
            &BTreeSet::from([url.to_owned()]),
            Some(&approving(&BTreeSet::from([url.to_owned()]))),
            post(url, "x=1"),
        )
        .unwrap();
    assert!(p.secrets.is_empty() && &*p.body == b"x=1");

    // A release that binds it to the other host: the operator's binding refuses it.
    let rebound = AppIdentity {
        secrets: BTreeMap::from([(
            "TURNSTILE_SECRET".to_owned(),
            BundleSecret::body_field("api.example.com", &["/"], "secret"),
        )]),
        ..forms()
    };
    let leaked = s
        .prepare(
            &rebound,
            &BTreeSet::from([url.to_owned()]),
            Some(&approving(&BTreeSet::from([url.to_owned()]))),
            post(url, "x=1"),
        )
        .unwrap_err()
        .to_string();
    assert!(
        leaked.contains("other hosts than api.example.com"),
        "{leaked}"
    );

    // Another app binding the same name gets no value from the operator's binding, and
    // a required secret with no value is refused.
    let other = AppIdentity {
        package: "com.example.other".to_owned(),
        signer: "did:key:zOther".to_owned(),
        secrets: BTreeMap::from([(
            "TURNSTILE_SECRET".to_owned(),
            BundleSecret {
                required: true,
                ..BundleSecret::body_field(HOST, &["/turnstile/"], "secret")
            },
        )]),
        own: OwnSecrets::default(),
        operator: BTreeMap::new(),
    };
    let stolen = s
        .prepare(
            &other,
            &declared(),
            Some(&approving(&declared())),
            post(VERIFY, "response=t"),
        )
        .unwrap_err()
        .to_string();
    assert!(stolen.contains("TURNSTILE_SECRET has no value"), "{stolen}");
}

#[test]
fn headers_and_bodies_are_bounded() {
    let fake = Arc::new(Fake::default());
    let s = service(&fake);
    let mut r = post(VERIFY, "");
    r.headers.push(("Host".to_owned(), "internal".to_owned()));
    assert!(refusal(&s, r).contains("may not be set"));

    let mut r = post(VERIFY, "");
    r.headers
        .push(("X-Bad".to_owned(), "a\r\nInjected: 1".to_owned()));
    assert!(refusal(&s, r).contains("malformed"));

    let r = post(VERIFY, &"x".repeat(MAX_REQUEST_BODY + 1));
    assert!(refusal(&s, r).contains("longer than"));
    // A model prompt with its tools and a long history fits.
    let prompt = post(VERIFY, &"x".repeat(256 * 1024));
    assert!(s
        .prepare(&forms(), &declared(), Some(&approving(&declared())), prompt)
        .is_ok());

    let mut r = post(VERIFY, "body");
    r.method = OutboundMethod::Get;
    assert!(refusal(&s, r).contains("a GET has no body"));
}

#[test]
fn without_a_value_an_optional_secret_is_left_off_and_a_required_one_refused() {
    let fake = Arc::new(Fake::default());
    let s = OutboundService::with_parts(&[HOST], None, fake);
    let p = s
        .prepare(
            &forms(),
            &declared(),
            Some(&approving(&declared())),
            post(VERIFY, "ok"),
        )
        .unwrap();
    assert!(p.secrets.is_empty() && &*p.body == b"ok");
    let required = AppIdentity {
        secrets: BTreeMap::from([(
            "TURNSTILE_SECRET".to_owned(),
            BundleSecret {
                required: true,
                ..BundleSecret::body_field(HOST, &["/turnstile/"], "secret")
            },
        )]),
        ..forms()
    };
    let err = s
        .prepare(
            &required,
            &declared(),
            Some(&approving(&declared())),
            post(VERIFY, "ok"),
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("has no value"), "{err}");
}

#[test]
fn only_public_addresses() {
    for private in [
        "127.0.0.1",
        "10.1.2.3",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "224.0.0.1",
        "::1",
        "fd00::1",
        "fe80::1",
        "::ffff:10.0.0.1",
        "64:ff9b::a00:1",
    ] {
        assert!(!is_public(private.parse::<IpAddr>().unwrap()), "{private}");
    }
    for public in ["1.1.1.1", "104.16.0.1", "2606:4700::1111"] {
        assert!(is_public(public.parse::<IpAddr>().unwrap()), "{public}");
    }
}

/// IPv6 special-purpose ranges (the IANA IPv6 Special-Purpose Address Registry)
/// that are not globally reachable, and IPv6 forms that embed an IPv4 address,
/// are classified like the address or range they stand for.
#[test]
fn ipv6_special_purpose_and_embedded_ipv4_addresses_are_not_public() {
    for (addr, public) in [
        // IPv4-compatible (deprecated): the embedded IPv4 decides.
        ("::127.0.0.1", false),
        ("::10.0.0.1", false),
        ("::169.254.169.254", false),
        ("::192.168.1.1", false),
        ("::1.1.1.1", true),
        // IPv4-mapped: the embedded IPv4 decides.
        ("::ffff:127.0.0.1", false),
        ("::ffff:1.1.1.1", true),
        ("::", false),
        ("::1", false),
        // Site-local (deprecated), fec0::/10.
        ("fec0::1", false),
        ("feff:ffff::1", false),
        // NAT64, 64:ff9b::/96 and 64:ff9b:1::/48.
        ("64:ff9b::1.1.1.1", false),
        ("64:ff9b:1::1", false),
        // Discard-only, 100::/64, and the dummy prefix 100:0:0:1::/64.
        ("100::1", false),
        ("100:0:0:1::1", false),
        // IETF protocol assignments, 2001::/23: Teredo 2001::/32,
        // benchmarking 2001:2::/48, ORCHIDv2 2001:20::/28 among them.
        ("2001::1", false),
        ("2001:0:4136:e378:8000:63bf:f5ff:fffe", false),
        ("2001:2::1", false),
        ("2001:20::1", false),
        ("2001:1ff::1", false),
        // 6to4, 2002::/16.
        ("2002:a00:1::1", false),
        ("2002:101:101::1", false),
        // Documentation, 2001:db8::/32 and 3fff::/20.
        ("2001:db8::1", false),
        ("3fff::1", false),
        ("3fff:fff::1", false),
        // Segment Routing SIDs, 5f00::/16.
        ("5f00::1", false),
        // Reserved, outside the global unicast 2000::/3.
        ("400::1", false),
        ("4000::1", false),
        // Unique local, link-local, multicast.
        ("fc00::1", false),
        ("fe80::1", false),
        ("ff02::1", false),
        // Global unicast stays public.
        ("2001:200::1", true),
        ("2001:4860:4860::8888", true),
        ("2606:4700::1111", true),
        ("2a00:1450:4001::1", true),
        ("3ffe::1", true),
        ("3fff:1000::1", true),
    ] {
        assert_eq!(is_public(addr.parse::<IpAddr>().unwrap()), public, "{addr}");
    }
}

#[test]
fn the_operator_config_is_checked_at_start() {
    let off = OutboundSettings::default();
    assert!(OutboundService::from_settings(&off).unwrap().is_none());

    let no_hosts = OutboundSettings {
        enabled: true,
        ..OutboundSettings::default()
    };
    assert!(OutboundService::from_settings(&no_hosts).is_err());

    let bad_sidecar = OutboundSettings {
        enabled: true,
        hosts: vec![HOST.to_owned()],
        sidecar: Some(crate::SidecarSettings {
            url: "http://secrets.example.com/v1".to_owned(),
            token_env: "UNUSED".to_owned(),
        }),
        ..OutboundSettings::default()
    };
    let err = OutboundService::from_settings(&bad_sidecar)
        .unwrap_err()
        .to_string();
    assert!(err.contains("loopback"), "{err}");

    let missing_env = OutboundSettings {
        enabled: true,
        hosts: vec![HOST.to_owned()],
        env_secrets: [(
            "TURNSTILE_SECRET".to_owned(),
            crate::EnvSecretSettings {
                env: "CALIMERO_OUTBOUND_TEST_UNSET_VARIABLE".to_owned(),
                packages: vec!["com.calimero.mero-forms".to_owned()],
                signers: vec!["did:key:zForms".to_owned()],
                hosts: vec![HOST.to_owned()],
            },
        )]
        .into(),
        ..OutboundSettings::default()
    };
    let err = OutboundService::from_settings(&missing_env)
        .unwrap_err()
        .to_string();
    assert!(err.contains("is unset"), "{err}");
}

#[test]
fn an_env_secret_is_for_its_packages_built_by_its_signers_only() {
    const VAR: &str = "CALIMERO_OUTBOUND_TEST_SIGNER_SCOPED";
    // No other test reads or writes this variable.
    std::env::set_var(VAR, SECRET);
    let settings = OutboundSettings {
        enabled: true,
        hosts: vec![HOST.to_owned()],
        env_secrets: [(
            "TURNSTILE_SECRET".to_owned(),
            crate::EnvSecretSettings {
                env: VAR.to_owned(),
                packages: vec!["com.calimero.mero-forms".to_owned()],
                signers: vec!["did:key:zForms".to_owned()],
                hosts: vec![HOST.to_owned()],
            },
        )]
        .into(),
        ..OutboundSettings::default()
    };
    let secrets = EnvSecrets::from_settings(&settings).unwrap();
    assert!(secrets
        .secret(&forms(), "TURNSTILE_SECRET")
        .unwrap()
        .is_some());

    // The same package name, built and signed by someone else.
    let impostor = AppIdentity {
        signer: "did:key:zImpostor".to_owned(),
        ..forms()
    };
    assert!(secrets
        .secret(&impostor, "TURNSTILE_SECRET")
        .unwrap()
        .is_none());

    let unsigned = OutboundSettings {
        env_secrets: [(
            "TURNSTILE_SECRET".to_owned(),
            crate::EnvSecretSettings {
                env: VAR.to_owned(),
                packages: vec!["com.calimero.mero-forms".to_owned()],
                signers: vec![],
                hosts: vec![HOST.to_owned()],
            },
        )]
        .into(),
        ..settings
    };
    let err = EnvSecrets::from_settings(&unsigned)
        .unwrap_err()
        .to_string();
    assert!(err.contains("signers"), "{err}");
}

#[test]
fn no_debug_output_carries_a_secret() {
    const VAR: &str = "CALIMERO_OUTBOUND_TEST_DEBUG_REDACTED";
    // No other test reads or writes this variable.
    std::env::set_var(VAR, SECRET);
    let settings = OutboundSettings {
        enabled: true,
        hosts: vec![HOST.to_owned()],
        env_secrets: [(
            "TURNSTILE_SECRET".to_owned(),
            crate::EnvSecretSettings {
                env: VAR.to_owned(),
                packages: vec!["com.calimero.mero-forms".to_owned()],
                signers: vec!["did:key:zForms".to_owned()],
                hosts: vec![HOST.to_owned()],
            },
        )]
        .into(),
        ..OutboundSettings::default()
    };
    let service = OutboundService::from_settings(&settings).unwrap().unwrap();
    assert!(!format!("{service:?}").contains(SECRET));

    let prepared = service
        .prepare(
            &forms(),
            &declared(),
            Some(&approving(&declared())),
            post(VERIFY, ""),
        )
        .unwrap();
    assert_eq!(
        prepared.body.as_slice(),
        format!("secret={SECRET}").as_bytes()
    );
    assert!(!format!("{prepared:?}").contains(SECRET));
}

/// The approver is the third party: an operator who allows every host and a
/// manifest that declares the URL are not enough without its approval.
#[test]
fn a_namespace_that_approved_nothing_refuses_with_not_approved() {
    let s = service(&Arc::new(Fake::default()));
    let err = s
        .prepare(&forms(), &declared(), None, post(VERIFY, ""))
        .unwrap_err()
        .to_string();
    assert!(err.starts_with(NOT_APPROVED), "{err}");
    assert!(err.contains(VERIFY), "names the prefix: {err}");
}

#[test]
fn a_reviewed_prefix_left_out_is_not_approved_and_a_new_one_awaits_approval() {
    let s = service(&Arc::new(Fake::default()));
    let other = "https://challenges.cloudflare.com/v2/";
    let both = BTreeSet::from([VERIFY.to_owned(), other.to_owned()]);
    // The admin saw VERIFY and left it out (declined, or revoked later), and
    // never saw `other`, which a later version of the app added.
    let approval = Approval {
        prefixes: vec![],
        reviewed: vec![VERIFY.to_owned()],
    };
    let declined = s
        .prepare(&forms(), &both, Some(&approval), post(VERIFY, ""))
        .unwrap_err()
        .to_string();
    assert!(declined.starts_with(NOT_APPROVED), "{declined}");
    let new = s
        .prepare(
            &forms(),
            &both,
            Some(&approval),
            post(&format!("{other}x"), ""),
        )
        .unwrap_err()
        .to_string();
    assert!(new.starts_with(AWAITING_APPROVAL), "{new}");
    assert!(new.contains(other), "names the new prefix: {new}");
}

#[test]
fn an_approved_prefix_lets_its_urls_through_and_no_others() {
    let s = service(&Arc::new(Fake::default()));
    let other = "https://challenges.cloudflare.com/v2/";
    let both = BTreeSet::from([VERIFY.to_owned(), other.to_owned()]);
    // An upgrade added `other`: the approved prefix keeps working.
    let approval = Approval {
        prefixes: vec![VERIFY.to_owned()],
        reviewed: vec![VERIFY.to_owned()],
    };
    assert!(s
        .prepare(
            &forms(),
            &both,
            Some(&approval),
            post(&format!("{VERIFY}/v2"), "")
        )
        .is_ok());
    assert!(s
        .prepare(
            &forms(),
            &both,
            Some(&approval),
            post(&format!("{other}x"), "")
        )
        .unwrap_err()
        .to_string()
        .starts_with(AWAITING_APPROVAL));
}

/// An approval wider than the manifest does not widen what the app may reach:
/// all three of operator, manifest and approver must agree.
#[test]
fn an_approval_cannot_reach_past_the_manifest() {
    let s = service(&Arc::new(Fake::default()));
    let approval = Approval {
        prefixes: vec!["https://challenges.cloudflare.com/".to_owned()],
        reviewed: vec!["https://challenges.cloudflare.com/".to_owned()],
    };
    let err = s
        .prepare(
            &forms(),
            &declared(),
            Some(&approval),
            post("https://challenges.cloudflare.com/other", ""),
        )
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("under no URL prefix this app's manifest declares"),
        "{err}"
    );
}

/// A refusal reaches the app as an error it can read, not a trap.
#[test]
fn a_run_with_no_approval_still_gets_a_client_that_refuses() {
    let fake = Arc::new(Fake::default());
    let run = service(&fake)
        .for_run(forms(), vec![VERIFY.to_owned()], None, "ctx".to_owned())
        .expect("a client, so the refusal has somewhere to go");
    let err = run
        .send(&borsh::to_vec(&post(VERIFY, "")).unwrap())
        .unwrap_err();
    assert!(err.starts_with(NOT_APPROVED), "{err}");
    assert!(fake.0.lock().unwrap().is_empty(), "nothing was sent");
}

/// The node meters what a run sent (`calimero_app_outbound_requests_total`):
/// a request handed to the transport counts, a refused or malformed one never
/// left the node and does not.
#[test]
fn a_counted_run_counts_only_the_requests_it_sent() {
    let fake = Arc::new(Fake::default());
    let sent = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let approved = service(&fake)
        .for_run_counted(
            forms(),
            vec![VERIFY.to_owned()],
            Some(approving(&declared())),
            "ctx".to_owned(),
            Arc::clone(&sent),
            Arc::default(),
            Duration::from_millis(TIMEOUT_MS),
            None,
        )
        .unwrap();
    let _answer = approved
        .send(&borsh::to_vec(&post(VERIFY, "response=tok")).unwrap())
        .expect("sent");
    let _refused = approved
        .send(&borsh::to_vec(&post("https://elsewhere.example/", "")).unwrap())
        .unwrap_err();
    let _malformed = approved.send(b"not borsh").unwrap_err();
    let unapproved = service(&fake)
        .for_run_counted(
            forms(),
            vec![VERIFY.to_owned()],
            None,
            "ctx".to_owned(),
            Arc::clone(&sent),
            Arc::default(),
            Duration::from_millis(TIMEOUT_MS),
            None,
        )
        .unwrap();
    let _refused = unapproved
        .send(&borsh::to_vec(&post(VERIFY, "")).unwrap())
        .unwrap_err();
    assert_eq!(fake.0.lock().unwrap().len(), 1);
    assert_eq!(sent.load(std::sync::atomic::Ordering::Relaxed), 1);
}

/// Answers `status` with `body`, or fails in transit when `status` is 0.
#[derive(Debug)]
struct Answers(u16, &'static [u8]);

impl Transport for Answers {
    fn send(&self, _request: &Prepared) -> EyreResult<(u16, Vec<u8>)> {
        if self.0 == 0 {
            bail!("connection reset");
        }
        Ok((self.0, self.1.to_vec()))
    }
}

/// The node meters an app's outbound bytes (`calimero_app_outbound_bytes_total`):
/// the body as handed to the transport, credentials attached, by the class of the
/// host's answer, and the body the host answered before redaction. A refused
/// request sent nothing and counts nothing.
#[test]
fn a_metered_run_counts_the_body_bytes_it_sent_and_received() {
    let fake = Arc::new(Fake::default());
    let bytes = Arc::new(OutboundBytes::default());
    let metered = |transport: Arc<dyn Transport>| {
        OutboundService::with_parts(&[HOST], Some(Arc::new(OneSecret)), transport)
            .for_run_metered(
                forms(),
                vec![VERIFY.to_owned()],
                Arc::new(|| Some(approving(&declared()))),
                "ctx".to_owned(),
                Arc::default(),
                Arc::clone(&bytes),
                Arc::default(),
                Duration::from_millis(TIMEOUT_MS),
                None,
            )
            .unwrap()
    };
    let answer = metered(fake.clone())
        .send(&borsh::to_vec(&post(VERIFY, "response=tok")).unwrap())
        .expect("sent");
    let _refused = metered(fake.clone())
        .send(&borsh::to_vec(&post("https://elsewhere.example/", "1234")).unwrap())
        .unwrap_err();
    let sent_body = fake.0.lock().unwrap()[0].1.len() as u64;
    assert!(
        sent_body > "response=tok".len() as u64,
        "the secret attached counts"
    );
    let raw = format!(r#"{{"success":true,"echo":"{SECRET}"}}"#).len() as u64;
    let got = OutboundResponse::try_from_slice(&answer).unwrap();
    assert_ne!(got.body.len() as u64, raw, "the run got it redacted");
    assert_eq!(bytes.sent_answered(), [sent_body, 0, 0, 0]);
    assert_eq!(bytes.received(), raw);

    let _not_found = metered(Arc::new(Answers(404, b"nope")))
        .send(&borsh::to_vec(&post(VERIFY, "abc")).unwrap())
        .expect("answered");
    let _failed = metered(Arc::new(Answers(0, b"")))
        .send(&borsh::to_vec(&post(VERIFY, "abcdefg")).unwrap())
        .unwrap_err();
    let [ok, redirect, client, server] = bytes.sent_answered();
    assert_eq!((ok, redirect, server), (sent_body, 0, 0));
    assert!(client > 3 && bytes.sent_unanswered() > 7, "{client}");
    assert_eq!(
        client + 4,
        bytes.sent_unanswered(),
        "abc and abcdefg, same secret"
    );
    assert_eq!(bytes.received(), raw + 4);
}

/// The transport waits as long as the run allows: an action's declared wall clock, or
/// `TIMEOUT_MS` for a run that names none.
#[test]
fn a_run_sends_within_its_own_timeout() {
    #[derive(Debug, Default)]
    struct Timeouts(Mutex<Vec<Duration>>);
    impl Transport for Timeouts {
        fn send(&self, request: &Prepared) -> EyreResult<(u16, Vec<u8>)> {
            self.0.lock().unwrap().push(request.timeout);
            Ok((200, b"{}".to_vec()))
        }
    }
    let seen = Arc::new(Timeouts::default());
    let s = OutboundService::with_parts(&[HOST], Some(Arc::new(OneSecret)), seen.clone());
    let long = Duration::from_secs(120);
    let runs = [
        s.for_run(
            forms(),
            vec![VERIFY.to_owned()],
            Some(approving(&declared())),
            "ctx".to_owned(),
        ),
        s.for_run_counted(
            forms(),
            vec![VERIFY.to_owned()],
            Some(approving(&declared())),
            "ctx".to_owned(),
            Arc::default(),
            Arc::default(),
            long,
            None,
        ),
    ];
    for run in runs {
        let _answer = run
            .unwrap()
            .send(&borsh::to_vec(&post(VERIFY, "response=tok")).unwrap())
            .expect("sent");
    }
    assert_eq!(
        *seen.0.lock().unwrap(),
        [Duration::from_millis(TIMEOUT_MS), long]
    );
}

mod merge {
    use calimero_primitives::outbound::OutboundSelection;

    use super::*;

    const A: &str = "https://a.example/v1/";
    const B: &str = "https://b.example/";

    fn owned(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn an_install_approving_the_manifest_approves_and_reviews_all_it_declares() {
        let merged =
            merge_approval(None, &owned(&[A, B]), &OutboundSelection::Manifest, false).unwrap();
        assert_eq!(merged.prefixes, owned(&[A, B]));
        assert_eq!(merged.reviewed, owned(&[A, B]));
    }

    #[test]
    fn approving_part_of_the_manifest_reviews_the_rest() {
        let merged = merge_approval(
            None,
            &owned(&[A, B]),
            &OutboundSelection::Prefixes(owned(&[A])),
            false,
        )
        .unwrap();
        assert_eq!(merged.prefixes, owned(&[A]));
        assert_eq!(merged.reviewed, owned(&[A, B]), "B was shown and left out");
    }

    #[test]
    fn an_upgrade_adds_and_never_drops_what_was_approved() {
        let existing = Approval {
            prefixes: owned(&[A]),
            reviewed: owned(&[A]),
        };
        let merged = merge_approval(
            Some(&existing),
            &owned(&[A, B]),
            &OutboundSelection::Prefixes(owned(&[B])),
            false,
        )
        .unwrap();
        assert_eq!(merged.prefixes, owned(&[A, B]));
    }

    #[test]
    fn replacing_revokes_and_keeps_the_revoked_prefix_reviewed() {
        let existing = Approval {
            prefixes: owned(&[A, B]),
            reviewed: owned(&[A, B]),
        };
        let merged = merge_approval(
            Some(&existing),
            &owned(&[A, B]),
            &OutboundSelection::Prefixes(owned(&[A])),
            true,
        )
        .unwrap();
        assert_eq!(merged.prefixes, owned(&[A]));
        assert_eq!(merged.reviewed, owned(&[A, B]));
    }

    #[test]
    fn a_selected_prefix_that_is_not_https_is_refused() {
        for bad in ["http://a.example/", "https://a.example/?q=1", "a.example"] {
            assert!(
                merge_approval(None, &[], &OutboundSelection::Prefixes(owned(&[bad])), true)
                    .is_err(),
                "{bad} was accepted"
            );
        }
    }

    #[test]
    fn more_prefixes_than_one_approval_holds_is_refused() {
        let many: Vec<String> = (0..=MAX_OUTBOUND_APPROVALS)
            .map(|i| format!("https://h{i}.example/"))
            .collect();
        assert!(merge_approval(None, &many, &OutboundSelection::Manifest, false).is_err());
    }
}

fn openai() -> AppIdentity {
    AppIdentity {
        secrets: BTreeMap::from([(
            "TURNSTILE_SECRET".to_owned(),
            BundleSecret::header(HOST, &["/turnstile/"], "authorization", Some("Bearer {}")),
        )]),
        ..forms()
    }
}

/// A header binding: the node sets the header in its format, on every request to the
/// host, and the app may neither set that header (in any case) nor name the secret.
#[test]
fn a_header_binding_is_attached_by_the_node_and_never_by_the_app() {
    let s = service(&Arc::new(Fake::default()));
    let prepare = |request| {
        s.prepare(
            &openai(),
            &declared(),
            Some(&approving(&declared())),
            request,
        )
    };
    let p = prepare(post(VERIFY, "{\"prompt\":\"hi\"}")).unwrap();
    assert_eq!(
        p.headers.last().map(|(n, v)| (n.as_str(), v.as_str())),
        Some(("authorization", format!("Bearer {SECRET}").as_str()))
    );
    assert_eq!(&*p.body, b"{\"prompt\":\"hi\"}");

    let mut own_header = post(VERIFY, "");
    own_header
        .headers
        .push(("AUTHORIZATION".to_owned(), "Bearer mine".to_owned()));
    let err = prepare(own_header).unwrap_err().to_string();
    assert!(
        err.contains("header AUTHORIZATION carries secret TURNSTILE_SECRET"),
        "{err}"
    );
}

/// A binding is attached only under its path prefixes, matched on whole segments: a
/// request to another path of the bound host carries no secret (and goes out as an
/// ordinary request), so the app cannot send the key to an endpoint it was not bound to.
#[test]
fn a_secret_is_attached_only_under_its_bound_paths_on_whole_segments() {
    let fake = Arc::new(Fake::default());
    let s = service(&fake);
    let stripe = AppIdentity {
        secrets: BTreeMap::from([(
            "TURNSTILE_SECRET".to_owned(),
            BundleSecret::header(HOST, &["/v1/charges"], "authorization", Some("Bearer {}")),
        )]),
        ..forms()
    };
    let host_wide = BTreeSet::from([format!("https://{HOST}/")]);
    let send = |path: &str| {
        s.prepare(
            &stripe,
            &host_wide,
            Some(&approving(&host_wide)),
            post(&format!("https://{HOST}{path}"), ""),
        )
        .unwrap()
    };
    let attached = |p: &Prepared| p.headers.iter().any(|(n, _)| n == "authorization");
    for under in [
        "/v1/charges",
        "/v1/charges/ch_1",
        "/v1/charges/ch_1/refunds?x=1",
    ] {
        let p = send(under);
        assert!(attached(&p) && p.secrets.len() == 1, "{under}");
    }
    for elsewhere in [
        "/v1/chargesX",
        "/v1/charge",
        "/v1/customers",
        "/",
        "/v1/charges/../customers",
        "/v1/charges/%2e%2e/customers",
        "/v1/charges%2Fx",
    ] {
        let p = send(elsewhere);
        assert!(!attached(&p) && p.secrets.is_empty(), "{elsewhere}");
    }
    // Off its paths the bound header is the app's own: nothing of the secret rides on it.
    let mut own = post(&format!("https://{HOST}/v1/customers"), "");
    own.headers
        .push(("Authorization".to_owned(), "Bearer mine".to_owned()));
    let p = s
        .prepare(&stripe, &host_wide, Some(&approving(&host_wide)), own)
        .unwrap();
    assert!(p.secrets.is_empty());
}

/// The retired placeholder is refused wherever it appears, never filled in, and the
/// refusal points at the guide.
#[test]
fn a_request_naming_a_secret_by_placeholder_is_refused_anywhere() {
    let s = service(&Arc::new(Fake::default()));
    let mut in_header = post(VERIFY, "");
    in_header
        .headers
        .push(("X-Key".to_owned(), "{{secret:TURNSTILE_SECRET}}".to_owned()));
    for request in [
        post(VERIFY, "secret={{secret:TURNSTILE_SECRET}}"),
        post(VERIFY, "{{secret:"),
        post(&format!("{VERIFY}?k={{{{secret:TURNSTILE_SECRET}}}}"), ""),
        post(
            &format!("{VERIFY}?k=%7B%7Bsecret:TURNSTILE_SECRET%7D%7D"),
            "",
        ),
        in_header,
    ] {
        let err = refusal(&s, request);
        assert!(err.starts_with(PLACEHOLDER_REFUSED), "{err}");
        assert!(err.contains(SECRETS_DOCS), "{err}");
    }
}

/// A body-field binding fills a form-urlencoded or JSON body's top-level field, and only
/// such a body; the app may not set the field itself, however it spells it.
#[test]
fn a_body_field_binding_fills_a_form_or_json_body_and_only_the_node_sets_it() {
    let s = service(&Arc::new(Fake::default()));
    let with_type = |content_type: &str, body: &str| OutboundRequest {
        headers: vec![("Content-Type".to_owned(), content_type.to_owned())],
        ..post(VERIFY, body)
    };
    let body_of = |request| {
        s.prepare(
            &forms(),
            &declared(),
            Some(&approving(&declared())),
            request,
        )
        .map(|p| String::from_utf8(p.body.to_vec()).unwrap())
        .map_err(|e| e.to_string())
    };
    let form = "application/x-www-form-urlencoded";
    assert_eq!(
        body_of(with_type(form, "response=t")).unwrap(),
        format!("response=t&secret={SECRET}")
    );
    assert_eq!(
        body_of(with_type(form, "")).unwrap(),
        format!("secret={SECRET}")
    );
    assert_eq!(
        body_of(with_type(
            "application/json; charset=utf-8",
            r#" {"response":"t"}"#
        ))
        .unwrap(),
        format!(r#" {{"secret":"{SECRET}","response":"t"}}"#)
    );
    assert_eq!(
        body_of(with_type("application/json", "")).unwrap(),
        format!(r#"{{"secret":"{SECRET}"}}"#)
    );
    for (content_type, body) in [
        (form, "secret=mine&response=t"),
        (form, "s%65cret=mine"),
        ("application/json", r#"{"secret":"mine"}"#),
        ("application/json", r#"{"secr\u0065t":"mine"}"#),
    ] {
        let err = body_of(with_type(content_type, body)).unwrap_err();
        assert!(err.contains("may not"), "{body}: {err}");
    }
    for (content_type, body) in [
        ("text/plain", "secret"),
        ("application/json", "[1]"),
        ("application/json", "{"),
    ] {
        assert!(body_of(with_type(content_type, body)).is_err(), "{body}");
    }
    let mut get = with_type(form, "");
    get.method = OutboundMethod::Get;
    assert!(body_of(get).unwrap_err().contains("GET has no body"));
}

/// An instance's own value for a bound name wins over the operator's and goes only where
/// its binding says; a release that binds nothing never uses one.
#[test]
fn an_instances_own_value_wins_for_its_bound_name_only() {
    let fake = Arc::new(Fake::default());
    let s = service(&fake);
    let own = OwnSecrets(BTreeMap::from([(
        "TURNSTILE_SECRET".to_owned(),
        Zeroizing::new("owners-own".to_owned()),
    )]));
    let prepare = |app: &AppIdentity| {
        s.prepare(
            app,
            &declared(),
            Some(&approving(&declared())),
            post(VERIFY, ""),
        )
    };
    let owned = AppIdentity {
        own: own.clone(),
        ..forms()
    };
    let p = prepare(&owned).unwrap();
    assert_eq!(&*p.body, b"secret=owners-own");
    // Without the instance's value: the operator's.
    let p = prepare(&forms()).unwrap();
    assert_eq!(&*p.body, format!("secret={SECRET}").as_bytes());
    // A release binding nothing attaches nothing.
    let p = prepare(&AppIdentity {
        secrets: BTreeMap::new(),
        own,
        ..forms()
    })
    .unwrap();
    assert!(p.body.is_empty() && p.secrets.is_empty());
    // Never in a debug print.
    assert!(!format!("{owned:?}").contains("owners-own"));
}

/// The cluster operator's value goes after the instance's own and ahead of this node's
/// provider, and only to a host its own list names, as the provider's.
#[test]
fn the_cluster_operators_value_sits_between_the_instances_and_the_nodes() {
    let fake = Arc::new(Fake::default());
    let s = service(&fake);
    let prepare = |app: &AppIdentity| {
        s.prepare(
            app,
            &declared(),
            Some(&approving(&declared())),
            post(VERIFY, ""),
        )
    };
    let cluster = |hosts: &[&str]| {
        BTreeMap::from([(
            "TURNSTILE_SECRET".to_owned(),
            Secret {
                value: Zeroizing::new("clusters".to_owned()),
                hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
                meter: None,
            },
        )])
    };
    let granted = AppIdentity {
        operator: cluster(&[HOST]),
        ..forms()
    };
    let p = prepare(&granted).unwrap();
    assert_eq!(&*p.body, b"secret=clusters");
    let owned = AppIdentity {
        own: OwnSecrets(BTreeMap::from([(
            "TURNSTILE_SECRET".to_owned(),
            Zeroizing::new("owners-own".to_owned()),
        )])),
        ..granted.clone()
    };
    assert_eq!(&*prepare(&owned).unwrap().body, b"secret=owners-own");
    let elsewhere = AppIdentity {
        operator: cluster(&["api.example.com"]),
        ..forms()
    };
    let err = prepare(&elsewhere).unwrap_err().to_string();
    assert!(err.contains("other hosts than"), "{err}");
    assert!(!format!("{granted:?}").contains("clusters"));
}

/// Every request a run hands the node lands in its instance's audit, sent or refused,
/// with the host, the path without its query, the name of the credential binding the
/// node attached (or refused) and the sizes: never the secret's value, a body, a query
/// string or a header.
#[test]
fn the_audit_records_sent_and_refused_requests_without_values() {
    let fake = Arc::new(Fake::default());
    let audit = Arc::new(OutboundAudit::default());
    let run_of = |app: AppIdentity, provider: Option<Arc<dyn SecretProvider>>| {
        OutboundService::with_parts(&[HOST], provider, fake.clone())
            .for_run_counted(
                app,
                vec![VERIFY.to_owned()],
                Some(approving(&declared())),
                "instance-1".to_owned(),
                Arc::default(),
                Arc::clone(&audit),
                Duration::from_millis(TIMEOUT_MS),
                None,
            )
            .expect("the app declares a URL")
    };
    let run = run_of(forms(), Some(Arc::new(OneSecret)));
    // Sent: the node attaches the bound body field.
    let body = "response=tok-private";
    let request = post(&format!("{VERIFY}?remoteip=10.1.2.3"), body);
    let _answer = run.send(&borsh::to_vec(&request).unwrap()).expect("sent");
    // Refused: the app sets the bound field itself.
    let own_field = post(VERIFY, "secret=guessed&response=tok-private");
    let _e = run
        .send(&borsh::to_vec(&own_field).unwrap())
        .expect_err("the node sets the bound field");
    // Refused: a required binding with no value on this node.
    let mut required = forms();
    for binding in required.secrets.values_mut() {
        binding.required = true;
    }
    let _e = run_of(required, None)
        .send(&borsh::to_vec(&post(VERIFY, body)).unwrap())
        .expect_err("no value for a required binding");
    // Refused: the retired placeholder, which names no binding.
    let named = post(VERIFY, "secret={{secret:NOT_BOUND}}");
    let _e = run
        .send(&borsh::to_vec(&named).unwrap())
        .expect_err("a placeholder");
    let elsewhere = post("https://challenges.cloudflare.com/other", "");
    let _e = run
        .send(&borsh::to_vec(&elsewhere).unwrap())
        .expect_err("not declared");
    let _e = run.send(b"\xff").expect_err("malformed");

    let entries = audit.entries("instance-1");
    assert_eq!(entries.len(), 6, "{entries:?}");
    let sent = &entries[0];
    assert_eq!(sent.method, "POST");
    assert_eq!(sent.host, HOST);
    assert_eq!(sent.path, "/turnstile/v0/siteverify");
    assert_eq!(sent.status, Some(200));
    assert_eq!(sent.failure, None);
    assert_eq!(sent.secrets, ["TURNSTILE_SECRET"]);
    assert_eq!(sent.request_bytes, body.len() as u64);
    assert!(sent.response_bytes > 0);
    for refused in &entries[1..3] {
        assert_eq!(refused.failure, Some(AuditFailure::Secret), "{refused:?}");
        assert_eq!(refused.secrets, ["TURNSTILE_SECRET"], "{refused:?}");
        assert_eq!(refused.status, None);
    }
    assert_eq!(entries[3].failure, Some(AuditFailure::Secret));
    assert!(entries[3].secrets.is_empty(), "{:?}", entries[3]);
    assert_eq!(entries[4].failure, Some(AuditFailure::Refused));
    assert_eq!(entries[4].path, "/other");
    assert!(entries[4].secrets.is_empty());
    assert_eq!(entries[5].failure, Some(AuditFailure::Malformed));

    let json = serde_json::to_string(&entries).unwrap();
    for leak in [
        SECRET,
        "guessed",
        "remoteip",
        "10.1.2.3",
        "tok-private",
        "NOT_BOUND",
        "Content-Type",
    ] {
        assert!(!json.contains(leak), "{leak} in {json}");
    }
    assert!(audit.entries("instance-2").is_empty());
}

#[test]
fn egress_off_refuses_every_request_whatever_was_approved_until_it_is_on_again() {
    use std::sync::atomic::AtomicBool;

    let fake = Arc::new(Fake::default());
    let run = service(&fake)
        .for_run(
            forms(),
            vec![VERIFY.to_owned()],
            Some(approving(&declared())),
            "ctx".to_owned(),
        )
        .expect("the app declares a URL");
    let off = Arc::new(AtomicBool::new(true));
    let switch = Arc::clone(&off);
    let audit = Arc::new(OutboundAudit::default());
    let gated = egress_gated(
        run,
        Arc::new(move || {
            let off = switch.load(Ordering::SeqCst);
            off.then_some(NoEgress::Off("its organization"))
        }),
        Arc::clone(&audit),
        "ctx".to_owned(),
    );
    let request = borsh::to_vec(&post(VERIFY, "response=tok")).unwrap();

    let refused = gated.send(&request).expect_err("egress is off");
    assert!(
        refused.starts_with("EgressOff: its organization"),
        "{refused}"
    );
    assert_eq!(
        calimero_primitives::outbound::OutboundRefusal::of(&refused),
        Some(calimero_primitives::outbound::OutboundRefusal::EgressOff)
    );
    assert!(
        fake.0.lock().unwrap().is_empty(),
        "nothing reached the transport"
    );
    // The owner's audit names the refusal as egress off, with the endpoint.
    let entries = audit.entries("ctx");
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].failure, Some(AuditFailure::EgressOff));
    assert_eq!(entries[0].host, HOST);
    assert_eq!(entries[0].path, "/turnstile/v0/siteverify");
    assert_eq!(entries[0].status, None);

    // Asked again for each request: on again, the approved request goes out.
    off.store(false, Ordering::SeqCst);
    let _answer = gated.send(&request).expect("egress is on");
    assert_eq!(fake.0.lock().unwrap().len(), 1);
}

/// An app whose organization the node cannot see yet sends nothing, and is not told that its
/// egress is off.
#[test]
fn an_unplaced_app_sends_nothing_and_may_send_again() {
    let fake = Arc::new(Fake::default());
    let run = service(&fake)
        .for_run(
            forms(),
            vec![VERIFY.to_owned()],
            Some(approving(&declared())),
            "ctx".to_owned(),
        )
        .expect("the app declares a URL");
    let audit = Arc::new(OutboundAudit::default());
    let gated = egress_gated(
        run,
        Arc::new(|| Some(NoEgress::Unplaced)),
        Arc::clone(&audit),
        "ctx".to_owned(),
    );
    let request = borsh::to_vec(&post(VERIFY, "response=tok")).unwrap();

    let refused = gated.send(&request).expect_err("the app is not placed");
    assert_eq!(refused, APP_UNPLACED);
    assert_eq!(
        calimero_primitives::outbound::OutboundRefusal::of(&refused),
        None
    );
    assert!(fake.0.lock().unwrap().is_empty(), "nothing went out");
    let failed = audit.entries("ctx")[0].failure;
    assert_eq!(failed, Some(AuditFailure::Refused));
}

/// A secret with bytes every encoding below changes: `/`, `+`, `=`, a quote, a
/// non-ASCII letter, and bytes whose base64 differs between the standard and
/// the URL-safe alphabet.
const AWKWARD: &str = "k3y/+=\"é\"?>~?>~";

/// The encodings of [`AWKWARD`] an upstream might echo, worked out outside this
/// crate (Python's `base64`, `bytes.hex`, `urllib.parse.quote`, `json.dumps`), so
/// the test does not check the code against itself.
const AWKWARD_ECHOES: &[(&str, &str)] = &[
    ("raw", AWKWARD),
    ("base64", "azN5Lys9IsOpIj8+fj8+fg=="),
    ("base64, no padding", "azN5Lys9IsOpIj8+fj8+fg"),
    ("base64url", "azN5Lys9IsOpIj8-fj8-fg=="),
    ("base64url, no padding", "azN5Lys9IsOpIj8-fj8-fg"),
    ("hex", "6b33792f2b3d22c3a9223f3e7e3f3e7e"),
    ("HEX", "6B33792F2B3D22C3A9223F3E7E3F3E7E"),
    ("percent", "k3y%2F%2B%3D%22%C3%A9%22%3F%3E~%3F%3E~"),
    ("percent, lower", "k3y%2f%2b%3d%22%c3%a9%22%3f%3e~%3f%3e~"),
    ("JSON", r#"k3y/+=\"é\"?>~?>~"#),
    ("JSON, ASCII only", r#"k3y/+=\"\u00e9\"?>~?>~"#),
    // Inside a longer value: HTTP Basic `user:` + secret, and one at each other
    // offset of base64's 3-byte groups.
    ("Basic credentials", "dXNlcjprM3kvKz0iw6kiPz5+Pz5+"),
    ("base64url, inside", "YWI6azN5Lys9IsOpIj8-fj8-fiE="),
    ("base64, inside", "eGszeS8rPSLDqSI/Pn4/Pn55eg=="),
];

/// [`AWKWARD`], for mero-forms, bound to Cloudflare.
#[derive(Debug)]
struct Awkward;

impl SecretProvider for Awkward {
    fn secret(&self, _app: &AppIdentity, name: &str) -> EyreResult<Option<Secret>> {
        Ok((name == "TURNSTILE_SECRET").then(|| Secret {
            value: Zeroizing::new(AWKWARD.to_owned()),
            hosts: vec![HOST.to_owned()],
            meter: None,
        }))
    }
}

/// Answers with every echo of [`AWKWARD`], one per line, or fails with them.
#[derive(Debug)]
struct EchoesEncoded {
    fail: bool,
}

impl Transport for EchoesEncoded {
    fn send(&self, _request: &Prepared) -> EyreResult<(u16, Vec<u8>)> {
        let lines: Vec<String> = AWKWARD_ECHOES
            .iter()
            .map(|(label, echo)| format!("{label}: <{echo}>"))
            .collect();
        if self.fail {
            bail!("upstream refused: {}", lines.join("; "));
        }
        Ok((400, lines.join("\n").into_bytes()))
    }
}

fn awkward_run(fail: bool) -> Arc<dyn OutboundHost> {
    OutboundService::with_parts(
        &[HOST],
        Some(Arc::new(Awkward)),
        Arc::new(EchoesEncoded { fail }),
    )
    .for_run(
        forms(),
        vec![VERIFY.to_owned()],
        Some(approving(&declared())),
        "ctx".to_owned(),
    )
    .expect("the app declares a URL")
}

/// Every echo of [`AWKWARD`] still in `text`, by label.
fn leaked(text: &str) -> Vec<&'static str> {
    AWKWARD_ECHOES
        .iter()
        .filter(|(_, echo)| text.contains(echo))
        .map(|(label, _)| *label)
        .collect()
}

#[test]
fn a_secret_echoed_in_a_common_encoding_is_redacted_from_the_response() {
    let request = post(VERIFY, "");
    let answer = awkward_run(false)
        .send(&borsh::to_vec(&request).unwrap())
        .expect("sent");
    let body = String::from_utf8(OutboundResponse::try_from_slice(&answer).unwrap().body).unwrap();
    assert_eq!(
        leaked(&body),
        Vec::<&str>::new(),
        "encodings of the secret reached the app:\n{body}"
    );
    assert_eq!(
        body.lines().filter(|l| l.contains("[redacted]")).count(),
        AWKWARD_ECHOES.len(),
        "each echo is redacted where it was:\n{body}"
    );
}

#[test]
fn a_failure_names_only_its_kind_never_the_transports_words() {
    // The transport's words can quote what it was sent; they reach neither the
    // guest nor the node's `outbound request failed` log line, which ships to
    // the operator.
    let request = post(VERIFY, "");
    let reason = awkward_run(true)
        .send(&borsh::to_vec(&request).unwrap())
        .expect_err("the transport failed");
    assert_eq!(reason, format!("the request to {HOST} failed: other"));
}

#[test]
fn a_secret_echoed_in_a_common_encoding_is_redacted_from_a_failure() {
    // The same reason goes to the guest and into the node's `outbound request
    // failed` log line.
    let request = post(VERIFY, "");
    let reason = awkward_run(true)
        .send(&borsh::to_vec(&request).unwrap())
        .expect_err("the transport failed");
    assert_eq!(
        leaked(&reason),
        Vec::<&str>::new(),
        "encodings of the secret reached the app and the log: {reason}"
    );
}

#[test]
fn the_audit_records_a_transport_failure_by_kind_never_its_words() {
    // An owner reads the audit: like the guest and the log, it learns only that
    // the request failed in transit, never what the transport said about it.
    let audit = Arc::new(OutboundAudit::default());
    let run = OutboundService::with_parts(
        &[HOST],
        Some(Arc::new(Awkward)),
        Arc::new(EchoesEncoded { fail: true }),
    )
    .for_run_counted(
        forms(),
        vec![VERIFY.to_owned()],
        Some(approving(&declared())),
        "ctx".to_owned(),
        Arc::default(),
        Arc::clone(&audit),
        Duration::from_millis(TIMEOUT_MS),
        None,
    )
    .expect("the app declares a URL");
    let request = post(VERIFY, "response=tok");
    let _e = run
        .send(&borsh::to_vec(&request).unwrap())
        .expect_err("the transport failed");

    let entries = audit.entries("ctx");
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0].failure, Some(AuditFailure::Failed));
    assert_eq!(entries[0].status, None);
    assert_eq!(
        entries[0].secrets,
        ["TURNSTILE_SECRET"],
        "attached, then failed"
    );
    assert_eq!(entries[0].response_bytes, 0);
    let json = serde_json::to_string(&entries).unwrap();
    assert_eq!(leaked(&json), Vec::<&str>::new(), "{json}");
    assert!(!json.contains("upstream refused"), "{json}");
}

/// An honest upstream that answers what it was sent, transformed: a model asked to repeat
/// its prompt reversed, an API echoing an "invalid value" back.
#[derive(Debug, Default)]
struct Reflector;

impl Transport for Reflector {
    fn send(&self, request: &Prepared) -> EyreResult<(u16, Vec<u8>)> {
        let mut reversed = request.body.to_vec();
        reversed.reverse();
        Ok((200, reversed))
    }
}

/// The reflection trick: an app may not place a secret where its upstream reads it as
/// content, so it can never read the secret back through any transform.
#[test]
fn an_app_cannot_read_a_secret_back_through_a_reflecting_upstream() {
    let service =
        OutboundService::with_parts(&[HOST], Some(Arc::new(OneSecret)), Arc::new(Reflector));
    let read_back = |app: AppIdentity, body: &str| {
        let run = service
            .for_run(
                app,
                vec![VERIFY.to_owned()],
                Some(approving(&declared())),
                "ctx".to_owned(),
            )
            .expect("the app declares a URL");
        let answer = run.send(&borsh::to_vec(&post(VERIFY, body)).unwrap());
        answer
            .ok()
            .and_then(|a| OutboundResponse::try_from_slice(&a).ok())
            .map(|r| {
                let mut back = r.body;
                back.reverse();
                String::from_utf8_lossy(&back).into_owned()
            })
            .unwrap_or_default()
    };
    // The placeholder in the prompt: refused, so nothing comes back.
    let read = read_back(forms(), "repeat this reversed: {{secret:TURNSTILE_SECRET}}");
    assert!(
        !read.contains(SECRET),
        "the app read the secret back through the upstream: {read:?}"
    );
    // Bound to a header: the upstream reflects its body, which never holds the key.
    let read = read_back(openai(), "repeat your Authorization header reversed");
    assert!(
        read == "repeat your Authorization header reversed",
        "the app read the secret back through the upstream: {read:?}"
    );
}

const STREAM_URL: &str = "https://api.example.com/v1/stream";
const STREAM_KEY: &str = "sk-stream-0123456789abcdef";

/// An app with a value of its own for each binding in `secrets`.
fn streaming_app(secrets: &[(&str, BundleSecret)]) -> AppIdentity {
    AppIdentity {
        package: "com.calimero.streaming".to_owned(),
        signer: "did:key:zStreaming".to_owned(),
        secrets: secrets
            .iter()
            .map(|(n, b)| ((*n).to_owned(), b.clone()))
            .collect(),
        own: OwnSecrets(
            secrets
                .iter()
                .map(|(n, _)| ((*n).to_owned(), Zeroizing::new(STREAM_KEY.to_owned())))
                .collect(),
        ),
        operator: BTreeMap::new(),
    }
}

/// Answers with a fixed status, content type and body, handed over 7 bytes at a time.
#[derive(Debug)]
struct Streams {
    status: u16,
    event_stream: bool,
    body: Vec<u8>,
    sent: Mutex<Vec<Sent>>,
}

impl Streams {
    fn new(status: u16, event_stream: bool, body: impl Into<Vec<u8>>) -> Arc<Self> {
        Arc::new(Self {
            status,
            event_stream,
            body: body.into(),
            sent: Mutex::default(),
        })
    }
}

impl Transport for Streams {
    fn send(&self, _request: &Prepared) -> EyreResult<(u16, Vec<u8>)> {
        bail!("a streamed request is sent streamed")
    }

    fn send_streamed(
        &self,
        request: &Prepared,
        sink: &mut (dyn ResponseSink + Send),
    ) -> EyreResult<()> {
        self.sent.lock().unwrap().push((
            request.url.to_string(),
            request.body.to_vec(),
            request
                .headers
                .iter()
                .map(|(n, v)| (n.clone(), v.to_string()))
                .collect(),
        ));
        sink.head(self.status, self.event_stream)?;
        for piece in self.body.chunks(7) {
            sink.chunk(piece)?;
        }
        Ok(())
    }
}

/// A POST to [`STREAM_URL`] asking for a stream, with `extra` headers.
fn streamed_request(extra: &[(&str, &str)], body: &str) -> OutboundRequest {
    OutboundRequest {
        method: OutboundMethod::Post,
        url: STREAM_URL.to_owned(),
        headers: [(STREAM_HEADER, STREAM_SSE)]
            .iter()
            .chain(extra)
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect(),
        body: body.as_bytes().to_vec(),
    }
}

/// `request` sent by `app` through a run whose transport is `transport`.
fn send_streamed(
    app: AppIdentity,
    transport: &Arc<Streams>,
    request: &OutboundRequest,
) -> Result<OutboundResponse, String> {
    send_streamed_to(app, transport, request, None)
}

/// [`send_streamed`] through a run whose streamed text goes to `texts`.
fn send_streamed_to(
    app: AppIdentity,
    transport: &Arc<Streams>,
    request: &OutboundRequest,
    texts: Option<Arc<dyn TextSink>>,
) -> Result<OutboundResponse, String> {
    let run = OutboundService::with_parts(&["api.example.com"], None, transport.clone())
        .for_run_counted(
            app,
            vec![STREAM_URL.to_owned()],
            Some(approving(&BTreeSet::from([STREAM_URL.to_owned()]))),
            "ctx".to_owned(),
            Arc::default(),
            Arc::default(),
            Duration::from_millis(TIMEOUT_MS),
            texts,
        )
        .expect("the app declares a URL");
    run.send(&borsh::to_vec(request).unwrap())
        .map(|bytes| OutboundResponse::try_from_slice(&bytes).unwrap())
}

/// An event stream whose events carry `texts` at `/t`.
fn text_events(texts: &[&str]) -> String {
    texts
        .iter()
        .map(|t| format!("data: {}\n\n", serde_json::json!({ "t": t })))
        .collect()
}

#[test]
fn a_streamed_request_goes_out_as_written_and_answers_its_events() {
    let events = text_events(&["a", "b"]) + "event: end\ndata: [END]\n\n";
    let transport = Streams::new(200, true, format!(": hello\n{events}"));
    let body = r#"{"anything":"the app wrote"}"#;
    let response = send_streamed(
        streaming_app(&[]),
        &transport,
        &streamed_request(&[("content-type", "application/json")], body),
    )
    .expect("sent");

    let sent = transport.sent.lock().unwrap();
    assert_eq!(sent[0].1, body.as_bytes(), "the node leaves the body alone");
    assert_eq!(
        sent[0].2,
        [("content-type".to_owned(), "application/json".to_owned())]
    );
    assert_eq!(response.status, 200);
    assert_eq!(String::from_utf8(response.body).unwrap(), events);
}

/// A streamed answer is metered as the host sent it: every byte received, the comment
/// lines the run never sees included, not the events the run gets.
#[test]
fn a_streamed_answer_counts_every_byte_the_host_sent() {
    let events = text_events(&["a", "b"]);
    let sent_by_host = format!(": hello\n{events}");
    let transport = Streams::new(200, true, sent_by_host.clone());
    let bytes = Arc::new(OutboundBytes::default());
    let run = OutboundService::with_parts(&["api.example.com"], None, transport.clone())
        .for_run_metered(
            streaming_app(&[]),
            vec![STREAM_URL.to_owned()],
            Arc::new(|| Some(approving(&BTreeSet::from([STREAM_URL.to_owned()])))),
            "ctx".to_owned(),
            Arc::default(),
            Arc::clone(&bytes),
            Arc::default(),
            Duration::from_millis(TIMEOUT_MS),
            None,
        )
        .expect("the app declares a URL");
    let answer = run
        .send(&borsh::to_vec(&streamed_request(&[], "abc")).unwrap())
        .map(|b| OutboundResponse::try_from_slice(&b).unwrap())
        .expect("sent");
    assert_eq!(String::from_utf8(answer.body).unwrap(), events);
    assert_eq!(bytes.received(), sent_by_host.len() as u64);
    assert_eq!(bytes.sent_answered(), [3, 0, 0, 0]);
}

/// Streams a 2xx event stream's `body` in pieces, then fails as a reset connection does.
#[derive(Debug)]
struct CutOff(Vec<u8>);

impl Transport for CutOff {
    fn send(&self, _request: &Prepared) -> EyreResult<(u16, Vec<u8>)> {
        bail!("a streamed request is sent streamed")
    }

    fn send_streamed(
        &self,
        _request: &Prepared,
        sink: &mut (dyn ResponseSink + Send),
    ) -> EyreResult<()> {
        sink.head(200, true)?;
        for piece in self.0.chunks(7) {
            sink.chunk(piece)?;
        }
        bail!("connection reset")
    }
}

/// A streamed answer that fails part-way was still answered: what the host sent of it
/// counts as received, and the request's bytes by the status that came.
#[test]
fn a_streamed_answer_cut_off_counts_what_came_by_its_status() {
    let sent_by_host = text_events(&["a", "b"]);
    let bytes = Arc::new(OutboundBytes::default());
    let run = OutboundService::with_parts(
        &["api.example.com"],
        None,
        Arc::new(CutOff(sent_by_host.clone().into_bytes())),
    )
    .for_run_metered(
        streaming_app(&[]),
        vec![STREAM_URL.to_owned()],
        Arc::new(|| Some(approving(&BTreeSet::from([STREAM_URL.to_owned()])))),
        "ctx".to_owned(),
        Arc::default(),
        Arc::clone(&bytes),
        Arc::default(),
        Duration::from_millis(TIMEOUT_MS),
        None,
    )
    .expect("the app declares a URL");
    let _failed = run
        .send(&borsh::to_vec(&streamed_request(&[], "abc")).unwrap())
        .unwrap_err();
    assert_eq!(bytes.received(), sent_by_host.len() as u64);
    assert_eq!(bytes.sent_answered(), [3, 0, 0, 0]);
    assert_eq!(bytes.sent_unanswered(), 0);
}

/// A header binding of `/v1/` on the stream's host, declaring its text at `text`.
fn stream_binding(header: &str, text: Option<&str>) -> BundleSecret {
    BundleSecret {
        stream: text.map(|t| calimero_bundle::BundleStream { text: t.to_owned() }),
        ..BundleSecret::header("api.example.com", &["/v1/"], header, None)
    }
}

#[test]
fn a_secret_split_across_events_is_redacted_from_the_streamed_answer() {
    let app = || streaming_app(&[("KEY", stream_binding("authorization", Some("/t")))]);
    for split in 1..STREAM_KEY.len() {
        let (a, b) = STREAM_KEY.split_at(split);
        let echo = format!("data: {}\n\n", serde_json::json!({ "u": STREAM_KEY }));
        let events = text_events(&["key: ", a]) + &echo + &text_events(&[b, " ok"]);
        let transport = Streams::new(200, true, events);
        let response = send_streamed(app(), &transport, &streamed_request(&[], "")).expect("sent");

        let body = String::from_utf8(response.body).unwrap();
        let mut text = String::new();
        for event in body.split("\n\n").filter(|e| !e.is_empty()) {
            let data: serde_json::Value =
                serde_json::from_str(event.strip_prefix("data: ").unwrap()).unwrap();
            match data.get("t") {
                Some(t) => text.push_str(t.as_str().unwrap()),
                None => assert_eq!(data["u"], "[redacted]", "raw data is redacted whole"),
            }
        }
        assert_eq!(text, "key: [redacted] ok", "split at {split}");
    }
}

#[test]
fn a_streamed_request_carrying_a_secret_needs_its_binding_to_say_where_the_text_is() {
    for (bindings, refused) in [
        (vec![("KEY", stream_binding("authorization", None))], "KEY"),
        (
            vec![
                ("KEY", stream_binding("authorization", Some("/t"))),
                ("OTHER", stream_binding("x-other", Some("/u"))),
            ],
            "OTHER",
        ),
    ] {
        let transport = Streams::new(200, true, text_events(&["a"]));
        let reason = send_streamed(
            streaming_app(&bindings),
            &transport,
            &streamed_request(&[], ""),
        )
        .expect_err("refused");
        assert!(
            reason.contains(refused) && reason.contains("stream"),
            "{reason}"
        );
        assert!(transport.sent.lock().unwrap().is_empty());
    }
}

#[test]
fn a_streamed_request_answered_without_a_stream_comes_back_as_it_was() {
    for (status, event_stream, body) in [
        (401, false, r#"{"error":"bad key"}"#),
        (200, false, r#"{"whole":true}"#),
        (500, true, "data: oops\n\n"),
    ] {
        let transport = Streams::new(status, event_stream, body);
        let response = send_streamed(streaming_app(&[]), &transport, &streamed_request(&[], ""))
            .expect("sent");
        assert_eq!(
            (response.status, response.body.as_slice()),
            (status, body.as_bytes())
        );
    }
}

#[test]
fn a_stream_the_node_cannot_read_fails_as_a_bad_stream_or_too_large() {
    for (body, kind) in [
        (
            format!("data: {}", "x".repeat(MAX_STREAM_EVENT)).into_bytes(),
            "bad stream",
        ),
        (b"data: \xff\n\n".to_vec(), "bad stream"),
        (
            "data: {}\n\n"
                .repeat(MAX_RESPONSE_BODY / 10 + 1)
                .into_bytes(),
            "too large",
        ),
    ] {
        let transport = Streams::new(200, true, body);
        let reason = send_streamed(streaming_app(&[]), &transport, &streamed_request(&[], ""))
            .expect_err("failed");
        assert_eq!(
            reason,
            format!("the request to api.example.com failed: {kind}")
        );
    }
}

#[test]
fn the_stream_header_takes_one_value() {
    let transport = Streams::new(200, true, text_events(&["a"]));
    let mut request = streamed_request(&[], "");
    request.headers[0].1 = "chunks".to_owned();
    let reason = send_streamed(streaming_app(&[]), &transport, &request).expect_err("refused");
    assert!(reason.contains(STREAM_SSE), "{reason}");
    assert!(transport.sent.lock().unwrap().is_empty());
}

/// The text a run's sink was handed, piece by piece.
#[derive(Debug, Default)]
struct Texts(Mutex<Vec<String>>);

impl TextSink for Texts {
    fn text(&self, text: &str) {
        self.0.lock().unwrap().push(text.to_owned());
    }
}

#[test]
fn a_runs_sink_gets_the_streamed_text_redacted_with_the_secret_split_at_every_offset() {
    let app = || streaming_app(&[("KEY", stream_binding("authorization", Some("/t")))]);
    for split in 1..STREAM_KEY.len() {
        let (a, b) = STREAM_KEY.split_at(split);
        let events = text_events(&["key: ", a]) + &text_events(&[b, " ok"]);
        let texts = Arc::new(Texts::default());
        let _sent = send_streamed_to(
            app(),
            &Streams::new(200, true, events),
            &streamed_request(&[], ""),
            Some(texts.clone()),
        )
        .expect("sent");
        let pieces = texts.0.lock().unwrap();
        // Joined, the pieces are the redacted text: none holds any of the key.
        assert_eq!(pieces.concat(), "key: [redacted] ok", "split at {split}");
        assert!(pieces.iter().all(|p| !p.is_empty()), "{pieces:?}");
    }
}

#[test]
fn a_runs_sink_gets_nothing_from_an_answer_that_is_not_a_stream() {
    let app = || streaming_app(&[("KEY", stream_binding("authorization", Some("/t")))]);
    for (status, event_stream) in [(401, true), (200, false)] {
        let texts = Arc::new(Texts::default());
        let _sent = send_streamed_to(
            app(),
            &Streams::new(status, event_stream, text_events(&["hidden"])),
            &streamed_request(&[], ""),
            Some(texts.clone()),
        )
        .expect("sent");
        assert!(
            texts.0.lock().unwrap().is_empty(),
            "{status} {event_stream}"
        );
    }
}

/// A ceiling of `limit` requests, counting what it is told was sent.
#[derive(Default)]
struct Ceiling {
    limit: u64,
    sent: std::sync::atomic::AtomicU64,
}

impl SecretMeter for Ceiling {
    fn admit(&self) -> Result<(), String> {
        if self.sent.load(Ordering::Relaxed) >= self.limit {
            return Err(format!("{} requests a month for the instance", self.limit));
        }
        Ok(())
    }

    fn sent(&self) {
        let _before = self.sent.fetch_add(1, Ordering::Relaxed);
    }
}

/// The cluster operator's secret with a ceiling goes out until the ceiling is reached, each
/// request it went out with counted once sent; then the next is refused
/// `SecretLimitReached`, naming the limit and never the value, nothing reaches the
/// transport, and no other value (this node's) takes its place. An instance's own value is
/// not the operator's, and its ceiling does not hold it back.
#[test]
fn a_cluster_operators_secret_past_its_ceiling_is_not_attached_and_nothing_is_sent() {
    let fake = Arc::new(Fake::default());
    let ceiling = Arc::new(Ceiling {
        limit: 2,
        ..Ceiling::default()
    });
    let metered = AppIdentity {
        operator: BTreeMap::from([(
            "TURNSTILE_SECRET".to_owned(),
            Secret {
                value: Zeroizing::new("clusters".to_owned()),
                hosts: vec![HOST.to_owned()],
                meter: Some(SecretMeterRef(ceiling.clone())),
            },
        )]),
        ..forms()
    };
    let run = |app: AppIdentity| {
        service(&fake)
            .for_run(
                app,
                vec![VERIFY.to_owned()],
                Some(approving(&declared())),
                "ctx".to_owned(),
            )
            .unwrap()
    };
    let send = |run: &Arc<dyn OutboundHost>| run.send(&borsh::to_vec(&post(VERIFY, "")).unwrap());
    let limited = run(metered.clone());
    for _ in 0..2 {
        let _ok = send(&limited).unwrap();
    }
    assert_eq!(ceiling.sent.load(Ordering::Relaxed), 2);
    let refused = send(&limited).unwrap_err();
    assert!(refused.starts_with(SECRET_LIMIT_REACHED), "{refused}");
    assert!(refused.contains("2 requests a month"), "{refused}");
    assert!(!refused.contains("clusters"), "{refused}");
    assert_eq!(
        calimero_primitives::outbound::OutboundRefusal::of(&refused),
        Some(calimero_primitives::outbound::OutboundRefusal::SecretLimitReached)
    );
    {
        let sent = fake.0.lock().unwrap();
        assert_eq!(
            sent.len(),
            2,
            "the refused request never reached the transport"
        );
        assert!(sent.iter().all(|s| s.1 == b"secret=clusters"));
    }
    assert_eq!(
        ceiling.sent.load(Ordering::Relaxed),
        2,
        "a refusal counts nothing"
    );

    let own = AppIdentity {
        own: OwnSecrets(BTreeMap::from([(
            "TURNSTILE_SECRET".to_owned(),
            Zeroizing::new("owners-own".to_owned()),
        )])),
        ..metered
    };
    let _ok = send(&run(own)).unwrap();
    assert_eq!(fake.0.lock().unwrap()[2].1, b"secret=owners-own");
    assert_eq!(ceiling.sent.load(Ordering::Relaxed), 2);
}
