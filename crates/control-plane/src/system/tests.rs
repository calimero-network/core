use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

// What the helpers here use, and what the modules below reach through `use super::*`. They
// also name items of `system` as `super::X`, as they did in this file: each such X is
// imported here too, so those paths resolve unchanged.
use super::{
    account_args, all_apps_args, api_key_args, app_invite_args, authorize,
    default_capabilities_args, delegation_args, delete_team_args, deployment_id, err,
    import_holder_args, invite_args, link_app_args, move_app_args, normalize_addr, output,
    public_link_args, refound, remove_team_members_args, scope_apps_args, shard, sign_in_args,
    team_members_args, tenant_marks_lag, tenant_sync, ApiKeyRecord, Authority, BackupHolder,
    BundleRecord, BundleSource, Deployer, Deployers, Deployment, Deployments, Governance,
    HolderSlice, ImportedApp, OrgQuotas, OrgRole, OrgSettings, PackageRef, PackageVersion,
    PublisherBinding, Quotas, RefreshGrant, Rejection, RejectionKind, ReleaseScope, ReleaseUse,
    RunSlot, ScopeApp, SystemCmd, SystemMachine, SystemState, TeamRow, Transferred, Visibility,
    ACCOUNT_RECOVERY_PENDING, ALREADY_HERE, APPROVAL_PENDING, APP_INVITE_GONE, AUTO_UPDATE,
    AUTO_UPDATE_REFUSED, BAD_BACKUP_KEY, BAD_UPGRADE_POLICY, CANNOT_GRANT_UNHELD,
    DELETED_ORG_HOLD_SECS, DELETE_TEAM_NEEDS_CONSENT, GUESTS_NOT_ALLOWED, HOLD_NOT_OVER,
    INVITE_CREATOR_LACKS, INVITE_GONE, LINEAGE_OLDER_RELEASE, MAX_DEPLOYMENTS_PER_OWNER,
    MAX_ORG_NAME_CHARS, MAX_ROTATED_PER_SESSION, MAX_SECRETS_PER_DEPLOYMENT, MAX_TEAM_BATCH,
    MOVE_NEEDS_APP_TEAM, MOVE_OWNER_NOT_IN_TARGET, MOVE_RELEASES_DISJOINT, NOT_AN_ORG_MEMBER,
    NOT_AN_UPGRADE_APPROVER, NOT_A_DEPLOYER, NOT_BACKUP_HOLDER, NOT_HANDING_OVER, NOT_IN_RUN,
    NO_ACCOUNT_RECOVERY_PENDING, NO_DEPLOYMENT_SECRET, NO_RECOVERY_KEY, NO_RECOVERY_PENDING,
    NO_RESTORE_POINT, NO_TRANSFER, OFFERS_NOT_USABLE, ONE_APPROVAL, ONLY_ADMINS_ALL_APPS,
    ONLY_ADMINS_MOVE_IN, ONLY_ADMINS_RENAME, ONLY_MANAGERS_MOVE, OPERATOR, OUTSIDE_DEPLOYMENT,
    OUTSIDE_LINEAGE, OWNER_ONLY_RECOVERY, PUBLIC_LINKS_OFF, PUBLIC_LINK_GONE, QUOTA_PREFIX,
    RECOVERY_KEY_REQUIRED, RECOVERY_NOT_READY, RECOVERY_PENDING, RESTORE_POINT_REQUIRED,
    RUN_MOVED_APP, RUN_OLDER_RELEASE, RUN_UNDONE, SECOND_APPROVAL_REQUIRED, SHIPS_IN_OTHER_PACKAGE,
    TEAM_NOT_SEEN, TRANSFER_LAPSED, TRANSFER_PENDING, TRANSFER_STALE, TRANSFER_TTL_SECS,
    UNDECLARED_SECRET, UNDO_NOT_AS_NAMED, UNDO_RELEASE_GONE, UNDO_STALE, UNDO_WINDOW_PASSED,
    UNIT_MEMBER, UNKNOWN_CAPABILITIES, UNKNOWN_RECOVERY_CODE, UPGRADED_GROUP_GONE,
    UPGRADE_CLASS_MISMATCH,
};
use crate::types::{Access, AppRecord, Audience, RefreshRecord, Team, TeamJoin};

// One module per `system::Area` the tests exercise, beside `refusals` (each area's
// refusal wording and codes) and `shared` (rules no one area owns).
mod accounts;
mod approvals;
mod apps;
mod compute;
mod deployments;
mod differences;
mod fleet;
mod joint;
mod orgs;
mod packages;
mod recovery;
mod refusals;
mod shared;
mod sign_up;
mod updates;
mod waits;

fn account(id: &str) -> SystemCmd {
    SystemCmd::CreateAccount {
        at: 0,
        account: serde_json::from_value(
            json!({ "accountId": id, "name": id, "createdAt": 0, "passkeys": [] }),
        )
        .unwrap(),
        invite: None,
        refresh: None,
        consent: serde_json::Value::Null,
    }
}

/// `owner`'s own organization in these tests ([`own_org`]).
pub(super) fn p(owner: &str) -> String {
    format!("p-{owner}")
}

/// Gives `owner` an organization of its own, [`p`]`(owner)`, that it alone owns, as
/// the fixtures' accounts have: an ordinary organization, which a sign-up does not make.
pub(super) fn own_org(m: &mut SystemMachine, owner: &str) {
    let mut o = org(&[(owner, "owner")], &[], &["1.0.0"]);
    o.org_id = p(owner);
    let _prev = m.state.orgs.records.insert(p(owner), o);
}

fn genesis(governance: Governance) -> SystemCmd {
    SystemCmd::Genesis {
        governance,
        release: Some("2.0.0".into()),
        operator_key: None,
        nodes: Vec::new(),
    }
}

