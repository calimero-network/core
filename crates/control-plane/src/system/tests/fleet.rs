//! Nodes, drains, genesis and a cluster founded again: the [`super::super::fleet`] area.

use super::*;
use crate::system::FoundedAgain;

const AGAIN: FoundedAgain = FoundedAgain {
    at: 9000,
    backup_at: 8000,
};

#[test]
fn job_nodes_are_listed_apart_from_replicas() {
    let mut m = SystemMachine::default();
    register(&mut m, 1, "replica");
    register(&mut m, 2, "job");
    let ids = |it: Vec<&crate::types::NodeRecord>| it.iter().map(|n| n.id).collect::<Vec<_>>();
    assert_eq!(ids(m.state.replica_nodes().collect()), vec![1]);
    assert_eq!(ids(m.state.job_nodes().collect()), vec![2]);
    assert!(m.state.replica_node(&2).is_none());
    assert!(m.state.replica_node(&1).is_some());
    m.run_authorized(SystemCmd::RemoveNode {
        id: 2,
        fleet_version: None,
        proof: serde_json::Value::Null,
    })
    .unwrap();
    assert!(m.state.job_nodes().next().is_none());
}

#[test]
fn re_registering_a_node_never_changes_its_role() {
    let mut m = SystemMachine::default();
    register(&mut m, 1, "replica");
    register(&mut m, 2, "job");
    let node = |id: u64, addr: &str, role: &str| {
        serde_json::from_value(json!({ "id": id, "addr": addr, "role": role })).unwrap()
    };
    assert!(m
        .run_authorized(SystemCmd::RegisterNode {
            node: node(1, "u", "job"),
            proof: serde_json::Value::Null,
        })
        .is_err());
    assert!(m
        .run_authorized(SystemCmd::RegisterNode {
            node: node(2, "u", "replica"),
            proof: serde_json::Value::Null,
        })
        .is_err());
    assert_eq!(m.state.replica_nodes().count(), 1);
    assert_eq!(m.state.job_nodes().count(), 1);
    // The address of a node may change; so may anything after a removal.
    m.run_authorized(SystemCmd::RegisterNode {
        node: node(2, "v", "job"),
        proof: serde_json::Value::Null,
    })
    .unwrap();
    assert_eq!(m.state.fleet.nodes[&2].addr, "v");
    m.run_authorized(SystemCmd::RemoveNode {
        id: 2,
        fleet_version: None,
        proof: serde_json::Value::Null,
    })
    .unwrap();
    m.run_authorized(SystemCmd::RegisterNode {
        node: node(2, "v", "replica"),
        proof: serde_json::Value::Null,
    })
    .unwrap();
    assert_eq!(m.state.replica_nodes().count(), 2);
}

#[test]
fn addresses_are_compared_by_their_normal_form() {
    use super::normalize_addr as n;
    let one = n("http://127.0.0.1:2528/");
    for other in [
        "http://127.0.0.1:2528",
        "HTTP://127.0.0.1:2528/",
        "http://127.0.0.1:2528//",
    ] {
        assert_eq!(n(other), one, "{other}");
    }
    assert_eq!(n("http://Example.com:80/"), n("http://example.com"));
    assert_ne!(n("http://127.0.0.1:2529"), one);
    assert_ne!(n("https://127.0.0.1:2528"), one);
    assert_eq!(n("https://Example.com:443/"), n("https://example.com"));
    assert_eq!(n("http://[::1]:80/"), n("HTTP://[0:0:0:0:0:0:0:1]"));
    assert_ne!(n("http://[::1]:2528"), n("http://[::2]:2528"));
    // No origin to compare: the lowercased text, so distinct stay distinct.
    assert_ne!(n("a.example:80"), n("b.example:80"));
    assert_eq!(n("A.example:80/"), n("a.example:80"));
}

#[test]
fn a_node_cannot_take_an_address_another_node_holds() {
    let mut m = SystemMachine::default();
    register(&mut m, 1, "replica");
    let node = |id: u64, addr: &str| {
        serde_json::from_value(json!({ "id": id, "addr": addr, "role": "job" })).unwrap()
    };
    assert!(m
        .run_authorized(SystemCmd::RegisterNode {
            node: node(2, "HTTP://n1/"),
            proof: serde_json::Value::Null,
        })
        .is_err());
    m.run_authorized(SystemCmd::RegisterNode {
        node: node(2, "http://n2"),
        proof: serde_json::Value::Null,
    })
    .unwrap();
    // The holder may re-register its own address in another spelling.
    let own = serde_json::from_value(json!({ "id": 1, "addr": "http://N1/" })).unwrap();
    m.run_authorized(SystemCmd::RegisterNode {
        node: own,
        proof: serde_json::Value::Null,
    })
    .unwrap();
}

