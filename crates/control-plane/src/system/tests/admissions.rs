//! A deployment's gate keys and the admission a sign-up carries: the
//! [`super::super::admissions`] area.

use calimero_identity::testing::SoftAuthenticator;

use super::super::{
    passkey_key, verify_admission, GateAdmission, MAX_ADMISSION_SECS, MAX_GATE_KEYS_PER_DEPLOYMENT,
};
use super::*;

/// The sign-ups' time; admissions in these tests expire a minute after it.
const AT: u64 = 1_000_000;
/// The gate's signing key's seed.
const GATE: [u8; 32] = [7; 32];

/// A cluster where alice owns deployment `d`, which trusts the gate [`GATE`]; bob is
/// another account.
fn gated() -> SystemMachine {
    let mut m = deploying(Deployments::Open);
    let _ok = m
        .run_unproven(create_deployment(
            "d",
            Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let _ok = m
        .run_unproven(add_key("d", &gate_key(&GATE), "alice"))
        .unwrap();
    m
}

fn gate_key(seed: &[u8; 32]) -> String {
    crate::proof::sign_admission(seed, "", "", 0, "").0
}

fn add_key(deployment: &str, key: &str, actor: &str) -> SystemCmd {
    SystemCmd::AddGateKey {
        deployment: deployment.into(),
        key: key.into(),
        label: "captcha".into(),
        actor: actor.into(),
        at: 10,
        consent: Value::Null,
        standings: Vec::new(),
    }
}

fn remove_key(deployment: &str, key: &str, actor: &str) -> SystemCmd {
    SystemCmd::RemoveGateKey {
        deployment: deployment.into(),
        key: key.into(),
        actor: actor.into(),
        consent: Value::Null,
        standings: Vec::new(),
    }
}

/// `seed`'s admission for a sign-up through `deployment` with `passkey`, expiring at
/// `expires_at`, under `nonce` (one byte repeated 16 times).
fn admission(
    seed: &[u8; 32],
    deployment: &str,
    passkey: &str,
    expires_at: u64,
    nonce: u8,
) -> GateAdmission {
    let nonce = calimero_identity::b64url(&[nonce; 16]);
    let (gate_key, signature) =
        crate::proof::sign_admission(seed, deployment, passkey, expires_at, &nonce);
    GateAdmission {
        deployment: deployment.into(),
        passkey_key: passkey.into(),
        expires_at,
        nonce,
        gate_key,
        signature,
    }
}

/// `id`'s sign-up with a new passkey, at [`AT`], and that passkey's key.
fn signing_up(id: &str, pk: &mut SoftAuthenticator) -> (SystemCmd, String) {
    let mut cmd = account_with(id, pk);
    let SystemCmd::CreateAccount { account, at, .. } = &mut cmd else {
        unreachable!()
    };
    *at = AT;
    let key = passkey_key(&account.passkeys[0].public_key).to_owned();
    (cmd, key)
}

fn with(mut cmd: SystemCmd, a: GateAdmission) -> SystemCmd {
    if let SystemCmd::CreateAccount { admission, .. } = &mut cmd {
        *admission = Some(Box::new(a));
    }
    cmd
}

fn passkey() -> SoftAuthenticator {
    SoftAuthenticator::new("localhost", "http://localhost:3000")
}

fn assert_refused(r: Result<Value, Rejection>, why: &str) {
    let e = r.unwrap_err();
    assert_eq!(e.kind(), RejectionKind::AdmissionRequired, "{e:?}");
    assert_eq!(e.status(), 403);
    assert!(e.message().contains(why), "{why}: {e:?}");
}

/// An admission signed by a gate key registered on the deployment, for this passkey and
/// not expired, admits the sign-up, which spends its nonce: the same admission presented
/// again, by this node or any other replaying the log, admits no one.
#[test]
fn a_valid_admission_admits_once() {
    let mut m = gated();
    let mut pk = passkey();
    let (cmd, key) = signing_up("eve", &mut pk);
    let a = admission(&GATE, "d", &key, AT + 60, 1);
    let _ok = m.run(with(cmd, a.clone())).unwrap();
    assert!(m.state.accounts.records.contains_key("eve"));

    // The same passkey and admission, for another account: the nonce is spent.
    let (again, same) = signing_up("eve2", &mut pk);
    assert_eq!(same, key);
    assert_refused(m.run(with(again, a)), "used already");
}

/// An admission refused for what it says: expired at the entry's time, for another
/// deployment, for another passkey, or not signed by the gate key it names.
#[test]
fn an_admission_for_something_else_admits_no_one() {
    let mut m = gated();
    let mut pk = passkey();
    let (cmd, key) = signing_up("eve", &mut pk);
    assert_refused(
        m.run(with(cmd.clone(), admission(&GATE, "d", &key, AT, 1))),
        "expired",
    );
    assert_refused(
        m.run(with(
            cmd.clone(),
            admission(&GATE, "d", &key, AT + MAX_ADMISSION_SECS + 3_600, 1),
        )),
        "at most 15 minutes",
    );
    let (_, other) = signing_up("bob2", &mut passkey());
    assert_refused(
        m.run(with(cmd.clone(), admission(&GATE, "d", &other, AT + 60, 1))),
        "another passkey",
    );
    let mut forged = admission(&GATE, "d", &key, AT + 60, 1);
    forged.expires_at += 1;
    assert_refused(m.run(with(cmd.clone(), forged)), "not signed");
    assert!(!m.state.accounts.records.contains_key("eve"));

    // Checked against the deployment the sign-up goes through: one naming another is
    // refused, whoever signed it.
    let other_deployment = admission(&GATE, "e", &key, AT + 60, 1);
    assert_refused(
        verify_admission(&m.state, "d", &key, Some(&other_deployment), AT).map(|()| Value::Null),
        "another deployment",
    );
    assert_refused(
        verify_admission(&m.state, "d", &key, None, AT).map(|()| Value::Null),
        "through its gate first",
    );
    assert!(verify_admission(
        &m.state,
        "d",
        &key,
        Some(&admission(&GATE, "d", &key, AT + 60, 1)),
        AT
    )
    .is_ok());
}

/// Only a gate key registered on the deployment admits: an unknown one, one registered on
/// another deployment, and one its managers removed admit no one.
#[test]
fn only_a_registered_gate_key_admits() {
    let mut m = gated();
    let _ok = m
        .run_unproven(create_deployment(
            "e",
            Deployer::Account("alice".into()),
            "alice",
        ))
        .unwrap();
    let other = [8; 32];
    let _ok = m
        .run_unproven(add_key("e", &gate_key(&other), "alice"))
        .unwrap();
    let mut pk = passkey();
    let (cmd, key) = signing_up("eve", &mut pk);
    assert_refused(
        m.run(with(
            cmd.clone(),
            admission(&[9; 32], "d", &key, AT + 60, 1),
        )),
        "trusts",
    );
    assert_refused(
        m.run(with(cmd.clone(), admission(&other, "d", &key, AT + 60, 1))),
        "trusts",
    );
    let _ok = m
        .run_unproven(remove_key("d", &gate_key(&GATE), "alice"))
        .unwrap();
    assert_refused(
        m.run(with(cmd, admission(&GATE, "d", &key, AT + 60, 1))),
        "trusts",
    );
    assert!(!m.state.admissions.gate_keys.contains_key("d"));
}

/// Only a manager of the deployment registers or removes its gate keys: another account,
/// even one that manages a deployment of its own, and the operator are refused. A deployment
/// trusts at most [`MAX_GATE_KEYS_PER_DEPLOYMENT`], each a 32-byte key, once; deleting it
/// takes its keys with it.
#[test]
fn only_managers_register_gate_keys() {
    let mut m = gated();
    let key = gate_key(&[8; 32]);
    for outsider in ["bob", OPERATOR] {
        assert!(
            m.run_unproven(add_key("d", &key, outsider)).is_err(),
            "{outsider} adds"
        );
        assert!(
            m.run_unproven(remove_key("d", &gate_key(&GATE), outsider))
                .is_err(),
            "{outsider} removes"
        );
    }
    assert_eq!(m.state.admissions.gate_keys["d"].len(), 1);

    assert!(m.run_unproven(add_key("d", "short", "alice")).is_err());
    assert!(m
        .run_unproven(add_key("d", &gate_key(&GATE), "alice"))
        .is_err());
    assert!(m.run_unproven(remove_key("d", &key, "alice")).is_err());
    for seed in 1..MAX_GATE_KEYS_PER_DEPLOYMENT {
        let seed = u8::try_from(seed).unwrap() + 20;
        let _ok = m
            .run_unproven(add_key("d", &gate_key(&[seed; 32]), "alice"))
            .unwrap();
    }
    assert!(m
        .run_unproven(add_key("d", &gate_key(&[99; 32]), "alice"))
        .unwrap_err()
        .is_quota());

    let _ok = m
        .run_unproven(SystemCmd::DeleteDeployment {
            deployment: "d".into(),
            actor: "alice".into(),
            consent: Value::Null,
            standings: Vec::new(),
        })
        .unwrap();
    assert!(!m.state.admissions.gate_keys.contains_key("d"));
}

/// State and entries from before admissions read and write as they did: no gate keys
/// write no key, and a sign-up without an admission writes none.
#[test]
fn old_state_and_sign_ups_read_unchanged() {
    let m = deploying(Deployments::Open);
    let state = serde_json::to_value(&m.state).unwrap();
    assert!(state.get("deploymentGateKeys").is_none(), "{state}");
    let cmd = account("eve");
    let written = serde_json::to_value(&cmd).unwrap();
    assert!(!written.to_string().contains("admission"), "{written}");
    let read: SystemCmd = serde_json::from_value(written).unwrap();
    assert!(matches!(
        read,
        SystemCmd::CreateAccount {
            admission: None,
            ..
        }
    ));
    let gated = gated();
    let rows = serde_json::to_value(&gated.state).unwrap();
    assert_eq!(
        rows["deploymentGateKeys"]["d"][gate_key(&GATE)]["label"],
        "captcha"
    );
}

/// An organization's deployment's gate keys are its managers' (`MANAGE_PACKAGE` there),
/// judged on the state the change applies to: a plain member, a manager whose capability was
/// withdrawn, and one who left are refused.
#[test]
fn an_organizations_gate_keys_follow_its_managers() {
    let mut m = deploying(Deployments::Open);
    let _ok = m
        .run_unproven(set_key(Some(public(&[5; 32])), "alice", Value::Null))
        .unwrap();
    let _ok = m
        .run_unproven(create_deployment("o", Deployer::Org("org".into()), "alice"))
        .unwrap();
    let _ok = m
        .run_unproven(add_key("o", &gate_key(&[1; 32]), "carol"))
        .unwrap();
    assert!(
        m.run_unproven(add_key("o", &gate_key(&[2; 32]), "bob"))
            .is_err(),
        "a plain member"
    );
    let org = m.state.orgs.records.get_mut("org").unwrap();
    let _withdrawn = org.capabilities.remove("carol");
    assert!(
        m.run_unproven(add_key("o", &gate_key(&[3; 32]), "carol"))
            .is_err(),
        "its capability withdrawn"
    );
    let org = m.state.orgs.records.get_mut("org").unwrap();
    let _prev = org
        .capabilities
        .insert("carol".into(), crate::types::caps::MANAGE_PACKAGE);
    let _left = org.members.remove("carol");
    assert!(
        m.run_unproven(remove_key("o", &gate_key(&[1; 32]), "carol"))
            .is_err(),
        "left the organization"
    );
    assert_eq!(m.state.admissions.gate_keys["o"].len(), 1);
}