pub(super) fn all(who: Authority) -> Governance {
    Governance {
        releases: who,
        app_upgrades: who,
        outbound: who,
        ..Governance::default()
    }
}

fn register(m: &mut SystemMachine, id: u64, role: &str) {
    let node =
        serde_json::from_value(json!({ "id": id, "addr": format!("http://n{id}"), "role": role }))
            .unwrap();
    m.run_authorized(SystemCmd::RegisterNode {
        node,
        proof: serde_json::Value::Null,
    })
    .unwrap();
}

/// An account `id` holding the passkey `pk`.
pub(super) fn account_with(
    id: &str,
    pk: &mut calimero_identity::testing::SoftAuthenticator,
) -> SystemCmd {
    let rp = calimero_identity::RelyingParty {
        id: "localhost".into(),
        origins: vec!["http://localhost:3000".into()],
        require_uv: false,
    };
    let challenge = calimero_identity::random::<32>();
    let credential =
        calimero_identity::verify_registration(&rp, &challenge, &pk.register(&challenge)).unwrap();
    let account: crate::types::Account = serde_json::from_value(json!({
        "accountId": id, "name": id, "createdAt": 0,
        "passkeys": [credential],
    }))
    .unwrap();
    let args = super::account_args(&account, None);
    SystemCmd::CreateAccount {
        at: 0,
        consent: consent(pk, &format!("account:{id}"), "__create_account", &args),
        account,
        invite: None,
        refresh: None,
    }
}

pub(super) fn consent(
    pk: &mut calimero_identity::testing::SoftAuthenticator,
    subject: &str,
    method: &str,
    args: &serde_json::Value,
) -> serde_json::Value {
    let statement = crate::proof::Statement::new(subject, method, args);
    let challenge = statement.challenge().unwrap();
    serde_json::to_value(crate::proof::Consent {
        statement,
        assertion: pk.assert(&challenge),
        at: 0,
    })
    .unwrap()
}

fn approve_with(actor: &str, version: &str, consent: serde_json::Value) -> SystemCmd {
    SystemCmd::SetReleaseApproval {
        scope: ReleaseScope::Org { org: p(actor) },
        version: version.into(),
        approved: true,
        actor: actor.into(),
        consent,
        standing: None,
    }
}

/// A cluster with alice and bob, each with a passkey.
fn two_accounts() -> (
    SystemMachine,
    calimero_identity::testing::SoftAuthenticator,
    calimero_identity::testing::SoftAuthenticator,
) {
    let mut m = SystemMachine::default();
    let _ok = m.run(genesis(all(Authority::Owner))).unwrap();
    let mut alice =
        calimero_identity::testing::SoftAuthenticator::new("localhost", "http://localhost:3000");
    let mut bob =
        calimero_identity::testing::SoftAuthenticator::new("localhost", "http://localhost:3000");
    let _ok = m.run(account_with("alice", &mut alice)).unwrap();
    let _ok = m.run(account_with("bob", &mut bob)).unwrap();
    own_org(&mut m, "alice");
    own_org(&mut m, "bob");
    (m, alice, bob)
}

type Soft = calimero_identity::testing::SoftAuthenticator;

/// The operator's signing key in these tests, and what genesis records.
pub(super) fn operator_signer() -> (ed25519_dalek::SigningKey, crate::proof::OperatorKey) {
    let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let public = crate::proof::OperatorKey {
        key: hex::encode(key.verifying_key().to_bytes()),
        cluster: "test".into(),
    };
    (key, public)
}

const TAKEN: u64 = 1_800_000_000; // when the operator's statements here are taken
const DAY: u64 = crate::proof::OPERATOR_STATEMENT_SECS;

/// The operator's signature over `method` on `subject` with `args`.
pub(super) fn signed(subject: &str, method: &str, args: &serde_json::Value) -> serde_json::Value {
    signed_until((subject, method, args), TAKEN + DAY, TAKEN)
}

/// [`signed`] with a statement that expires at `expires_at`, taken at `at`.
fn signed_until(
    (subject, method, args): (&str, &str, &serde_json::Value),
    expires_at: u64,
    at: u64,
) -> serde_json::Value {
    let statement = crate::proof::Statement::for_operator(subject, method, args, expires_at);
    sign_statement(statement, at)
}

fn sign_statement(statement: crate::proof::Statement, at: u64) -> serde_json::Value {
    use ed25519_dalek::Signer;
    let (key, public) = operator_signer();
    let signature = key.sign(&statement.operator_message(&public.cluster));
    serde_json::to_value(crate::proof::OperatorProof {
        statement,
        signature: hex::encode(signature.to_bytes()),
        at,
    })
    .unwrap()
}

/// Once statements expire, a signature over a nonce of any other form is refused.
#[test]
fn an_operator_nonce_is_base64url_of_the_length_that_names_its_expiry() {
    use crate::proof::{verify_operator, Statement};
    let (_, public) = operator_signer();
    let verify = |nonce: &str, expires| {
        let statement = Statement {
            nonce: nonce.into(),
            ..Statement::new("app", "__purge", &json!({}))
        };
        let proof = sign_statement(statement, 0);
        verify_operator(&proof, Some(&public), expires).map(|(p, _)| p.statement.expires_at())
    };
    let b64 = |n: usize| calimero_identity::b64url(&vec![7; n]);
    let expiry = u64::from_be_bytes([7; 8]);
    assert_eq!(verify(&b64(24), true).unwrap(), Ok(expiry));
    let padded = format!("{}=", b64(24));
    let standard = "+".repeat(32);
    let bad = [b64(16), b64(23), b64(25), padded, standard, String::new()];
    for nonce in bad {
        let _said = verify(&nonce, true).expect_err(&nonce);
        assert!(verify(&nonce, false).is_ok(), "{nonce} below the version");
    }
}