#[test]
fn a_nodes_epoch_moves_with_every_registration_and_removal() {
    let mut m = SystemMachine::default();
    let epoch = |m: &SystemMachine| m.state.fleet.node_epoch.get(&2).copied().unwrap_or(0);
    register(&mut m, 2, "job");
    let first = epoch(&m);
    register(&mut m, 2, "job");
    assert!(epoch(&m) > first);
    let second = epoch(&m);
    m.run_authorized(SystemCmd::RemoveNode {
        id: 2,
        fleet_version: None,
        proof: serde_json::Value::Null,
    })
    .unwrap();
    assert!(epoch(&m) > second);
}

#[test]
fn a_node_record_without_a_role_is_a_replica_and_an_unknown_role_is_refused() {
    let n: crate::types::NodeRecord =
        serde_json::from_value(json!({ "id": 1, "addr": "u" })).unwrap();
    assert_eq!(n.role, crate::types::NodeRole::Replica);
    assert!(serde_json::from_value::<crate::types::NodeRecord>(
        json!({ "id": 1, "addr": "u", "role": "gpu" })
    )
    .is_err());
}

/// The rules are written once, before anyone has an account, and an
/// operator who restarts the cluster with other ones changes nothing.
#[test]
fn governance_is_fixed_at_genesis() {
    let mut m = SystemMachine::default();
    assert!(
        m.run_authorized(account("alice")).is_err(),
        "an account before genesis"
    );
    let _ok = m.run_authorized(genesis(all(Authority::Operator))).unwrap();
    let _ok = m.run_authorized(account("alice")).unwrap();
    assert!(m.run_authorized(genesis(all(Authority::Owner))).is_err());
    assert_eq!(m.state.governance(), all(Authority::Operator));

    // Even before any account, a second genesis is refused.
    let mut m = SystemMachine::default();
    let _ok = m.run_authorized(genesis(all(Authority::Owner))).unwrap();
    assert!(m.run_authorized(genesis(all(Authority::Operator))).is_err());
    assert_eq!(m.state.governance(), all(Authority::Owner));

    // State from before governance reads as owner-decided throughout.
    assert_eq!(SystemState::default().governance(), all(Authority::Owner));
}

/// Nodes and quotas apply only with the operator's signature over
/// exactly that change, once.
#[test]
fn the_fleet_and_quotas_need_the_operators_signature() {
    let (mut m, ..) = proven_cluster();
    assert_eq!(m.state.fleet.nodes.len(), 4, "genesis registers the peers");
    let node = crate::types::NodeRecord {
        id: 9,
        addr: "http://n9/".into(),
        zone: "z".into(),
        role: crate::types::NodeRole::Replica,
        pool: String::new(),
        slots: 0,
    };
    needs_signature(
        &mut m,
        ("cluster", "__register_node"),
        &json!({ "id": 9, "addr": "http://n9/", "zone": "z" }),
        &json!({ "id": 9, "addr": "http://evil/", "zone": "z" }),
        |proof| SystemCmd::RegisterNode {
            node: node.clone(),
            proof,
        },
    );
    assert!(m.state.fleet.nodes.contains_key(&9));
    // A job node's role is part of what the operator signs.
    let job = crate::types::NodeRecord {
        id: 10,
        addr: "http://n10/".into(),
        zone: "z".into(),
        role: crate::types::NodeRole::Job,
        pool: String::new(),
        slots: 0,
    };
    needs_signature(
        &mut m,
        ("cluster", "__register_node"),
        &json!({ "id": 10, "addr": "http://n10/", "zone": "z", "role": "job" }),
        &json!({ "id": 10, "addr": "http://n10/", "zone": "z" }),
        |proof| SystemCmd::RegisterNode {
            node: job.clone(),
            proof,
        },
    );
    assert_eq!(m.state.fleet.nodes[&10].role, crate::types::NodeRole::Job);
    needs_signature(
        &mut m,
        ("cluster", "__remove_node"),
        &json!({ "id": 9 }),
        &json!({ "id": 4 }),
        |proof| SystemCmd::RemoveNode {
            id: 9,
            fleet_version: None,
            proof,
        },
    );
    assert!(!m.state.fleet.nodes.contains_key(&9));
    let mut quotas = m.state.fleet.quotas.clone();
    quotas.max_accounts = 7;
    let mut other = quotas.clone();
    other.max_accounts = 7000;
    needs_signature(
        &mut m,
        ("cluster", "__set_quotas"),
        &json!({ "quotas": quotas }),
        &json!({ "quotas": other }),
        |proof| SystemCmd::SetQuotas {
            quotas: quotas.clone(),
            proof,
        },
    );
    assert_eq!(m.state.fleet.quotas.max_accounts, 7);
}

