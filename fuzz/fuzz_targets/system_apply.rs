#![no_main]
//! System log entries: every node applies each committed entry of the system
//! group (group 1) through `SystemMachine::apply`, whatever bytes the leader
//! logged.
//!
//! The input is entries, one per line, applied in order after a genesis entry and
//! the sign-ups of `alice` and `bob` (each with a passkey, and a personal
//! organization `p-<name>`), so entries that need no proof of their own (an
//! organization, a team, an alias) reach the rules past the proof check.
//! Entries are CBOR, as the log holds them (`system::encode_cmd`): a line that is
//! JSON (every seed) is logged as that value in CBOR, any other line as its own
//! bytes, so the rules and the decoder are both reached.
//! Apply never panics; an entry that does not decode stops the group
//! (`StateTx::fail`) and changes nothing, and one that decodes never stops it; and
//! a second machine, restored from the genesis state's rows (what a snapshot
//! carries), gives every entry the same answer and ends with the same rows, which
//! restore to themselves.

use std::sync::{Arc, OnceLock};

use calimero_identity::testing::SoftAuthenticator;
use calimero_identity::RelyingParty;
use calimero_log::{Engine, GroupState, Machine, StateTx};
use calimero_node::proof::{Consent, Statement};
use calimero_node::system::{
    account_args, decode_cmd, encode_cmd, Authority, Governance, PersonalOrgSeed, SystemCmd,
    SystemMachine, SystemState,
};
use calimero_node::types::{Account, NodeRecord, NodeRole};
use libfuzzer_sys::fuzz_target;
use serde_json::json;

const CLUSTER: &str = "fuzz";
/// The log index of the input's first entry, after the setup's three.
const FIRST: u64 = 4;

/// A log transport for a store no group runs on: nothing is sent.
struct Nowhere;

impl calimero_log::Transport for Nowhere {
    fn send(
        &self,
        _t: calimero_log::NodeId,
        _a: String,
        _g: calimero_log::GroupId,
        _r: calimero_log::RpcRequest,
    ) -> calimero_log::BoxFuture<Result<calimero_log::RpcResponse, String>> {
        Box::pin(async { Err("no peers".into()) })
    }
}

/// The system group's state store, opened once for the whole run.
fn group() -> &'static GroupState {
    static GROUP: OnceLock<(tempfile::TempDir, Arc<Engine>, GroupState)> = OnceLock::new();
    &GROUP
        .get_or_init(|| {
            let dir = tempfile::tempdir().expect("a temporary directory");
            let engine = Engine::open(
                1,
                dir.path(),
                &[3; 32],
                Arc::new(Nowhere),
                calimero_log::Config::default(),
            )
            .expect("a fresh store opens");
            let group = engine.group_state(1);
            (dir, engine, group)
        })
        .2
}

/// `id`'s sign-up with a new passkey, as the API logs it.
fn sign_up(id: &str) -> SystemCmd {
    let mut pk = SoftAuthenticator::new("localhost", "http://localhost:3000");
    let rp = RelyingParty {
        id: "localhost".into(),
        origins: vec!["http://localhost:3000".into()],
        require_uv: false,
    };
    let challenge = calimero_identity::random::<32>();
    let credential =
        calimero_identity::verify_registration(&rp, &challenge, &pk.register(&challenge))
            .expect("a fresh passkey registers");
    let account: Account = serde_json::from_value(json!({
        "accountId": id, "name": id, "createdAt": 0, "passkeys": [credential],
    }))
    .expect("an account record");
    let statement = Statement::new(
        &format!("account:{id}"),
        "__create_account",
        &account_args(&account, None),
    );
    let challenge = statement.challenge().expect("a statement has a challenge");
    let consent = Consent {
        statement,
        assertion: pk.assert(&challenge),
        at: 0,
    };
    SystemCmd::CreateAccount {
        at: 0,
        consent: serde_json::to_value(consent).expect("a consent serializes"),
        account,
        invite: None,
        refresh: None,
        personal_org: Some(PersonalOrgSeed {
            org_id: format!("p-{id}"),
            release: Some("2.0.0".into()),
        }),
    }
}