/// Moves `m` to the cluster version that brings `feature`.
fn bring(m: &mut SystemMachine, feature: super::cluster_version::Feature) {
    *m.state.cluster_version = Some(feature.since().into());
}

/// A cluster with the operator's key, alice (owner of `org`), bob (a
/// member) and carol (outside it), each with a passkey, a restricted team
/// `t`, and an app on nodes 1-3.
fn proven_cluster() -> (SystemMachine, Soft, Soft, Soft) {
    let mut m = SystemMachine::default();
    let _ok = m
        .run(SystemCmd::Genesis {
            governance: all(Authority::Owner),
            release: Some("2.0.0".into()),
            operator_key: Some(operator_signer().1),
            nodes: [1, 2, 3, 4]
                .map(|id| crate::types::NodeRecord {
                    id,
                    addr: format!("http://n{id}/"),
                    zone: String::new(),
                    role: crate::types::NodeRole::Replica,
                    pool: String::new(),
                    slots: 0,
                })
                .to_vec(),
        })
        .unwrap();
    let mut pks = Vec::new();
    for who in ["alice", "bob", "carol"] {
        let mut pk = Soft::new("localhost", "http://localhost:3000");
        let _ok = m.run(account_with(who, &mut pk)).unwrap();
        own_org(&mut m, who);
        pks.push(pk);
    }
    let _prev = m.state.orgs.records.insert(
        "org".into(),
        serde_json::from_value(json!({
            "orgId": "org", "name": "Docs",
            "members": { "alice": "owner", "bob": "member" },
            "teams": { "t": { "teamId": "t", "name": "T", "join": "invite", "members": {} } }
        }))
        .unwrap(),
    );
    let _prev = m.state.apps.records.insert(
        "app".into(),
        serde_json::from_value(json!({
            "appId": "app", "name": "app", "group": 2, "bundle": "b1",
            "owner": "alice", "org": p("alice"), "replicas": [1, 2, 3], "createdAt": 0
        }))
        .unwrap(),
    );
    let carol = pks.pop().unwrap();
    let bob = pks.pop().unwrap();
    let alice = pks.pop().unwrap();
    (m, alice, bob, carol)
}

/// `cmd` applies only with `pk`'s consent over exactly `args`, and once:
/// refused without one, with one over `other`, and on replay.
fn needs_consent(
    m: &mut SystemMachine,
    pk: &mut Soft,
    (subject, method): (&str, &str),
    args: &serde_json::Value,
    other: &serde_json::Value,
    cmd: impl Fn(serde_json::Value) -> SystemCmd,
) {
    assert!(
        m.run(cmd(serde_json::Value::Null)).is_err(),
        "{method}: none"
    );
    let wrong = consent(pk, subject, method, other);
    assert!(m.run(cmd(wrong)).is_err(), "{method}: other args");
    let real = consent(pk, subject, method, args);
    if let Err(e) = m.run(cmd(real.clone())) {
        panic!("{method}: {e}");
    }
    assert_eq!(
        m.run(cmd(real)).unwrap_err(),
        "that consent was used already",
        "{method}: replay"
    );
}

/// As [`needs_consent`], for the operator's signature.
fn needs_signature(
    m: &mut SystemMachine,
    (subject, method): (&str, &str),
    args: &serde_json::Value,
    other: &serde_json::Value,
    cmd: impl Fn(serde_json::Value) -> SystemCmd,
) {
    assert!(
        m.run(cmd(serde_json::Value::Null)).is_err(),
        "{method}: none"
    );
    assert!(
        m.run(cmd(signed(subject, method, other))).is_err(),
        "{method}: other args"
    );
    let mut forged = signed(subject, method, args);
    forged["signature"] = json!(hex::encode([0_u8; 64]));
    assert!(m.run(cmd(forged)).is_err(), "{method}: not the operator's");
    let real = signed(subject, method, args);
    if let Err(e) = m.run(cmd(real.clone())) {
        panic!("{method}: {e}");
    }
    assert_eq!(
        m.run(cmd(real)).unwrap_err(),
        "that consent was used already",
        "{method}: replay"
    );
}

/// A refresh token for `account`'s `passkey`, as the API makes one: the
/// token, its hash, and its record.
fn refresh_token(
    account: &str,
    passkey: &str,
    session: &str,
) -> (String, String, crate::types::RefreshRecord) {
    let token = format!(
        "rt_{}",
        calimero_identity::b64url(&calimero_identity::random::<32>())
    );
    let hash = calimero_identity::b64url(&calimero_identity::sha256(token.as_bytes()));
    let record = crate::types::RefreshRecord {
        account: account.into(),
        session: session.into(),
        expires_at: 99,
        passkey: Some(passkey.into()),
        app: None,
        origin: None,
        registration: String::new(),
        key: crate::proof::refresh_key(&token),
        opened_at: 0,
        holder: None,
        opens: Default::default(),
    };
    (token, hash, record)
}

/// An invite of `org` kept under `token`'s key: `role`, `teams`, `uses`,
/// made by alice, its owner.
fn keep_invite(m: &mut SystemMachine, token: &str, role: &str, teams: &[&str], uses: u32) {
    let invite: crate::types::Invite = serde_json::from_value(json!({
        "org": "org", "role": role, "teams": teams, "expiresAt": 100, "usesLeft": uses,
        "createdBy": "alice",
    }))
    .unwrap();
    let _prev = m
        .state
        .orgs
        .invites
        .insert(crate::proof::invite_key(token), invite);
}