/// A removal is signed once: `DrainNode` applies with the removal's own signature and leaves
/// it unspent, the `RemoveNode` that ends the removal spends it, and the drain replayed after it
/// is refused. A drain without a signature, or with one for another node, is refused.
#[test]
fn a_drain_takes_the_removals_signature_without_spending_it() {
    let (mut m, ..) = proven_cluster();
    let drain = |proof: &serde_json::Value| SystemCmd::DrainNode {
        id: 4,
        before_moves: false,
        proof: proof.clone(),
    };
    assert!(m.run(drain(&serde_json::Value::Null)).is_err());
    let other = signed("cluster", "__remove_node", &json!({ "id": 3 }));
    assert!(m.run(drain(&other)).is_err());
    assert!(m.state.fleet.draining_nodes.is_empty());

    let proof = signed("cluster", "__remove_node", &json!({ "id": 4 }));
    m.run(drain(&proof)).unwrap();
    assert!(m.state.fleet.draining_nodes.contains(&4));
    // Unspent: the drain can be written again, and the removal still takes the signature.
    m.run(drain(&proof)).unwrap();
    m.run(SystemCmd::RemoveNode {
        id: 4,
        fleet_version: None,
        proof: proof.clone(),
    })
    .unwrap();
    assert!(
        m.state.fleet.draining_nodes.is_empty(),
        "a removed node drains no more"
    );
    assert!(
        m.run(drain(&proof)).is_err(),
        "the removal spent the signature"
    );
}

/// Registering a draining node again ends its drain; a node that is not registered cannot be
/// drained.
#[test]
fn registering_a_draining_node_again_ends_the_drain() {
    let mut m = SystemMachine::default();
    register(&mut m, 1, "replica");
    assert!(m
        .run_authorized(SystemCmd::DrainNode {
            id: 2,
            before_moves: false,
            proof: serde_json::Value::Null,
        })
        .is_err());
    m.run_authorized(SystemCmd::DrainNode {
        id: 1,
        before_moves: false,
        proof: serde_json::Value::Null,
    })
    .unwrap();
    assert!(m.state.fleet.draining_nodes.contains(&1));
    register(&mut m, 1, "replica");
    assert!(m.state.fleet.draining_nodes.is_empty());
}

/// A node an app keeps a replica on is not drained, as it would not be removed.
#[test]
fn a_node_an_app_keeps_a_replica_on_is_not_drained() {
    let (mut m, ..) = proven_cluster();
    let proof = signed("cluster", "__remove_node", &json!({ "id": 1 }));
    let refused = m
        .run(SystemCmd::DrainNode {
            id: 1,
            before_moves: false,
            proof,
        })
        .unwrap_err();
    assert!(refused.message().contains("replica"), "{refused:?}");
    assert!(m.state.fleet.draining_nodes.is_empty());
}

/// A node may be drained before its apps move off it, so a cluster can go below 3 nodes, but not
/// where no other replica node would be left to take them; it is still not removed under an app.
#[test]
fn a_node_is_drained_with_its_apps_on_it_only_where_another_stays() {
    let (mut m, ..) = proven_cluster();
    let nodes: Vec<u64> = m.state.replica_nodes().map(|n| n.id).collect();
    let proof = |id: u64| signed("cluster", "__remove_node", &json!({ "id": id }));
    let drain = |id: u64| SystemCmd::DrainNode {
        id,
        before_moves: true,
        proof: proof(id),
    };
    let (last, go) = nodes.split_last().unwrap();
    assert!(m.state.apps.records["app"].replicas.contains(&go[0]));
    for id in go {
        m.run(drain(*id)).unwrap();
    }
    let refused = m.run(drain(*last)).unwrap_err();
    assert!(refused.message().contains("no other replica node"));
    assert_eq!(m.state.staying_nodes().collect::<Vec<_>>(), [*last]);
    m.run(drain(go[0])).unwrap();
    let removal = SystemCmd::RemoveNode {
        id: go[0],
        fleet_version: Some(m.state.fleet.version()),
        proof: proof(go[0]),
    };
    let refused = m.run(removal).unwrap_err();
    assert!(refused.message().contains("replica"), "{refused:?}");
}