/// A state's rows, as a snapshot carries them.
type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// `m`'s state as rows.
fn rows(m: &SystemMachine) -> Rows {
    m.state.to_rows().expect("the state encodes")
}

/// A machine holding `rows`, as a replica that installed them does.
fn restored(rows: &Rows) -> SystemMachine {
    let mut m = SystemMachine::root(CLUSTER.into());
    m.state = SystemState::from_rows(rows.iter().map(|(k, v)| (&k[..], &v[..])))
        .expect("the rows read back");
    m.restore(&[]).expect("the rows restore");
    m
}

/// The rows of a cluster with its genesis entry and two sign-ups applied:
/// four replicas, every decision the owner's.
fn genesis() -> &'static Rows {
    static GENESIS: OnceLock<Rows> = OnceLock::new();
    GENESIS.get_or_init(|| {
        let who = Authority::Owner;
        let cmd = SystemCmd::Genesis {
            session_proofs: true,
            governance: Governance {
                releases: who,
                app_upgrades: who,
                outbound: who,
                ..Governance::default()
            },
            release: Some("2.0.0".into()),
            operator_key: None,
            nodes: (1..=4)
                .map(|id| NodeRecord {
                    id,
                    addr: format!("http://n{id}/"),
                    zone: String::new(),
                    role: NodeRole::Replica,
                    pool: String::new(),
                })
                .collect(),
        };
        let mut m = SystemMachine::root(CLUSTER.into());
        for (index, cmd) in [cmd, sign_up("alice"), sign_up("bob")].iter().enumerate() {
            let entry = encode_cmd(cmd).expect("a command serializes");
            let out = m.apply(index as u64 + 1, &entry, &mut StateTx::new(group()));
            assert!(
                out.starts_with(b"{\"ok\""),
                "setup entry {}: {}",
                index + 1,
                String::from_utf8_lossy(&out)
            );
        }
        rows(&m)
    })
}

fn machine() -> SystemMachine {
    restored(genesis())
}

/// A line of the input as a log entry: a JSON value as CBOR, anything else as it is.
fn entry(line: &[u8]) -> Vec<u8> {
    serde_json::from_slice::<serde_json::Value>(line).map_or_else(
        |_| line.to_vec(),
        |v| calimero_node::stored::entry(&v).expect("a JSON value encodes"),
    )
}

fuzz_target!(|data: &[u8]| {
    let entries: Vec<Vec<u8>> = data.split(|b| *b == b'\n').map(entry).collect();
    let mut first = machine();
    let mut answers = Vec::with_capacity(entries.len());
    for (i, entry) in entries.iter().enumerate() {
        let index = i as u64 + FIRST;
        let decodes = decode_cmd(entry).is_ok();
        let before = (!decodes).then(|| rows(&first));
        let mut tx = StateTx::new(group());
        answers.push(first.apply(index, entry, &mut tx));
        assert_eq!(
            tx.failed(),
            !decodes,
            "entry {index}: a stop must mean it did not decode"
        );
        if let Some(before) = before {
            assert_eq!(
                rows(&first),
                before,
                "entry {index} did not decode yet changed the state"
            );
        }
    }

    let mut second = machine();
    for (i, entry) in entries.iter().enumerate() {
        let index = i as u64 + FIRST;
        let out = second.apply(index, entry, &mut StateTx::new(group()));
        assert_eq!(
            out, answers[i],
            "entry {index} answered differently on another replica"
        );
    }
    let end = rows(&first);
    assert_eq!(rows(&second), end, "the replicas' states differ");
    assert_eq!(
        rows(&restored(&end)),
        end,
        "a state's rows do not restore to themselves"
    );
});