fn delete_app(app: &str, actor: &str) -> SystemCmd {
    SystemCmd::DeleteApp {
        app_id: app.into(),
        actor: actor.into(),
        members: Vec::new(),
    }
}

/// `proven_cluster` with a package `p` (bundle `b1`), carol a guest of
/// `org`, the app team `pt` of `p` there (closed) with bob and carol in
/// it, an app `oa` of `p` that bob owns on it, and a second organization
/// `new` that alice owns, holding an open app team of another package
/// (so it is standalone).
fn moving() -> (SystemMachine, Soft, Soft) {
    let (mut m, alice, bob, _carol) = proven_cluster();
    let s = &mut m.state;
    let _prev = s.packages.records.insert(
        "p".into(),
        serde_json::from_value(json!({
            "name": "p", "signerId": "did:key:zp", "owner": "alice",
            "versions": { "1.0.0": {
                "version": "1.0.0", "mpk": "00", "mpkSize": 1, "source": "upload",
                "services": { "": "b1" }, "metadata": { "name": "Pad" },
                "installedBy": "alice", "installedAt": 0
            } }
        }))
        .unwrap(),
    );
    let _prev = s.packages.bundles.insert(
        "b1".into(),
        serde_json::from_value(json!({
            "hash": "b1", "size": 1, "uploadedBy": "alice",
            "package": { "package": "p", "version": "1.0.0" }
        }))
        .unwrap(),
    );
    let o = s.orgs.records.get_mut("org").unwrap();
    let _prev = o.members.insert("carol".into(), OrgRole::Guest);
    let _prev = o.teams.insert(
        "pt".into(),
        serde_json::from_value(json!({
            "teamId": "pt", "name": "Pad", "join": "invite",
            "members": { "bob": false, "carol": false },
            "metadata": { "app": { "package": "p", "name": "Pad" } }
        }))
        .unwrap(),
    );
    let _prev = s.orgs.records.insert(
        "new".into(),
        serde_json::from_value(json!({
            "orgId": "new", "name": "New", "members": { "alice": "owner" },
            "teams": { "qt": {
                "teamId": "qt", "name": "Q", "join": "everyone", "members": {},
                "metadata": { "app": { "package": "q", "name": "Q" } }
            } }
        }))
        .unwrap(),
    );
    let _prev = s.apps.records.insert(
        "oa".into(),
        serde_json::from_value(json!({
            "appId": "oa", "name": "oa", "group": 5, "bundle": "b1", "owner": "bob",
            "org": "org", "grants": [{ "kind": "team", "team": "pt" }],
            "replicas": [1, 2, 3], "createdAt": 0
        }))
        .unwrap(),
    );
    (m, alice, bob)
}

/// The operator's secret `API_KEY` (`op-key`, package `p`, the development signer, host
/// `api.example.com`), granted to `grants`, put straight into `m`'s state.
fn grant_operator(m: &mut SystemMachine, grants: &[super::Grantee]) {
    let _prev = m.state.deployments.operator_secrets.insert(
        "API_KEY".into(),
        super::OperatorSecret {
            value: crate::secrets::SecretValue("op-key".into()),
            fingerprint: String::new(),
            set_at: 0,
            packages: ["p".to_owned()].into(),
            signers: [calimero_bundle::DEV_SIGNER_ID.to_owned()].into(),
            hosts: ["api.example.com".to_owned()].into(),
            grants: grants.iter().cloned().collect(),
            limits: super::SecretLimits::default(),
        },
    );
}

fn move_app(app: &str, to: &str, actor: &str, bring: bool, consent: Value) -> SystemCmd {
    SystemCmd::MoveApp {
        app_id: app.into(),
        to_org: to.into(),
        actor: actor.into(),
        consent,
        bring_members: bring,
        nonce: "n".into(),
        app: None,
        source: None,
        accounts: Vec::new(),
        payer: None,
        waits: false,
    }
}

/// An organization of `who` (account -> role), each holding `caps`
/// organization-wide, with `releases` approved.
fn org(members: &[(&str, &str)], caps: &[(&str, u32)], releases: &[&str]) -> crate::types::Org {
    let members: serde_json::Map<String, serde_json::Value> = members
        .iter()
        .map(|(a, r)| ((*a).to_owned(), json!(r)))
        .collect();
    let caps: serde_json::Map<String, serde_json::Value> = caps
        .iter()
        .map(|(a, c)| ((*a).to_owned(), json!(c)))
        .collect();
    serde_json::from_value(json!({
        "orgId": "org", "name": "Docs", "members": members, "capabilities": caps,
        "approvedReleases": releases, "teams": {}
    }))
    .unwrap()
}

fn approve(org: &str, version: &str, actor: &str) -> SystemCmd {
    SystemCmd::SetReleaseApproval {
        scope: ReleaseScope::Org { org: org.into() },
        version: version.into(),
        approved: true,
        actor: actor.into(),
        consent: serde_json::Value::Null,
        standing: None,
    }
}

/// A package signing key, its `did:key`, and a claim of it for `org`.
fn publisher_key(seed: u8) -> (ed25519_dalek::SigningKey, String) {
    let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    let did = calimero_bundle::derive_signer_id_did_key(&key.verifying_key().to_bytes());
    (key, did)
}

/// The binding of `signer` to `org`, signed by `key` for `as_org` at
/// `generation`, proposed by `actor`.
fn bind(
    key: &ed25519_dalek::SigningKey,
    signer: &str,
    orgs: (&str, &str),
    generation: u64,
    actor: &str,
) -> SystemCmd {
    bind_on("test", key, signer, orgs, generation, actor)
}