/// A cluster founded again keeps who is who and what is installed, takes
/// the founders as its replica nodes, removes the others (job nodes
/// stay), and leaves every app waiting for its own backup on replicas it
/// still has, all of them, with no move under way.
#[test]
fn a_cluster_founded_again_keeps_its_people_and_waits_for_its_apps() {
    let (mut m, ..) = proven_cluster();
    register(&mut m, 9, "job");
    let app = m.state.apps.records.get_mut("app").unwrap();
    app.replicas = vec![1, 2, 3, 4];
    app.moving = Some("cut short".into());
    let before = m.state.clone();
    let node = |id: u64| crate::types::NodeRecord {
        id,
        addr: format!("http://new{id}/"),
        zone: String::new(),
        role: crate::types::NodeRole::Replica,
        pool: String::new(),
        slots: 0,
    };
    let mut s = before.clone();
    let _draining = s.fleet.draining_nodes.insert(1);
    s.formed_groups.insert(902);
    s.founding.insert(901, vec![2, 4]);
    s.group_voters.insert(902, vec![1, 2, 4]);
    let session = |hash: &str| -> (String, crate::types::RefreshRecord) {
        let record = json!({ "account": "alice", "session": "s1", "expiresAt": u64::MAX });
        (hash.into(), serde_json::from_value(record).unwrap())
    };
    let ((live, record), (exchanged, old)) = (session("live"), session("exchanged"));
    s.sessions.insert(live, record);
    s.note_rotated(exchanged, old);
    let _new = s.sessions.revoked_sessions.insert("s2".into());
    super::refound(&mut s, &[node(1), node(5)], 3, "second".into(), AGAIN);
    let sessions = &s.sessions;
    assert!(sessions.refresh.is_empty() && sessions.rotated_refresh.is_empty());
    assert!(sessions.revoked_sessions.is_empty());
    assert_eq!(s.founding_id.as_deref(), Some("second"));
    assert_eq!(*s.founded_again, Some(AGAIN));
    assert!(
        s.fleet.draining_nodes.is_empty(),
        "a founder is a new node, not one on its way out"
    );
    assert!(s.formed_groups.is_empty());
    assert!(
        s.founding.is_empty() && s.group_voters.is_empty(),
        "its groups vote on its own nodes"
    );
    let ids: Vec<u64> = s.fleet.nodes.keys().copied().collect();
    assert_eq!(ids, [1, 5, 9]);
    assert_eq!(s.fleet.nodes[&1].addr, "http://new1/");
    assert!(s.fleet.removed_nodes.contains(&2) && s.fleet.removed_nodes.contains(&4));
    assert!(s.fleet.node_epoch[&1] > before.fleet.node_epoch.get(&1).copied().unwrap_or(0));
    let app = &s.apps.records["app"];
    assert_eq!(
        app.replicas,
        [1, 5],
        "kept node 1, filled from the founders"
    );
    assert_eq!(app.moving, None);
    assert_eq!(
        app.restore,
        Some(crate::types::PendingRestore::AWAITING_BACKUP)
    );
    assert!(app.restore.as_ref().unwrap().awaits_backup());
    assert_eq!(s.accounts.records.len(), before.accounts.records.len());
    assert_eq!(s.fleet.operator_key, before.fleet.operator_key);
    assert_eq!(s.orgs.records.len(), before.orgs.records.len());
    assert_eq!(s.apps.next_group, before.apps.next_group);

    let mut s = before;
    super::refound(&mut s, &[1, 2, 3, 4].map(node), 3, "third".into(), AGAIN);
    let app = &s.apps.records["app"];
    assert_eq!((&app.replicas[..], &app.moving), (&[1, 2, 3, 4][..], &None));
}

/// An organization's stand-in for its metadata, where no backup brought the metadata itself, does
/// not become it; what a backup brought stays.
#[test]
fn a_cluster_founded_again_takes_no_stand_in_for_metadata() {
    let (m, ..) = proven_cluster();
    let real = json!({ "logo": "acme.svg" });
    let org = m.state.orgs.records.keys().next().unwrap().clone();
    let mut mirrored = m.state.orgs.records[&org].clone();
    mirrored.metadata = real.clone();
    let stand_in = tenant_sync::root_view(&mirrored, &m.state).metadata;
    for (held, want) in [
        (stand_in, serde_json::Value::Null),
        (real.clone(), real),
        (json!("Acme"), json!("Acme")),
    ] {
        let mut s = m.state.clone();
        s.orgs.records.get_mut(&org).unwrap().metadata = held;
        super::refound(&mut s, &[], 3, "second".into(), AGAIN);
        assert_eq!(s.orgs.records[&org].metadata, want);
    }
}

/// A new table does not compile here until it is said whether a founding needs it: one that only an
/// organization's group holds is lost with the cluster unless its backup takes it
/// (`founding_rows`) and `Node::keep_tenant_restores` puts it back. Say too whether it holds secret
/// values: `holds_secret_values` keeps their rows out of a compressed frame.
#[test]
fn every_table_says_where_a_founding_takes_it_from() {
    let SystemState {
        // From the organization's own backup; of `records`, the metadata.
        orgs:
            crate::system::orgs::Orgs {
                records: _,
                invites: _,
                // Root's own.
                invite_org: _,
                held_deleted: _,
                waiting: _,
                unbinding: _,
            },
        used_proofs: _,
        operator_time: _,
        // From the system group's backup, of which an organization's group holds copies or
        // reports its own records to.
        fleet:
            crate::system::fleet::Fleet {
                org_quotas: _,
                pools: _,
                price_table: _,
                joint_accounts_allowed: _,
                nodes: _,
                removed_nodes: _,
                draining_nodes: _,
                node_epoch: _,
                quotas: _,
                operator_key: _,
            },
        packages:
            crate::system::packages::Packages {
                records: _,
                bundles: _,
                publishers: _,
                unbound_publishers: _,
                package_origins: _,
                retired_handovers: _,
                app_names: _,
            },
        accounts:
            crate::system::accounts::Accounts {
                records: _,
                activity: _,
                credentials: _,
                api_keys: _,
                changes: _,
                joint: _,
            },
        recovery:
            crate::system::recovery::Recovery {
                codes: _,
                pending: _,
                backup_keys: _,
            },
        approvals:
            crate::system::approvals::Approvals {
                operator_outbound: _,
                release_deadlines: _,
                operator_releases: _,
                managed_packages: _,
            },
        deployments:
            crate::system::deployments::DeploymentTables {
                deployers: _,
                cluster_owner: _,
                records: _,
                deployment_secrets: _,
                deployment_gates: _,
                operator_secrets: _,
                operator_secrets_version: _,
                operator_secret_use: _,
                instance_caps: _,
                instance_reservations: _,
                instance_windows: _,
            },
        sign_up:
            crate::system::sign_up::SignUps {
                invites: _,
                deployments: _,
            },
        compute:
            crate::system::compute::Compute {
                runs: _,
                next_run_seq: _,
                run_served: _,
                run_grants: _,
                released_runs: _,
            },
        governance: _,
        cluster_version: _,
        tenant_groups: _,
        next_tenant_group: _,
        apps:
            crate::system::apps::Apps {
                records: _,
                app_invites: _,
                delegations: _,
                differences: _,
                earlier_groups: _,
                moved_in: _,
                // Counted up from the apps' groups by the seed.
                next_group: _,
                // Moves under way and byte counts: a founding begins without them.
                moved_out: _,
                waiting_moves: _,
                app_file_bytes: _,
                payer_file_bytes: _,
            },
        // A founding begins without them.
        sessions:
            crate::system::sessions::Sessions {
                refresh: _,
                revoked_sessions: _,
                revoked_at: _,
                rotated_refresh: _,
                rotated_seq: _,
                refresh_checked: _,
            },
        // Of one founding, or of one node.
        root_through: _,
        mirrored: _,
        formed_groups: _,
        founding: _,
        group_voters: _,
        founding_id: _,
        founded_again: _,
        proofs_forgotten_through: _,
        own_org: _,
        store: _,
    } = SystemState::default();
}

