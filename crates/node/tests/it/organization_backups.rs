//! An organization's backup holds only what a cluster founded again reads of it, and is written
//! only when that changed
//! ([Backups](https://calimero-network.github.io/core/protocol/operator/#backups)).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use calimero_client::types::OrgRole;
use calimero_client::Client;
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::backup::tenant_subject;
use calimero_node::system::SystemState;
use calimero_node::{testing, Node};
use serde_json::{json, Value};

use crate::harness::poll::{self, EVENTUALLY};
use crate::harness::{self, kv_wasm, signed_up, typed, wire, Cluster};
use crate::restore::{collect, found_again};

/// The `.snap` files of `subject` in `dir`, in order.
fn files(dir: &Path, subject: &str) -> Vec<String> {
    let listed = std::fs::read_dir(dir.join(subject)).unwrap().flatten();
    let names = listed.map(|e| e.file_name().into_string().unwrap());
    let mut names: Vec<String> = names.filter(|n| n.ends_with(".snap")).collect();
    names.sort();
    names
}

/// The name a system group's row starts with: its table's.
fn table(key: &[u8]) -> String {
    let name = key.iter().skip(1).take_while(|b| b.is_ascii_graphic());
    name.map(|b| char::from(*b)).collect()
}

async fn invite(alice: &Client, org: &str, pk: &mut SoftAuthenticator) -> Value {
    let role = typed(json!({ "role": "member" }));
    let made = alice.orgs().invite_create(org, role, Some(pk)).await;
    made.map(wire).unwrap()
}

/// `name`, signed up on node `at` with the invite `token`.
async fn joins(
    c: &Cluster,
    at: usize,
    name: &str,
    token: &str,
) -> Result<Client, Box<calimero_client::Error>> {
    let client = c.client(at);
    let mut pk = SoftAuthenticator::new("localhost", harness::ORIGIN);
    let up = client.sign_up_invited(&mut pk, name, Some(token)).await;
    up.map(|_| client).map_err(Box::new)
}

/// Every record of the system group and of `org`'s group, but those that tell one founding, or
/// one run of its groups, from another.
fn records(node: &Node, org: &str) -> BTreeMap<(bool, Vec<u8>), Vec<u8>> {
    const OF_ONE_FOUNDING: [&str; 8] = [
        "formed_groups",
        "founded_again",
        "founding",
        "founding_id",
        "group_voters",
        "mirrored",
        "nodes", // their addresses
        "root_through",
    ];
    let rows = |s: &SystemState| s.to_rows().unwrap();
    let of_org = node.sys_org(org, rows).into_iter().map(|r| (true, r));
    let all = (node.sys(rows).into_iter().map(|r| (false, r))).chain(of_org);
    all.filter(|(_, (k, _))| !OF_ONE_FOUNDING.contains(&table(k).as_str()))
        .map(|(of_org, (k, v))| ((of_org, k), v))
        .collect()
}