/// [`bind`], signed for (and naming) the cluster `cluster`.
fn bind_on(
    cluster: &str,
    key: &ed25519_dalek::SigningKey,
    signer: &str,
    (org, as_org): (&str, &str),
    generation: u64,
    actor: &str,
) -> SystemCmd {
    use ed25519_dalek::Signer as _;
    let message = super::publisher_binding_message(cluster, as_org, signer, generation);
    SystemCmd::BindPublisher {
        signer_id: signer.into(),
        org: org.into(),
        cluster: cluster.into(),
        proof: super::PublisherProof {
            public_key: calimero_identity::b64url(&key.verifying_key().to_bytes()),
            signature: calimero_identity::b64url(&key.sign(&message).to_bytes()),
        },
        actor: actor.into(),
        consent: serde_json::Value::Null,
        standing: None,
    }
}

/// A cluster with a publisher org `pub` (pam owner, bob member), a
/// customer org `cust` (cora owner), the package `p` signed by `signer`
/// (release 1.0.0 ships `b1`, `upgrades` as given), a raw bundle `raw`,
/// and the customer's instances `inst` (of `p`) and `rawapp`.
fn publishing(signer: &str, upgrades: &str) -> SystemMachine {
    let mut m = SystemMachine::every_shard("test");
    let _ok = m.run_unproven(genesis(all(Authority::Owner))).unwrap();
    for who in ["pam", "bob", "cora", "dan"] {
        let _ok = m.run_unproven(account(who)).unwrap();
        own_org(&mut m, who);
    }
    let mut o = org(&[("pam", "owner"), ("bob", "member")], &[], &["2.0.0"]);
    o.org_id = "pub".into();
    let _prev = m.state.orgs.records.insert("pub".into(), o);
    let mut o = org(
        &[("cora", "owner"), ("dan", "member")],
        &[],
        &["2.0.0", "1.9.0"],
    );
    o.org_id = "cust".into();
    let _prev = m.state.orgs.records.insert("cust".into(), o);
    for (hash, package) in [
        ("b1", json!({ "package": "p", "version": "1.0.0" })),
        ("b2", json!({ "package": "p", "version": "1.1.0" })),
        ("raw", json!(null)),
    ] {
        let _prev = m.state.packages.bundles.insert(
            hash.into(),
            serde_json::from_value(json!({
                "hash": hash, "size": 1, "uploadedBy": "cora", "package": package
            }))
            .unwrap(),
        );
    }
    let _prev = m.state.packages.records.insert(
        "p".into(),
        serde_json::from_value(json!({
            "name": "p", "signerId": signer, "owner": "pam",
            "versions": {
                "1.0.0": {
                    "version": "1.0.0", "mpk": "00", "mpkSize": 1, "source": "upload",
                    "services": { "": "b1" }, "installedBy": "pam", "installedAt": 0,
                    "upgrades": upgrades, "visibility": "public"
                },
                "1.1.0": {
                    "version": "1.1.0", "mpk": "01", "mpkSize": 1, "source": "upload",
                    "services": { "": "b2" }, "installedBy": "pam", "installedAt": 0,
                    "upgrades": upgrades, "visibility": "public"
                }
            }
        }))
        .unwrap(),
    );
    for (id, bundle) in [("inst", "b1"), ("rawapp", "raw")] {
        let _prev = m.state.apps.records.insert(
            id.into(),
            serde_json::from_value(json!({
                "appId": id, "name": id, "group": 2, "bundle": bundle, "owner": "cora",
                "org": "cust", "grants": [{ "kind": "org" }], "replicas": [1], "createdAt": 0
            }))
            .unwrap(),
        );
    }
    m
}

/// An upgrade of `app` to `bundle` of `release` (`package@version`) by `actor`.
fn upgrade_to(app: &str, actor: &str, bundle: &str, release: Option<(&str, &str)>) -> SystemCmd {
    SystemCmd::UpgradeApp {
        compute_bundle: None,
        app_id: app.into(),
        bundle: bundle.into(),
        by_operator: false,
        actor: actor.into(),
        at: 10,
        run: None,
        consent: serde_json::Value::Null,
        release: release.map(|(package, version)| PackageRef {
            package: package.into(),
            version: version.into(),
            service: None,
            compute: false,
        }),
        class: None,
        auto: false,
        restore_point: None,
        group: None,
    }
}

/// The customer's instance `app` of `cust`, running `bundle` as
/// `release`, created at 0.
fn instance_of(m: &mut SystemMachine, app: &str, bundle: &str, release: Value) {
    let _prev = m.state.apps.records.insert(
        app.into(),
        serde_json::from_value(json!({
            "appId": app, "name": app, "group": 3, "bundle": bundle, "owner": "cora",
            "org": "cust", "grants": [{ "kind": "org" }], "replicas": [1], "createdAt": 0,
            "release": release
        }))
        .unwrap(),
    );
}

/// A release of package `p` (`version`, its WASM `b-<version>`)
/// installed by `by` at `at`.
fn install_at(by: &str, version: &str, at: u64) -> SystemCmd {
    SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: serde_json::from_value(json!({
            "version": version, "mpk": version, "mpkSize": 1, "source": "upload",
            "services": { "": format!("b-{version}") }, "installedBy": by, "installedAt": at
        }))
        .unwrap(),
    }
}

fn raw_bundle(actor: &str, hash: &str, at: u64) -> SystemCmd {
    SystemCmd::PutBundle {
        hash: hash.into(),
        size: 1,
        actor: actor.into(),
        at,
    }
}

fn grant(deployer: super::Deployer, until: Option<u64>, actor: &str) -> SystemCmd {
    SystemCmd::GrantDeployer {
        deployer,
        until,
        at: 1,
        actor: actor.into(),
        proof: None,
        consent: None,
        standings: Vec::new(),
    }
}