/// From the cluster version that brings it an operator's statement names its expiry, judged by the
/// latest time a decision of the group was taken at, whatever time its own entry says.
#[test]
fn an_operator_statement_expires_by_the_logs_own_time() {
    use crate::system::cluster_version::Feature;
    use crate::system::OPERATOR_STATEMENT_EXPIRED;
    let (mut m, ..) = proven_cluster();
    let args = json!({ "allowed": true });
    let over = ("cluster", "__set_joint_accounts", &args);
    let set = |proof: Value| SystemCmd::SetJointAccounts {
        allowed: true,
        proof,
    };
    // Below it none expires, and the time a node took one at changes nothing.
    let _ok = m.run(set(signed_until(over, 100, 500))).unwrap();
    assert_eq!(m.state.operator_time, 0);

    bring(&mut m, Feature::OperatorStatements);
    let short = crate::proof::Statement::new(over.0, over.1, over.2);
    let short = m.run(set(super::sign_statement(short, 0))).unwrap_err();
    assert!(short.to_string().contains("its expiry"), "{short}");

    // Its last second counts.
    let _ok = m
        .run(set(signed_until(over, TAKEN + DAY, TAKEN + DAY)))
        .unwrap();
    assert_eq!(m.state.operator_time, TAKEN);
    let late = m
        .run(set(signed_until(over, TAKEN + 200, TAKEN + 201)))
        .unwrap_err();
    assert_eq!(late, OPERATOR_STATEMENT_EXPIRED);
    assert_eq!(m.state.operator_time, TAKEN, "one refused moves no time");

    let kept = signed_until(over, TAKEN + 150, 0);
    let _ok = m
        .run(set(signed_until(over, TAKEN + 151 + DAY, TAKEN + 151)))
        .unwrap();
    assert_eq!(m.run(set(kept)).unwrap_err(), OPERATOR_STATEMENT_EXPIRED);
    // One of a node whose clock is behind applies, and takes no time back.
    let _ok = m
        .run(set(signed_until(over, TAKEN + 151 + DAY, TAKEN + 120)))
        .unwrap();
    assert_eq!(m.state.operator_time, TAKEN + 151);
    // The same after a restart.
    let kept: SystemState =
        serde_json::from_value(serde_json::to_value(&m.state).unwrap()).unwrap();
    assert_eq!(kept.operator_time, TAKEN + 151);
}

/// A replica move under way goes on with its signature after the statement expired.
#[test]
fn a_move_under_way_ends_after_its_statement_expired() {
    use crate::system::cluster_version::Feature;
    use crate::system::MoveStep;
    let (mut m, ..) = proven_cluster();
    register(&mut m, 4, "replica");
    bring(&mut m, Feature::OperatorStatements);
    let org = m.state.apps.records["app"].org.clone();
    let args = json!({ "org": org, "replicas": [1, 2, 4] });
    let proof = signed("app", "__set_replicas", &args);
    let app = &m.state.apps.records["app"];
    let begin = MoveStep::Begin {
        org: app.org.clone(),
        epoch: app.replicas_epoch,
    };
    let step = |replicas: &[u64], step| SystemCmd::SetReplicas {
        app_id: "app".into(),
        replicas: replicas.to_vec(),
        step: Some(step),
        proof: proof.clone(),
    };
    let _ok = m.run(step(&[1, 2, 3, 4], begin)).unwrap();
    *m.state.operator_time = TAKEN + 2 * DAY;
    let _ok = m.run(step(&[1, 2, 4], MoveStep::Finish)).unwrap();
    assert_eq!(m.state.apps.records["app"].replicas, [1, 2, 4]);
}