/// A cluster founded from an organization's small backup holds, record by record, what one founded
/// from its whole state of the same moment does; and nobody whose access had ended has it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_small_organization_backup_founds_the_cluster_its_whole_state_does() {
    let mut old = Cluster::start_dense(1).await;
    let node = Arc::clone(&old.nodes[0].as_ref().unwrap().node);
    let (alice, mut pk) = signed_up(&old, 0, "alice").await;
    let made = alice.orgs().create("Acme", None, None).await.unwrap();
    let org = made.org_id;
    let used = invite(&alice, &org, &mut pk).await;
    let token = |i: &Value| i["token"].as_str().unwrap().to_owned();
    let bob = joins(&old, 0, "bob", &token(&used)).await.unwrap();
    let (carol, _cpk) = signed_up(&old, 0, "carol").await;
    let id = |me: Value| me["accountId"].as_str().unwrap().to_owned();
    let bob_id = id(bob.auth().me().await.map(wire).unwrap());
    let carol_id = id(carol.auth().me().await.map(wire).unwrap());
    let orgs = || alice.orgs();
    let _in = orgs().set_member(&org, &carol_id, OrgRole::Member, Some(&mut pk));
    let _in = _in.await.unwrap();
    assert!(carol.orgs().get(&org, None, None).await.is_ok());
    let _out = orgs().remove_member(&org, &carol_id, Some(&mut pk)).await;
    let _out = _out.unwrap();
    let about = json!({ "logo": "acme.svg" });
    let _set = orgs().metadata(&org, about.clone()).await.unwrap();
    let title = json!({ "title": "Engineer" });
    let _set = orgs().member_metadata(&org, &bob_id, title).await.unwrap();
    let open = invite(&alice, &org, &mut pk).await;
    let keys =
        || -> BTreeSet<String> { node.sys_org(&org, |s| s.orgs.invites.keys().cloned().collect()) };
    let before = keys();
    let revoked = invite(&alice, &org, &mut pk).await;
    let key = keys().difference(&before).next().unwrap().clone();
    let _gone = orgs()
        .invite_revoke(&org, &key, Some(&mut pk))
        .await
        .unwrap();
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let app = json!({ "name": "kv", "bundle": bundle, "org": &org });
    let _app = alice.apps().create(typed(app)).await.unwrap();
    let label = |l: &str| typed(json!({ "label": l }));
    let live = alice.auth().apikey_create(label("live"), Some(&mut pk));
    let live = live.await.unwrap();
    let ended = alice.auth().apikey_create(label("ended"), Some(&mut pk));
    let ended = ended.await.unwrap();
    let _gone = alice.auth().apikey_revoke(&ended.key_id, Some(&mut pk));
    let _gone = _gone.await.unwrap();
    let proofs =
        |n: &Node| -> BTreeSet<String> { n.sys_org(&org, |s| s.used_proofs.keys().collect()) };
    let used_before = proofs(&node);
    assert!(!used_before.is_empty());

    // Its whole state, then its small backup, beside the same backups of every other group.
    let (dir, subject) = (
        node.config.backup_dir.clone().unwrap(),
        tenant_subject(&org),
    );
    testing::back_organizations_up_whole(&node.config.data_dir, true);
    let _report = node.backup_everything().await.unwrap();
    let (whole, small) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    collect(&dir, whole.path());
    let whole_files = files(&dir, &subject);
    std::fs::remove_dir_all(dir.join(&subject)).unwrap();
    testing::back_organizations_up_whole(&node.config.data_dir, false);
    let _report = node.backup_everything().await.unwrap();
    collect(whole.path(), small.path());
    std::fs::remove_dir_all(small.path().join(&subject)).unwrap();
    collect(&dir.join(&subject), &small.path().join(&subject));
    let small_files = files(small.path(), &subject);
    let index = |names: &[String]| names.last().unwrap()[..20].to_owned();
    assert_eq!(index(&small_files), index(&whole_files), "one moment");
    let bytes = |dir: &Path, names: &[String]| {
        let file = dir.join(&subject).join(names.last().unwrap());
        file.metadata().unwrap().len()
    };
    let (of_small, of_whole) = (
        bytes(small.path(), &small_files),
        bytes(whole.path(), &whole_files),
    );
    assert!(of_small * 2 < of_whole, "{of_small} of {of_whole} bytes");

    let name = old.name.clone();
    drop(node);
    old.stop(0).await;
    let from_whole = found_again(&name, whole.path()).await;
    let of = |c: &Cluster| {
        let node = Arc::clone(&c.nodes[0].as_ref().unwrap().node);
        move |org: &str| records(&node, org)
    };
    let seeded = |c: &Cluster| {
        c.nodes[0]
            .as_ref()
            .unwrap()
            .node
            .tenant_status(&org)
            .is_some()
    };
    let back = |c: &Cluster| {
        let node = &c.nodes[0].as_ref().unwrap().node;
        seeded(c)
            && node.sys_org(&org, |s| {
                s.orgs.records.contains_key(&org) && !s.orgs.invites.is_empty()
            })
    };
    poll::until(EVENTUALLY, "the organization is back", || back(&from_whole)).await;
    let want = of(&from_whole)(&org);
    let mut from_whole = from_whole;
    for i in 0..3 {
        from_whole.stop(i).await;
    }

    let new = found_again(&name, small.path()).await;
    poll::until(EVENTUALLY, "the organization is back", || back(&new)).await;
    let have = of(&new)(&org);
    let keys: BTreeSet<_> = want.keys().chain(have.keys()).collect();
    let differ = keys.iter().filter(|k| want.get(**k) != have.get(**k));
    let differ: Vec<_> = differ.map(|(of_org, k)| (*of_org, table(k))).collect();
    assert!(differ.is_empty(), "of the organization, table: {differ:?}");
    let node = &new.nodes[0].as_ref().unwrap().node;
    assert!(
        proofs(node).is_superset(&used_before),
        "a used proof is free"
    );

    let machine = new.client(0);
    machine.use_api_key(&live.key).await;
    let read = machine.orgs().get(&org, None, None).await.map(wire);
    assert_eq!(read.unwrap()["metadata"], about);
    machine.use_api_key(&ended.key).await;
    assert!(machine.auth().me().await.is_err(), "a revoked key is back");
    let members = node.sys_org(&org, |s| s.orgs.records[&org].members.clone());
    assert!(members.contains_key(&bob_id) && !members.contains_key(&carol_id));
    let e = joins(&new, 0, "dave", &token(&revoked)).await;
    assert!(e.is_err(), "a revoked invite is back");
    let e = joins(&new, 0, "dave", &token(&used)).await;
    assert!(e.is_err(), "a used invite is back");
    let _dave = joins(&new, 0, "dave", &token(&open)).await.unwrap();
}