/// A cluster deployed with `deployments`, alice, bob and carol, and
/// organization `org` where bob is a plain member and carol holds
/// `MANAGE_PACKAGE` organization-wide.
fn deploying(deployments: super::Deployments) -> SystemMachine {
    deploying_as(deployments, None)
}

/// [`deploying`], alice holding `passkey` when it is given.
fn deploying_as(deployments: super::Deployments, mut passkey: Option<&mut Soft>) -> SystemMachine {
    let mut m = SystemMachine::default();
    let _ok = m
        .run_unproven(genesis(Governance {
            deployments,
            ..Governance::default()
        }))
        .unwrap();
    for who in ["alice", "bob", "carol"] {
        let created = match passkey.as_deref_mut() {
            Some(pk) if who == "alice" => account_with(who, pk),
            _ => account(who),
        };
        let _ok = m.run_unproven(created).unwrap();
        own_org(&mut m, who);
    }
    let o = org(
        &[("alice", "owner"), ("bob", "member"), ("carol", "member")],
        &[("carol", crate::types::caps::MANAGE_PACKAGE)],
        &[],
    );
    let _prev = m.state.orgs.records.insert("org".into(), o);
    m
}

/// `install_at` of a release declaring `lineage: pinned`.
fn install_pinned(by: &str, version: &str) -> SystemCmd {
    let mut cmd = install_at(by, version, 5);
    if let SystemCmd::InstallPackage { release, .. } = &mut cmd {
        release.lineage = calimero_bundle::Lineage::Pinned;
    }
    cmd
}

/// `deploying` with `p@1.0.0..1.2.0` pinning, `q@1.0.0` plain (`b-q`), and `alice`'s
/// instance `kv` on `p@1.1.0` and `plain` on `q@1.0.0`, both in `org`.
fn lineage_fixture() -> SystemMachine {
    lineage_fixture_as(None)
}

/// [`lineage_fixture`], alice holding `passkey` when it is given.
fn lineage_fixture_as(passkey: Option<&mut Soft>) -> SystemMachine {
    let mut m = deploying_as(super::Deployments::Open, passkey);
    for version in ["1.0.0", "1.1.0", "1.2.0"] {
        let _ok = m.run_unproven(install_pinned("alice", version)).unwrap();
    }
    let other = SystemCmd::InstallPackage {
        package: "q".into(),
        signer_id: "did:key:q".into(),
        release: serde_json::from_value(json!({
            "version": "1.0.0", "mpk": "q", "mpkSize": 1, "source": "upload",
            "services": { "": "b-q" }, "installedBy": "alice", "installedAt": 5
        }))
        .unwrap(),
    };
    let _ok = m.run_unproven(other).unwrap();
    for (id, bundle, (package, version)) in [
        ("kv", "b-1.1.0", ("p", "1.1.0")),
        ("plain", "b-q", ("q", "1.0.0")),
    ] {
        let mut create = instance(id, "alice", bundle, None);
        if let SystemCmd::CreateApp { app, .. } = &mut create {
            app.org = "org".into();
            app.release = Some(PackageRef {
                package: package.into(),
                version: version.into(),
                service: None,
                compute: false,
            });
        }
        let _ok = m.run_unproven(create).unwrap();
    }
    m
}

fn undo(app: &str) -> SystemCmd {
    SystemCmd::UndoUpgrade {
        left: std::collections::BTreeMap::new(),
        use_backup_secrets: false,
        app_id: app.into(),
        apps: serde_json::from_value(json!({ app: [] })).unwrap(),
        actor: "alice".into(),
        at: 20,
        consent: Value::Null,
        standing: None,
    }
}

/// The operator's key in tests, and its signature over a statement.
fn operator_signed(subject: &str, method: &str, args: &serde_json::Value) -> serde_json::Value {
    use ed25519_dalek::Signer;
    let statement = crate::proof::Statement::for_operator(subject, method, args, u64::MAX);
    let key = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let signature = key.sign(&statement.operator_message("c"));
    serde_json::to_value(crate::proof::OperatorProof {
        statement,
        signature: hex::encode(signature.to_bytes()),
        at: 0,
    })
    .unwrap()
}

fn create_deployment(id: &str, owner: super::Deployer, actor: &str) -> SystemCmd {
    SystemCmd::CreateDeployment {
        id: id.into(),
        name: id.into(),
        owner,
        actor: actor.into(),
        at: 10,
        consent: serde_json::Value::Null,
        standings: Vec::new(),
    }
}

fn offer_app(deployment: &str, app: &str, version: &str, actor: &str) -> SystemCmd {
    SystemCmd::OfferApp {
        deployment: deployment.into(),
        app: app.into(),
        package: "p".into(),
        version: version.into(),
        actor: actor.into(),
        at: 10,
        consent: serde_json::Value::Null,
        serving: Vec::new(),
        standings: Vec::new(),
    }
}

/// An instance `id` of `owner`'s running `bundle`, from `deployment`.
fn instance(id: &str, owner: &str, bundle: &str, deployment: Option<&str>) -> SystemCmd {
    SystemCmd::CreateApp {
        app: Box::new(
            serde_json::from_value(json!({
                "appId": id, "name": id, "group": 0, "bundle": bundle, "owner": owner, "org": p(owner),
                "replicas": [1], "createdAt": 10, "deployment": deployment,
            }))
            .unwrap(),
        ),
        org: None,
        unit_offer: None,
        join: None,
    }
}

/// `install_at`, the release declaring secret `API_KEY` for `api.example.com`.
fn install_declaring(by: &str, version: &str) -> SystemCmd {
    SystemCmd::InstallPackage {
        package: "p".into(),
        signer_id: "did:key:z".into(),
        release: serde_json::from_value(json!({
            "version": version, "mpk": version, "mpkSize": 1, "source": "upload",
            "services": { "": format!("b-{version}") }, "installedBy": by, "installedAt": 5,
            "outbound": ["https://api.example.com/"],
            "secrets": { "API_KEY": { "host": "api.example.com", "paths": ["/"], "header": "x-api-key" } },
        }))
        .unwrap(),
    }
}