/// A move that began on a statement without an expiry ends on it after the cluster version that
/// brings expiries; a new move needs a statement that names one.
#[test]
fn a_move_under_way_ends_across_the_version_that_brings_expiries() {
    use crate::proof::Statement;
    use crate::system::cluster_version::Feature;
    use crate::system::MoveStep;
    let (mut m, ..) = proven_cluster();
    register(&mut m, 4, "replica");
    bring(&mut m, Feature::ReplicaMoveSteps);
    let sign = |replicas: &[u64]| {
        let args = json!({ "replicas": replicas });
        sign_statement(Statement::new("app", "__set_replicas", &args), 0)
    };
    let begin = |m: &SystemMachine| {
        let app = &m.state.apps.records["app"];
        MoveStep::Begin {
            org: app.org.clone(),
            epoch: app.replicas_epoch,
        }
    };
    let step = |replicas: &[u64], step, proof: &serde_json::Value| SystemCmd::SetReplicas {
        app_id: "app".into(),
        replicas: replicas.to_vec(),
        step: Some(step),
        proof: proof.clone(),
    };
    let first = sign(&[1, 2, 4]);
    let begins = begin(&m);
    let _ok = m.run(step(&[1, 2, 3, 4], begins, &first)).unwrap();
    bring(&mut m, Feature::OperatorStatements);
    let _ok = m.run(step(&[1, 2, 4], MoveStep::Finish, &first)).unwrap();
    assert_eq!(m.state.apps.records["app"].replicas, [1, 2, 4]);

    let begins = begin(&m);
    let refused = m.run(step(&[1, 2, 3, 4], begins, &sign(&[1, 2, 3])));
    assert_eq!(
        refused.unwrap_err(),
        "an operator statement's nonce is base64url of 16 random bytes and its expiry"
    );
}

/// A cluster shrinks to one node: a drain is good as long as the removal it is signed as, a move onto
/// the one node that stays names the app's organization, and a drained node is removed on a new
/// signature once the first expired.
#[test]
fn a_node_drained_before_its_apps_move_is_removed_on_a_statement_that_is_still_good() {
    use crate::system::cluster_version::Feature;
    use crate::system::MoveStep;
    let (mut m, ..) = proven_cluster();
    bring(&mut m, Feature::OperatorStatements);
    let removal = |id: u64, at| {
        let args = json!({ "id": id });
        signed_until(("cluster", "__remove_node", &args), at + DAY, at)
    };
    let drain = |id: u64, at| SystemCmd::DrainNode {
        id,
        before_moves: true,
        proof: removal(id, at),
    };
    for id in [1, 2, 4] {
        let _ok = m.run(drain(id, TAKEN)).unwrap();
    }
    let later = TAKEN + 2 * DAY;
    let app = &m.state.apps.records["app"];
    let (org, epoch) = (app.org.clone(), app.replicas_epoch);
    let moved = |args: Value, replicas: &[u64], step| SystemCmd::SetReplicas {
        app_id: "app".into(),
        replicas: replicas.to_vec(),
        step: Some(step),
        proof: signed_until(("app", "__set_replicas", &args), later + DAY, later),
    };
    let begin = || MoveStep::Begin {
        org: org.clone(),
        epoch,
    };
    let unnamed = moved(json!({ "replicas": [3] }), &[1, 2, 3], begin());
    let refused = m.run(unnamed).unwrap_err();
    assert_eq!(refused, "the consent is for another change");
    let args = json!({ "org": org, "replicas": [3] });
    let begins = moved(args, &[1, 2, 3], begin());
    let SystemCmd::SetReplicas { proof, .. } = &begins else {
        unreachable!()
    };
    let ends = SystemCmd::SetReplicas {
        app_id: "app".into(),
        replicas: vec![3],
        step: Some(MoveStep::Finish),
        proof: proof.clone(),
    };
    let _ok = m.run(begins).unwrap();
    let _ok = m.run(ends).unwrap();
    assert_eq!(m.state.apps.records["app"].replicas, [3]);

    let checked = Some(m.state.fleet.version());
    let remove = |at| SystemCmd::RemoveNode {
        id: 1,
        fleet_version: checked,
        proof: removal(1, at),
    };
    for expired in [drain(1, TAKEN), remove(TAKEN)] {
        let refused = m.run(expired).unwrap_err();
        assert_eq!(refused, crate::system::OPERATOR_STATEMENT_EXPIRED);
    }
    assert!(m.state.fleet.draining_nodes.contains(&1));
    let _ok = m.run(remove(later)).unwrap();
}