/// An organization is backed up again once something changed that a founding reads of it, or a
/// day passed. Until then its backup stays the newest and good, at the index it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quiet_organization_keeps_its_backup_and_it_stays_good() {
    let c = Cluster::start_dense(1).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let dir = node.config.backup_dir.clone().unwrap();
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let me = alice.auth().me().await.map(wire).unwrap();
    let me = me["accountId"].as_str().unwrap().to_owned();
    let subject = tenant_subject(&org);
    let backed_up = || async {
        // A backup's name holds the second it was written in.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let _report = node.backup_everything().await.unwrap();
        let page = ops.ops().groups(None, None).await.map(wire).unwrap();
        let mut items = page["items"].as_array().unwrap().iter();
        let of = items.find(|g| g["key"] == org.as_str()).unwrap();
        assert_eq!(of["backup"]["good"], true, "{of}");
        let written = files(&dir, &subject);
        let newest: u64 = written.last().unwrap()[..20].parse().unwrap();
        assert_eq!(of["backup"]["index"], newest, "{of}");
        (
            written.len(),
            newest,
            node.tenant_status(&org).unwrap().applied,
        )
    };
    let (first, index, _) = backed_up().await;

    let title = json!({ "title": "Owner" });
    let _set = alice
        .orgs()
        .member_metadata(&org, &me, title)
        .await
        .unwrap();
    let (count, same, applied) = backed_up().await;
    assert_eq!((count, same), (first, index), "nothing a founding reads");
    assert!(applied > index);

    let made = invite(&alice, &org, &mut pk).await;
    let (count, at_invite, _) = backed_up().await;
    assert!(count == first + 1 && at_invite > index, "{made}");
    let set = alice
        .orgs()
        .metadata(&org, json!({ "logo": "a.svg" }))
        .await;
    let _set = set.unwrap();
    let (count, at_metadata, _) = backed_up().await;
    assert!(count == first + 2 && at_metadata > at_invite);

    testing::back_organizations_up_every(&node.config.data_dir, Duration::ZERO);
    let title = json!({ "title": "Founder" });
    let _set = alice
        .orgs()
        .member_metadata(&org, &me, title)
        .await
        .unwrap();
    let (count, later, _) = backed_up().await;
    assert!(count == first + 3 && later > at_metadata, "a day passed");
    let (count, same, _) = backed_up().await;
    assert_eq!((count, same), (first + 4, later), "at the same index");
}

/// Two nodes that back an organization up into one directory in the same second each keep their
/// backup, and one a node wrote for an operator leaves the newest unclear for one pass only.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn nodes_that_share_a_directory_keep_an_organizations_backups_apart_and_clear() {
    let shared = tempfile::tempdir().unwrap();
    let c = Cluster::start_with(3, |config| {
        config.backup_dir = Some(shared.path().to_owned());
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let made = alice.orgs().create("Acme", None, None).await.unwrap();
    let (org, subject) = (made.org_id.clone(), tenant_subject(&made.org_id));
    let me = alice.auth().me().await.map(wire).unwrap();
    let me = me["accountId"].as_str().unwrap().to_owned();
    let nodes: Vec<&Arc<Node>> = c.nodes.iter().flatten().map(|n| &n.node).collect();
    let leads = |n: &Node| n.tenant_status(&org).is_some_and(|s| s.is_leader);
    poll::until(EVENTUALLY, "a leader, and every copy", || {
        nodes.iter().any(|n| leads(n)) && nodes.iter().all(|n| n.tenant_status(&org).is_some())
    })
    .await;
    let leader = nodes.iter().position(|n| leads(n)).unwrap();
    // The last writes its first one below: what it wrote before would stand.
    let (other, last) = ((leader + 1) % 3, (leader + 2) % 3);
    let next_second = || tokio::time::sleep(Duration::from_millis(1100));

    let titled = |title: &'static str| {
        let title = json!({ "title": title });
        let set = alice.orgs().member_metadata(&org, &me, title);
        async { drop(set.await.unwrap()) }
    };
    // Through the organization's group, so its own rows are there before the first backup.
    titled("Owner").await;
    let both = tokio::join!(
        nodes[leader].backup_everything(),
        nodes[other].backup_everything()
    );
    let _reports = (both.0.unwrap(), both.1.unwrap());
    assert_eq!(files(shared.path(), &subject).len(), 2, "one hides another");

    let ops = c.client(leader);
    ops.use_api_key("ops-secret").await;
    let backup = || async {
        let page = ops.ops().groups(None, None).await.map(wire).unwrap();
        let mut items = page["items"].as_array().unwrap().iter();
        let of = items.find(|g| g["key"] == org.as_str()).unwrap();
        of["backup"].clone()
    };
    titled("Founder").await;
    next_second().await;
    // The leader's own, of rows that did not change, is behind the other node's from here.
    let _report = nodes[last].backup_everything().await.unwrap();
    let _report = nodes[leader].backup().await.unwrap();
    let found = backup().await;
    assert_eq!(found["reason"], "unclear", "{found}");
    next_second().await;
    let _report = nodes[leader].backup().await.unwrap();
    let found = backup().await;
    assert_eq!(found["good"], true, "{found}");
}