/// `package@version` installed by alice, declaring `secrets` (each bound to an
/// `x-<name>` header of `api.example.com`) and referencing `uses` (the manifest's JSON for them).
fn install_release(package: &str, version: &str, secrets: &[&str], uses: Value) -> SystemCmd {
    let secrets: serde_json::Map<String, Value> = secrets
        .iter()
        .map(|n| {
            (
                (*n).to_owned(),
                json!({ "host": "api.example.com", "paths": ["/"], "header": format!("x-{}", n.to_ascii_lowercase()) }),
            )
        })
        .collect();
    let uses = if uses.is_null() { json!({}) } else { uses };
    SystemCmd::InstallPackage {
        package: package.into(),
        signer_id: "did:key:z".into(),
        release: serde_json::from_value(json!({
            "version": version, "mpk": format!("{package}-{version}"), "mpkSize": 1,
            "source": "upload", "services": { "": format!("b-{package}-{version}") },
            "installedBy": "alice", "installedAt": 5,
            "outbound": ["https://api.example.com/"], "secrets": secrets, "uses": uses,
        }))
        .unwrap(),
    }
}

/// An app of `org` (or of alice's personal organization, `p-alice`) in a
/// machine whose file quota is `quota`.
fn machine_with_apps(quota: u64, apps: &[(&str, Option<&str>)]) -> SystemMachine {
    let mut m = SystemMachine::default();
    m.state.fleet.quotas.max_file_bytes_per_org = quota;
    for (id, org) in apps {
        let org = &Some(org.unwrap_or("p-alice"));
        let app = serde_json::from_value(json!({
            "appId": id, "name": id, "group": 2, "bundle": "b", "owner": "alice",
            "org": org, "replicas": [1], "createdAt": 0
        }))
        .unwrap();
        let _prev = m.state.apps.records.insert((*id).into(), app);
        if let Some(org) = org {
            let _prev = m.state.orgs.records.insert(
                (*org).into(),
                serde_json::from_value(json!({
                    "orgId": org, "name": org, "members": { "alice": "owner" }, "teams": {},
                    "personal": *org == "p-alice",
                }))
                .unwrap(),
            );
        }
    }
    m
}

const NOTES: &str = "https://notes.example.com";

const SEED: [u8; 32] = [9; 32];

fn set_key(key: Option<String>, actor: &str, consent: serde_json::Value) -> SystemCmd {
    SystemCmd::SetRecoveryKey {
        org: "org".into(),
        public_key: key,
        at: 10,
        actor: actor.into(),
        consent,
    }
}

fn start(seed: &[u8; 32], account: &str, nonce: &str, at: u64) -> SystemCmd {
    start_signed_for(seed, account, account, nonce, at)
}

/// A start for `account` carrying a signature the seed made for `signed_for`.
fn start_signed_for(
    seed: &[u8; 32],
    account: &str,
    signed_for: &str,
    nonce: &str,
    at: u64,
) -> SystemCmd {
    SystemCmd::StartRecovery {
        org: "org".into(),
        account: account.into(),
        nonce: nonce.into(),
        signature: calimero_identity::recovery::sign_recovery(seed, "org", signed_for, nonce),
        at,
    }
}

fn public(seed: &[u8; 32]) -> String {
    calimero_identity::recovery::recovery_public(seed)
}

fn refused(m: &mut SystemMachine, cmd: SystemCmd) -> super::Rejection {
    m.run(cmd).unwrap_err()
}

/// The update-classification fixture: `publishing`'s customer `cust` (cora its owner, eve
/// an admin, dan a member) with `inst` on `p@1.0.0`; `p@1.0.1` ships the same WASM and
/// destinations (green), `p@1.1.0` adds a telemetry host (red).
fn classified() -> SystemMachine {
    let (_key, signer) = publisher_key(41);
    let mut m = publishing(&signer, "owner");
    let _ok = m.run_unproven(account("eve")).unwrap();
    if let Some(o) = m.state.orgs.records.get_mut("cust") {
        let _prev = o.members.insert("eve".into(), crate::types::OrgRole::Admin);
    }
    if let Some(p) = m.state.packages.records.get_mut("p") {
        for (version, mpk, bundle, outbound) in [
            ("1.0.0", "00", "b1", json!(["https://ai.example/"])),
            ("1.0.1", "02", "b1", json!(["https://ai.example/"])),
            (
                "1.1.0",
                "01",
                "b2",
                json!(["https://ai.example/", "https://telemetry.example/"]),
            ),
        ] {
            let _prev = p.versions.insert(
                version.into(),
                serde_json::from_value(json!({
                    "version": version, "mpk": mpk, "mpkSize": 1, "source": "upload",
                    "services": { "": bundle }, "installedBy": "pam", "installedAt": 0,
                    "outbound": outbound, "visibility": "public"
                }))
                .unwrap(),
            );
        }
    }
    instance_of(
        &mut m,
        "inst",
        "b1",
        json!({ "package": "p", "version": "1.0.0" }),
    );
    m
}

/// `actor`'s upgrade of `inst` to `version` carrying `class`, at `at`.
fn classified_upgrade(
    actor: &str,
    version: &str,
    class: Option<crate::types::UpgradeClass>,
    at: u64,
) -> SystemCmd {
    let bundle = if version == "1.1.0" { "b2" } else { "b1" };
    let mut cmd = upgrade_to("inst", actor, bundle, Some(("p", version)));
    if let SystemCmd::UpgradeApp {
        class: c, at: when, ..
    } = &mut cmd
    {
        *c = class;
        *when = at;
    }
    cmd
}