/// Removing a removed node again takes a signature of its own and changes nothing, from the
/// cluster version that brings it; the signature is spent, so it does not remove the node once
/// it is registered again.
#[test]
fn a_removed_node_is_removed_again_on_a_signature_of_its_own() {
    let (mut m, ..) = proven_cluster();
    let sign = || signed("cluster", "__remove_node", &json!({ "id": 4 }));
    let remove = |proof: &serde_json::Value| SystemCmd::RemoveNode {
        id: 4,
        fleet_version: None,
        proof: proof.clone(),
    };
    let (first, second) = (sign(), sign());
    m.run(remove(&first)).unwrap();
    *m.state.cluster_version = Some("1.0.13".into());
    assert_eq!(m.run(remove(&second)).unwrap_err(), "no such node");

    *m.state.cluster_version = Some(
        crate::system::cluster_version::Feature::RepeatedRemovals
            .since()
            .into(),
    );
    assert_eq!(
        m.run(remove(&first)).unwrap_err(),
        "that consent was used already"
    );
    let before = serde_json::to_value(&m.state.fleet).unwrap();
    m.run(remove(&second)).unwrap();
    assert_eq!(serde_json::to_value(&m.state.fleet).unwrap(), before);
    let never = signed("cluster", "__remove_node", &json!({ "id": 9 }));
    let never = SystemCmd::RemoveNode {
        id: 9,
        fleet_version: None,
        proof: never,
    };
    assert_eq!(m.run(never).unwrap_err(), "no such node");

    register(&mut m, 4, "replica");
    assert_eq!(
        m.run(remove(&second)).unwrap_err(),
        "that consent was used already"
    );
    assert!(m.state.fleet.nodes.contains_key(&4));
}

/// Two removals checked on the same fleet: the log takes one, whichever leader wrote them. Below
/// the cluster version every node applies both.
#[test]
fn a_removal_checked_before_the_fleet_changed_is_refused() {
    use crate::system::cluster_version::Feature;
    let (mut m, ..) = proven_cluster();
    let remove = |id: u64, fleet_version: Option<u64>| SystemCmd::RemoveNode {
        id,
        fleet_version,
        proof: signed("cluster", "__remove_node", &json!({ "id": id })),
    };
    for id in [5, 6, 7, 8] {
        register(&mut m, id, "replica");
    }
    *m.state.cluster_version = Some("1.0.13".into());
    m.run(remove(5, None)).unwrap();
    m.run(remove(6, None)).unwrap();

    *m.state.cluster_version = Some(Feature::RepeatedRemovals.since().into());
    let checked = Some(m.state.fleet.version());
    assert_eq!(
        remove(7, checked).features(),
        vec![Feature::RepeatedRemovals]
    );
    m.run(remove(7, checked)).unwrap();
    for outdated in [checked, None] {
        let refused = m.run(remove(8, outdated)).unwrap_err();
        assert_eq!((refused.status(), refused.code()), (409, "FLEET_CHANGED"));
        assert!(m.state.fleet.nodes.contains_key(&8));
    }
    m.run(remove(7, None)).unwrap();
    m.run(remove(8, Some(m.state.fleet.version()))).unwrap();
}

/// A node stays until the groups founded with its vote are formed, and a founding record that names
/// a removed node is not taken. Below the cluster version both apply.
#[test]
fn a_node_stays_until_the_groups_founded_with_it_are_formed() {
    use crate::system::cluster_version::Feature;
    let (mut m, ..) = proven_cluster();
    let remove = |id: u64, fleet_version: Option<u64>| SystemCmd::RemoveNode {
        id,
        fleet_version,
        proof: signed("cluster", "__remove_node", &json!({ "id": id })),
    };
    let session = crate::system::shard::session_group;
    let found = |group: u64, id: u64| SystemCmd::FoundGroup {
        group,
        voters: vec![id],
    };
    for id in [5, 6, 7] {
        register(&mut m, id, "replica");
    }
    *m.state.cluster_version = Some("1.0.13".into());
    m.run_unproven(found(session(0), 5)).unwrap();
    m.run(remove(5, None)).unwrap();
    m.run_unproven(found(session(1), 5)).unwrap();
    assert!(m.state.founding.contains_key(&session(1)));

    *m.state.cluster_version = Some(Feature::RepeatedRemovals.since().into());
    m.run_unproven(found(session(2), 6)).unwrap();
    let refused = m.run(remove(6, Some(m.state.fleet.version()))).unwrap_err();
    assert_eq!((refused.status(), refused.code()), (409, "FLEET_CHANGED"));
    assert!(m.state.fleet.nodes.contains_key(&6));
    m.run(remove(7, Some(m.state.fleet.version()))).unwrap();
    let formed = SystemCmd::MarkGroupsFormed {
        groups: vec![session(2)],
    };
    m.run_unproven(formed).unwrap();
    m.run(remove(6, Some(m.state.fleet.version()))).unwrap();

    m.run_unproven(found(session(3), 6)).unwrap();
    assert!(!m.state.founding.contains_key(&session(3)));
}