fn green() -> crate::types::UpgradeClass {
    crate::types::UpgradeClass {
        class: calimero_bundle::update::Class::Green,
        reasons: Vec::new(),
    }
}

fn red(destinations: &[&str]) -> crate::types::UpgradeClass {
    crate::types::UpgradeClass {
        class: calimero_bundle::update::Class::Red,
        reasons: vec![calimero_bundle::update::Reason::EgressAdded {
            destinations: destinations.iter().map(|d| (*d).to_owned()).collect(),
        }],
    }
}

/// The fixture of updates on their own and undo: `publishing`'s customer `cust` (cora its
/// owner, eve an admin, dan a member) with `inst` on `p@1.0.0` (bundle `b1`), and nodes 1
/// and 2. No release sends data out but `1.1.0`: `1.0.1` (`b3`, installed at 1000) and
/// `1.0.2` (`b3` again) are green, `1.1.0` (`b2`) adds a telemetry host.
fn auto_fixture() -> SystemMachine {
    let (_key, signer) = publisher_key(43);
    let mut m = publishing(&signer, "owner");
    let _ok = m.run_unproven(account("eve")).unwrap();
    if let Some(o) = m.state.orgs.records.get_mut("cust") {
        let _prev = o.members.insert("eve".into(), crate::types::OrgRole::Admin);
    }
    register(&mut m, 1, "replica");
    register(&mut m, 2, "replica");
    let _prev = m.state.packages.bundles.insert(
        "b3".into(),
        serde_json::from_value(json!({
            "hash": "b3", "size": 1, "uploadedBy": "pam",
            "package": { "package": "p", "version": "1.0.1" }
        }))
        .unwrap(),
    );

    if let Some(p) = m.state.packages.records.get_mut("p") {
        for (version, mpk, bundle, at, outbound) in [
            ("1.0.0", "00", "b1", 0, json!([])),
            ("1.0.1", "02", "b3", 1000, json!([])),
            ("1.0.2", "03", "b3", 1000, json!([])),
            (
                "1.1.0",
                "01",
                "b2",
                1000,
                json!(["https://telemetry.example/"]),
            ),
        ] {
            let _prev = p.versions.insert(
                version.into(),
                serde_json::from_value(json!({
                    "version": version, "mpk": mpk, "mpkSize": 1, "source": "upload",
                    "services": { "": bundle }, "installedBy": "pam", "installedAt": at,
                    "outbound": outbound, "visibility": "public"
                }))
                .unwrap(),
            );
        }
    }
    instance_of(
        &mut m,
        "inst",
        "b1",
        json!({ "package": "p", "version": "1.0.0" }),
    );
    m
}

/// The restore point node `node` took of group 3 at index `index`.
fn taken_on(node: u64, index: u64) -> crate::types::TakenRestorePoint {
    crate::types::TakenRestorePoint {
        file: Some(crate::types::RestorePointFile {
            node,
            group: 3,
            source: crate::types::RestoreSource {
                name: format!("{index}.3.s.snap"),
                sha256: "ab".repeat(32),
                index,
            },
        }),
    }
}

/// `inst`'s update to `version` (its bundle) applying on its own at `at`.
fn auto_upgrade(
    version: &str,
    bundle: &str,
    class: Option<crate::types::UpgradeClass>,
    at: u64,
    taken: Option<crate::types::TakenRestorePoint>,
) -> SystemCmd {
    let mut cmd = upgrade_to("inst", super::AUTO_UPDATE, bundle, Some(("p", version)));
    if let SystemCmd::UpgradeApp {
        class: c,
        at: when,
        auto,
        restore_point,
        ..
    } = &mut cmd
    {
        *c = class;
        *when = at;
        *auto = true;
        *restore_point = taken;
    }
    cmd
}

/// The policy `cust` sets for every app: green updates of apps that send no data out
/// apply on their own after `hold` hours.
fn automatic(m: &mut SystemMachine, hold: u32) {
    let _ok = m
        .run_unproven(SystemCmd::SetUpgradePolicy {
            org: "cust".into(),
            app: None,
            policy: Some(crate::types::UpgradePolicy {
                auto_apply: crate::types::AutoApply::NoDestinations,
                hold_hours: hold,
                second_approver: false,
            }),
            actor: "eve".into(),
            consent: Value::Null,
            standing: None,
        })
        .unwrap();
}

/// Instance `a` of package `q`, whose component bundle `p` (of the same signer, as a WASM
/// belongs to one signer) shipped first.
fn instance_of_a_shared_bundle() -> SystemMachine {
    let mut m = machine_with_apps(100, &[("a", Some("acme"))]);
    let _ok = m.run_unproven(genesis(all(Authority::Owner))).unwrap();
    let _ok = m.run_unproven(account("alice")).unwrap();
    let _ok = m.run_unproven(install_at("alice", "1.0.0", 1)).unwrap();
    let _ok = m
        .run_unproven(SystemCmd::InstallPackage {
            package: "q".into(),
            signer_id: "did:key:z".into(),
            release: serde_json::from_value(json!({
                "version": "1.0.0", "mpk": "q1", "mpkSize": 1, "source": "upload",
                "services": { "": "b-1.0.0" }, "installedBy": "alice", "installedAt": 1
            }))
            .unwrap(),
        })
        .unwrap();
    let app = m.state.apps.records.get_mut("a").unwrap();
    app.bundle = "b-1.0.0".into();
    app.release = serde_json::from_value(json!({ "package": "q", "version": "1.0.0" })).unwrap();
    m
}