/// The time an entry says is outside the signature, and nodes make statements from the group's time
/// on: neither takes a group's time past a day before the expiry that was signed.
#[test]
fn a_groups_time_stays_a_day_before_the_expiry_that_was_signed() {
    use crate::system::cluster_version::Feature;
    let (mut m, ..) = proven_cluster();
    bring(&mut m, Feature::OperatorStatements);
    let args = json!({ "allowed": true });
    let mut set = |expires, at| {
        let proof = signed_until(("cluster", "__set_joint_accounts", &args), expires, at);
        let allowed = true;
        let done = m.run(SystemCmd::SetJointAccounts { allowed, proof });
        (done, *m.state.operator_time)
    };
    for _ in 0..30 {
        let (done, time) = set(TAKEN + DAY, TAKEN + DAY);
        assert_eq!((done, time), (Ok(Value::Null), TAKEN));
    }
    // One good for an hour, as a signer that makes its own nonce signs.
    let (done, time) = set(TAKEN + 3600, TAKEN);
    assert_eq!((done, time), (Ok(Value::Null), TAKEN));
}

/// The group of alice's organization in a cluster founded again, by the entries the node writes
/// (`Node::tend_tenant`).
fn refounded_tenant(before: &SystemMachine) -> SystemMachine {
    use crate::system::shard::ShardId;
    let own = p("alice");
    let copy = serde_json::to_value(&before.state).unwrap();
    let mut root: SystemState = serde_json::from_value(copy).unwrap();
    let nodes: Vec<_> = root.replica_nodes().cloned().collect();
    super::super::refound(&mut root, &nodes, 3, "second".into(), AGAIN);
    let mut m = SystemMachine::new("test".into(), ShardId::Tenant(own.clone()));
    let marks = crate::system::tenant_marks_lag(&own, &m.state, &root).unwrap();
    let restore = SystemCmd::RestoreTenant {
        org: own.clone(),
        invites: Vec::new(),
        used_proofs: before.state.used_proofs.keys().collect(),
        operator_time: *before.state.operator_time,
    };
    let seed = SystemCmd::SeedTenant {
        org: Box::new(root.orgs.records[&own].clone()),
        members: vec![root.accounts.records.get("alice").unwrap().clone()],
        app_groups_from: 0,
        apps: vec![root.apps.records["app"].clone()],
        moved_in: std::collections::BTreeMap::new(),
    };
    for cmd in [marks, restore, seed] {
        let _ok = m.run(cmd).unwrap();
    }
    let none = std::collections::BTreeSet::new();
    let records = tenant_sync::root_diff(&m.state, &root, &own, &none, true, None);
    let sync = SystemCmd::SyncTenantRoot {
        session: None,
        org: own,
        base: 0,
        through: 1,
        records,
    };
    let _ok = m.run(sync).unwrap();
    m
}

/// A founding brings an organization's operator time back beside its used proofs: what expired
/// before it stays expired.
#[test]
fn a_founding_keeps_the_time_statements_expired_by() {
    use crate::system::cluster_version::Feature;
    use crate::system::MoveStep;
    let (mut m, ..) = proven_cluster();
    bring(&mut m, Feature::OperatorStatements);
    let args = json!({ "org": p("alice"), "replicas": [1, 2, 4] });
    let kept = signed_until(("app", "__set_replicas", &args), TAKEN + 3600, TAKEN);
    *m.state.operator_time = TAKEN + DAY;
    let begin = |m: &SystemMachine| {
        let app = &m.state.apps.records["app"];
        SystemCmd::SetReplicas {
            app_id: "app".into(),
            replicas: vec![1, 2, 3, 4],
            step: Some(MoveStep::Begin {
                org: app.org.clone(),
                epoch: app.replicas_epoch,
            }),
            proof: kept.clone(),
        }
    };
    let mut again = refounded_tenant(&m);
    for m in [&mut m, &mut again] {
        let refused = m.run(begin(m)).unwrap_err();
        assert_eq!(refused, crate::system::OPERATOR_STATEMENT_EXPIRED);
    }
}

/// What a founding puts back goes into a group before its seed, as often as it takes. No entry of
/// that kind changes an organization that is there.
#[test]
fn an_organizations_records_are_put_back_only_before_its_seed() {
    use crate::system::cluster_version::Feature;
    let restore = |operator_time| SystemCmd::RestoreTenant {
        org: p("alice"),
        invites: Vec::new(),
        used_proofs: vec!["spent".into()],
        operator_time,
    };
    let (mut before, ..) = proven_cluster();
    let mut below = refounded_tenant(&before);
    let _as_before = below.run(restore(TAKEN)).unwrap();

    bring(&mut before, Feature::OperatorStatements);
    let mut founding = SystemMachine::new(
        "test".into(),
        crate::system::shard::ShardId::Tenant(p("alice")),
    );
    *founding.state.cluster_version = Some(Feature::OperatorStatements.since().into());
    for _ in 0..2 {
        let _again = founding.run(restore(TAKEN)).unwrap();
    }
    assert_eq!(*founding.state.operator_time, TAKEN);

    let mut m = refounded_tenant(&before);
    let had = *m.state.operator_time;
    let _refused = m.run(restore(u64::MAX)).unwrap_err();
    assert_eq!(*m.state.operator_time, had);
    assert!(!m.state.used_proofs.contains_key("spent"));
}
