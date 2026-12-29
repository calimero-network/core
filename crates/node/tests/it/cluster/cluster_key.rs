//! Founding a cluster: whose cluster key it runs on, and which nodes may found one
//! ([The cluster key](https://calimero-network.github.io/core/protocol/encryption/#the-cluster-key-k_c)).

use std::path::{Path, PathBuf};

use super::*;
use calimero_node::cluster_key::{self, Founding};
use calimero_node::testing::{self, cut_founding};
use calimero_node::{backup, recovery_disk, Config, Running};

/// Start the node on `config`. One refused on the same directory just before may hold its store open
/// for a moment.
async fn start(config: &Config) -> eyre::Result<Running> {
    let mut started = run(config.clone()).await;
    for _ in 0..100 {
        match &started {
            Err(e) if format!("{e:#}").contains("lock hold by current process") => {}
            _ => break,
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        started = run(config.clone()).await;
    }
    started
}

/// Why the node on `config` does not start.
async fn refusal(config: &Config) -> String {
    let e = start(config).await.err();
    format!("{:#}", e.expect("the node started"))
}

/// The configuration of a founder alone in cluster `name`, on `dir`.
fn founder(name: &str, dir: &std::path::Path) -> Config {
    let peers = [(1, format!("http://127.0.0.1:{}/", free_port()))].into();
    let mut config = node_config(1, &peers, dir);
    config.cluster = name.to_owned();
    config
}

/// Every file under `dir` with its bytes.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
        } else {
            let bytes = std::fs::read(&path).unwrap();
            let _new = out.insert(path, bytes);
        }
    }
    out
}

/// Write how `node` founds its cluster.
#[allow(clippy::disallowed_methods)] // written on a thread of its own
fn note_founding(node: &Running, how: Founding) {
    let engine = std::sync::Arc::clone(&node.node.engine);
    let noted = std::thread::spawn(move || engine.put_node_meta("founding", &how));
    noted.join().unwrap().unwrap();
}

async fn leads(node: &Running) {
    harness::poll::until(EVENTUALLY_DEADLINE, "it leads", || {
        node.node.system.status().is_leader
    })
    .await;
}

async fn past_genesis(node: &Running) {
    harness::poll::until(EVENTUALLY_DEADLINE, "genesis", || {
        !node.node.sys(cluster_key::is_being_founded)
    })
    .await;
}

/// The founding node makes a new cluster key.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founder_makes_a_new_cluster_key() {
    let c = Cluster::start_dense(1).await;
    let dir = tempfile::tempdir().unwrap();
    let config = founder(&c.name, dir.path());
    let other = run(config.clone()).await.unwrap();
    past_genesis(&other).await;
    let key = c.nodes[0].as_ref().unwrap().node.cluster_key();
    assert_ne!(other.node.cluster_key(), key);
    assert_ne!(key, &config.storage_key);
}

/// A node that was given the cluster key founds no cluster with it: started with `--bootstrap`
/// before it applied the system group it stops and says what to do, and started without it joins.
/// Once it joined, the flag changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_given_the_cluster_key_founds_no_cluster() {
    let mut c = Cluster::start_dense(3).await;
    let key = *c.nodes[0].as_ref().unwrap().node.cluster_key();
    let i = c
        .join_with(|cfg| calimero_node::testing::hold_raft(&cfg.public_url, 1, true))
        .await;
    c.stop(i).await;
    let mut config = founder(&c.name, c._dirs[i].path());
    config.node_id = 4;
    config.public_url.clone_from(&c.urls[i]);
    config.listen = config.public_url[7..]
        .trim_end_matches('/')
        .parse()
        .unwrap();
    config.peers = (1..).zip(c.urls.iter().cloned()).collect();
    let e = refusal(&config).await;
    assert!(e.contains("without --bootstrap"), "{e}");

    calimero_node::testing::hold_raft(&c.urls[i], 1, false);
    for bootstrap in [false, true] {
        config.bootstrap = bootstrap;
        let node = start(&config).await.unwrap();
        harness::poll::until(EVENTUALLY_DEADLINE, "it knows the cluster", || {
            node.node.sys(|s| s.fleet.nodes.len() == 4)
        })
        .await;
        assert_eq!(node.node.cluster_key(), &key);
        node.stop().await;
    }
}

/// With `--bootstrap` a data directory that holds a cluster key and no formed system group founds
/// nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_key_alone_founds_no_cluster() {
    let (dir, copy) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let config = founder(&harness::cluster_name(), dir.path());
    let node = run(config.clone()).await.unwrap();
    past_genesis(&node).await;

    let key = cluster_key::FILE;
    let _bytes = std::fs::copy(dir.path().join(key), copy.path().join(key)).unwrap();
    let e = refusal(&founder(&config.cluster, copy.path())).await;
    assert!(e.contains("empty data directory"), "{e}");
}

/// A founder stopped before its system group is formed founds its cluster once it is started again
/// with the options it had, and starts with no others: it has the only copy of its key.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founder_whose_group_is_not_formed_starts_only_to_found_its_cluster() {
    let recovery = tempfile::tempdir().unwrap();
    for recover_from in [None, Some(recovery.path().to_owned())] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = founder(&harness::cluster_name(), dir.path());
        config.recover_from.clone_from(&recover_from);
        cut_founding(dir.path(), Some(("noted", true)));
        let e = refusal(&config).await;
        assert!(e.contains("cut once noted"), "{e}");
        cut_founding(dir.path(), None);
        let key = std::fs::read(dir.path().join(cluster_key::FILE)).unwrap();

        let mut joining = config.clone();
        joining.bootstrap = false;
        joining.recover_from = None;
        let mut other_source = config.clone();
        other_source.recover_from = match recover_from {
            None => Some(recovery.path().to_owned()),
            Some(_) => None,
        };
        let mut from_backups = config.clone();
        from_backups.restore_from = Some(recovery.path().to_owned());
        for config in [joining, other_source, from_backups] {
            let e = refusal(&config).await;
            assert!(e.contains("--bootstrap again"), "{e}");
        }

        let node = start(&config).await.unwrap();
        leads(&node).await;
        if recover_from.is_none() {
            past_genesis(&node).await;
        }
        let kept = std::fs::read(dir.path().join(cluster_key::FILE)).unwrap();
        assert_eq!(kept, key);
        node.stop().await;
    }
}

/// A node gives the cluster key to no node before its own system group is formed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_whose_group_is_not_formed_gives_its_key_to_nobody() {
    let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
    let config = founder(&harness::cluster_name(), dirs[0].path());
    let node = run(config.clone()).await.unwrap();
    past_genesis(&node).await;
    node.stop().await;
    let key = cluster_key::FILE;
    let _bytes = std::fs::copy(dirs[0].path().join(key), dirs[1].path().join(key)).unwrap();

    let peers: BTreeMap<u64, String> = (1..=2)
        .map(|id| (id, format!("http://127.0.0.1:{}/", free_port())))
        .collect();
    let start = |id: u64| {
        let mut c = node_config(id, &peers, dirs[id as usize].path());
        c.cluster.clone_from(&config.cluster);
        c.bootstrap = false;
        run(c)
    };
    let holder = start(1).await.unwrap();
    // It asks every second.
    let asked = tokio::time::timeout(Duration::from_secs(5), start(2)).await;
    assert!(asked.is_err(), "it was given the key");
    assert!(!dirs[2].path().join(key).exists());
    holder.stop().await;
}

/// A store without the cluster key that opens it starts no node, with `--bootstrap` or without.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_store_without_its_cluster_key_starts_no_node() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = founder(&harness::cluster_name(), dir.path());
    std::fs::create_dir(calimero_log::store::store_path(dir.path())).unwrap();
    for bootstrap in [true, false] {
        config.bootstrap = bootstrap;
        let e = refusal(&config).await;
        assert!(e.contains("no cluster key to open it with"), "{e}");
    }
}

/// A founder restarted with `--bootstrap` still set opens the cluster it founded, and one that
/// waits for the operator's recovery (`--recover-from`) goes on waiting for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founder_restarted_with_its_flags_goes_on_with_its_cluster() {
    let recovery = tempfile::tempdir().unwrap();
    for recover_from in [None, Some(recovery.path().to_owned())] {
        let dir = tempfile::tempdir().unwrap();
        let mut config = founder(&harness::cluster_name(), dir.path());
        config.recover_from = recover_from;
        let mut key = None;
        for _ in 0..2 {
            let node = run(config.clone()).await.unwrap();
            harness::poll::until(EVENTUALLY_DEADLINE, "it leads", || {
                node.node.system.status().is_leader
            })
            .await;
            if config.recover_from.is_none() {
                past_genesis(&node).await;
            } else {
                assert!(node.node.sys(cluster_key::is_being_founded));
            }
            assert_eq!(
                node.node.cluster_key(),
                key.get_or_insert(*node.node.cluster_key())
            );
            node.stop().await;
        }
    }
}

/// The founder alone writes the genesis, also while another founding node leads the system group,
/// which writes nothing before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_genesis_is_the_founders_whichever_node_leads() {
    let peers: BTreeMap<u64, String> = (1..=3)
        .map(|id| (id, format!("http://127.0.0.1:{}/", free_port())))
        .collect();
    let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
    let name = harness::cluster_name();
    let start = |id: u64| {
        let mut config = node_config(id, &peers, dirs[id as usize - 1].path());
        config.cluster.clone_from(&name);
        run(config)
    };
    cut_founding(dirs[0].path(), Some(("genesis", false)));
    let (first, second, third) = tokio::join!(start(1), start(2), start(3));
    let nodes = [first.unwrap(), second.unwrap(), third.unwrap()];
    harness::poll::until(EVENTUALLY_DEADLINE, "the group formed", || {
        nodes.iter().all(|n| {
            let status = n.node.system.status();
            status.leader == Some(1) && status.voters.len() == 3 && n.node.system.applied() > 0
        })
    })
    .await;
    // Asked again while another leads: one ask may be lost, or lose to an election.
    harness::poll::eventually(EVENTUALLY_DEADLINE, "the second node leads", || async {
        for n in nodes.iter().filter(|n| n.node.system.status().is_leader) {
            let raft = n.node.system.raft();
            if n.node.config.node_id != 2 {
                raft.trigger().transfer_leader(2).await.unwrap();
            }
        }
        let leads = nodes[1].node.system.status().is_leader;
        leads.then_some(()).ok_or("not yet")
    })
    .await;
    // Several passes (one each 500 ms).
    tokio::time::sleep(Duration::from_secs(2)).await;
    for n in &nodes {
        assert!(n
            .node
            .sys(|s| cluster_key::is_being_founded(s) && s.cluster_version.is_none()));
    }

    assert!(!nodes[0].node.system.status().is_leader);
    cut_founding(dirs[0].path(), None);
    harness::poll::until(EVENTUALLY_DEADLINE, "every node has the genesis", || {
        nodes.iter().all(|n| {
            n.node
                .sys(|s| s.governance.is_some() && s.fleet.nodes.len() == 3)
        })
    })
    .await;
    harness::poll::until(EVENTUALLY_DEADLINE, "the founder noted it", || {
        nodes[0].node.founding().unwrap() == Some(Founding::Founded)
    })
    .await;
    assert_eq!(nodes[1].node.founding().unwrap(), None);
}

/// The leader of founding nodes none of which founds the cluster says how it is founded.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_without_a_founder_says_how_the_cluster_is_founded() {
    let dir = tempfile::tempdir().unwrap();
    let config = founder(&harness::cluster_name(), dir.path());
    cut_founding(dir.path(), Some(("genesis", false)));
    let node = run(config.clone()).await.unwrap();
    leads(&node).await;
    note_founding(&node, Founding::Founded);
    node.stop().await;
    cut_founding(dir.path(), None);

    let wait = Duration::from_secs(2);
    calimero_node::testing::unfounded_warning_after(dir.path(), wait);
    let started = std::time::Instant::now();
    let node = run(config).await.unwrap();
    let said = harness::poll::found(EVENTUALLY_DEADLINE, "it says so", || {
        calimero_node::testing::founding_warning(dir.path())
    })
    .await;
    assert!(said.contains("start the founder again"), "{said}");
    assert!(started.elapsed() >= wait);
    node.stop().await;
}

/// A founder stopped once the genesis applied, before it noted that, notes it when it starts again
/// and sends no other genesis.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founder_notes_an_applied_genesis_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let config = founder(&harness::cluster_name(), dir.path());
    cut_founding(dir.path(), Some(("genesis applied", false)));
    let node = run(config.clone()).await.unwrap();
    past_genesis(&node).await;
    assert_eq!(node.node.founding().unwrap(), Some(Founding::New));
    node.stop().await;

    // Held here, it would never note it.
    cut_founding(dir.path(), Some(("genesis", false)));
    let node = run(config).await.unwrap();
    harness::poll::until(EVENTUALLY_DEADLINE, "it noted it", || {
        node.node.founding().unwrap() == Some(Founding::Founded)
    })
    .await;
    cut_founding(dir.path(), None);
}

/// A founder that took its key from backups writes no genesis of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_from_backups_founds_no_new_cluster() {
    let (dir, backups) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut config = founder(&harness::cluster_name(), dir.path());
    let kept = backup::keep_cluster_key(backups.path(), "test", &config.storage_key, &[9; 32]);
    assert!(kept.unwrap());
    for restore_from in [Some(backups.path().to_owned()), None] {
        config.restore_from = restore_from;
        let node = run(config.clone()).await.unwrap();
        leads(&node).await;
        // Several passes (one each 500 ms).
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(node.node.cluster_key(), &[9; 32]);
        assert!(node.node.sys(cluster_key::is_being_founded));
        node.stop().await;
    }
}

/// A backup directory is one cluster's: another cluster backs up nothing
/// into it, and leaves it as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_backs_up_only_into_a_directory_of_its_own() {
    let backups = tempfile::tempdir().unwrap();
    let name = harness::cluster_name();
    let mut before = None;
    for _ in 0..2 {
        let dir = tempfile::tempdir().unwrap();
        let mut config = founder(&name, dir.path());
        config.backup_dir = Some(backups.path().to_owned());
        let node = run(config).await.unwrap();
        past_genesis(&node).await;
        let done = node.node.backup().await;
        match &before {
            None => assert!(done.is_ok(), "{done:?}"),
            Some(before) => {
                let e = format!("{:#}", done.expect_err("it backed up"));
                assert!(e.contains("empty directory of its own"), "{e}");
                assert_eq!(&files(backups.path()), before);
            }
        }
        node.stop().await;
        before = Some(files(backups.path()));
    }
}

/// A cluster founded again backs up into a new directory. The one it was backed up into before
/// holds newer system backups than it writes, and stays as it is, at every start.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_founded_again_backs_up_into_a_new_directory() {
    let [first, second, old, copy, new] = [(); 5].map(|()| tempfile::tempdir().unwrap());
    let mut config = founder(&harness::cluster_name(), first.path());
    config.backup_dir = Some(old.path().to_owned());
    let node = run(config.clone()).await.unwrap();
    past_genesis(&node).await;
    let entry = calimero_node::system::SystemCmd::UnbindInvite {
        invite_key: "none".to_owned(),
        org: "none".to_owned(),
    };
    // More entries than a founding writes.
    for _ in 0..100 {
        let _null = node.node.sys_write(&entry).await.unwrap();
    }
    let _written = node.node.backup().await.unwrap();
    node.stop().await;
    crate::restore::collect(old.path(), copy.path());
    let before = files(old.path());

    let mut config = founder(&config.cluster, second.path());
    config.backup_dir = Some(old.path().to_owned());
    for restore_from in [Some(copy.path().to_owned()), None] {
        config.restore_from = restore_from;
        let node = run(config.clone()).await.unwrap();
        past_genesis(&node).await;
        let done = node.node.backup().await;
        let e = format!("{:#}", done.expect_err("it backed up"));
        assert!(e.contains("give this node a new one"), "{e}");
        assert_eq!(files(old.path()), before);
        node.stop().await;
    }
    config.backup_dir = Some(new.path().to_owned());
    let node = run(config).await.unwrap();
    leads(&node).await;
    assert!(node.node.backup().await.unwrap().written > 0);
}

/// A founder takes only a recovery directory without recovery files, and leaves another as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founder_takes_an_empty_recovery_directory() {
    let recovery = tempfile::tempdir().unwrap();
    std::fs::create_dir(recovery.path().join("lost+found")).unwrap();
    let old = recovery.path().join("operator");
    std::fs::create_dir(&old).unwrap();
    let old = old.join(format!("system.1{}", recovery_disk::SUFFIX));
    std::fs::write(&old, b"old").unwrap();
    let before = files(recovery.path());

    let dir = tempfile::tempdir().unwrap();
    let mut config = founder(&harness::cluster_name(), dir.path());
    config.recovery_dir = Some(recovery.path().to_owned());
    let e = refusal(&config).await;
    assert!(e.contains("--recovery-dir"), "{e}");
    assert_eq!(files(recovery.path()), before);
    assert!(!dir.path().join(cluster_key::FILE).exists());

    std::fs::remove_file(old).unwrap();
    let node = start(&config).await.unwrap();
    past_genesis(&node).await;
    node.stop().await;
    // Its own files stop no restart.
    std::fs::write(recovery.path().join("operator/seg-a.b"), b"own").unwrap();
    past_genesis(&run(config).await.unwrap()).await;
}

/// A founder backs up into another directory than the one it is founded from, however the two are
/// written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founder_backs_up_into_another_directory_than_it_is_founded_from() {
    let (dir, backups) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut config = founder(&harness::cluster_name(), dir.path());
    let kept = backup::keep_cluster_key(backups.path(), "test", &config.storage_key, &[9; 32]);
    assert!(kept.unwrap());
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(backups.path(), &link).unwrap();
    config.restore_from = Some(backups.path().to_owned());
    for same in [backups.path().to_owned(), backups.path().join(""), link] {
        config.backup_dir = Some(same);
        let e = refusal(&config).await;
        assert!(e.contains("--backup-dir"), "{e}");
        assert!(!dir.path().join(cluster_key::FILE).exists());
    }

    // The same at a later start: it keeps --restore-from until every app is restored.
    config.backup_dir = Some(dir.path().join("backups"));
    let node = start(&config).await.unwrap();
    leads(&node).await;
    node.stop().await;
    config.backup_dir = Some(backups.path().to_owned());
    let e = refusal(&config).await;
    assert!(e.contains("--backup-dir"), "{e}");
}

/// A node is founded from backups or from a recovery disk, never both.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_is_founded_again_from_one_source() {
    let (dir, backups) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut config = founder(&harness::cluster_name(), dir.path());
    let kept = backup::keep_cluster_key(backups.path(), "test", &config.storage_key, &[9; 32]);
    assert!(kept.unwrap());
    config.restore_from = Some(backups.path().to_owned());
    config.recover_from = Some(backups.path().to_owned());
    let e = refusal(&config).await;
    assert!(e.contains("not both"), "{e}");
    assert!(!dir.path().join(cluster_key::FILE).exists());
}

/// A node that noted how it founds a cluster and never formed the system group founds none: it
/// joins the cluster that runs on its key, and does its share there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_formed_no_system_group_joins_as_any_other() {
    let c = Cluster::start_dense(3).await;
    let key = *c.nodes[0].as_ref().unwrap().node.cluster_key();
    let (dir, backups) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut config = founder(&c.name, dir.path());
    config.node_id = 4;
    config.peers = (1..)
        .zip(c.urls.iter().cloned().chain([config.public_url.clone()]))
        .collect();
    let kept = backup::keep_cluster_key(backups.path(), "test", &config.storage_key, &key);
    assert!(kept.unwrap());
    config.restore_from = Some(backups.path().to_owned());
    cut_founding(dir.path(), Some(("noted", true)));
    let e = refusal(&config).await;
    assert!(e.contains("cut once noted"), "{e}");
    cut_founding(dir.path(), None);

    config.bootstrap = false;
    config.restore_from = None;
    let node = start(&config).await.unwrap();
    let _registered = ops_at(&c, 0)
        .await
        .ops()
        .register_node(
            4,
            &config.public_url,
            Some(""),
            None,
            None,
            Some(&harness::operator_sign),
        )
        .await
        .unwrap();
    harness::poll::until(EVENTUALLY_DEADLINE, "it hosts the session groups", || {
        !node.node.session_voters().is_empty()
    })
    .await;
    node.stop().await;
}

/// Node `id`, new on an empty directory and on `release`, that asks the node at `asked` alone.
fn replacement(c: &Cluster, id: u64, dir: &Path, asked: u64, release: Option<&str>) -> Config {
    let url = |id: u64| (id, c.urls[id as usize - 1].clone());
    let mut config = node_config(id, &[url(id), url(asked)].into(), dir);
    config.cluster.clone_from(&c.name);
    config.bootstrap = false;
    config.tee_release = release.map(str::to_owned);
    config
}

fn system_leader(c: &Cluster) -> u64 {
    let leads = |r: &Running| r.node.system.status().is_leader;
    let leader = c.nodes.iter().position(|n| n.as_ref().is_some_and(leads));
    leader.unwrap() as u64 + 1
}

/// What the node at `asked` answers a request for the cluster key for node `id`.
async fn ask_for_key(c: &Cluster, asked: u64, id: u64) -> Box<Error> {
    let request = cluster_key::Request {
        cluster: c.name.clone(),
        node: id,
        token: hex::encode([1; 32]),
    };
    let request = Request::new(Method::POST, "internal/cluster-key")
        .json(serde_json::to_value(request).unwrap());
    let answer = c.client(asked as usize - 1).transport().json(request).await;
    Box::new(answer.expect_err("the token is not the waiting node's"))
}

/// A giver behind the system group's leader gives the cluster key to no node, on its own release or
/// another approved one, and says to ask again. It asks again for a leader that does not answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_giver_that_is_behind_gives_no_cluster_key() {
    let mut c = Cluster::start_dense(3).await;
    let gone = c.join().await as u64 + 1;
    let leader = system_leader(&c);
    let giver = (1..=3).find(|id| *id != leader).unwrap();
    let giver_dir = c._dirs[giver as usize - 1].path().to_owned();
    calimero_log::testing::hold_apply(&giver_dir, calimero_node::node::SYSTEM_GROUP);
    super::removal::remove(&c, leader, gone).await.unwrap();
    c.stop(gone as usize - 1).await;
    let knows = |c: &Cluster| {
        let node = &c.nodes[giver as usize - 1].as_ref().unwrap().node;
        node.key_recipient_addr(gone).is_none()
    };
    assert!(!knows(&c), "the giver is not behind");

    for release in [None, Some("2.0.0")] {
        let dir = tempfile::tempdir().unwrap();
        let config = replacement(&c, gone, dir.path(), giver, release);
        let waiting = tokio::spawn(async move { start(&config).await });
        let health = format!("{}health", c.urls[gone as usize - 1]);
        harness::poll::eventually(EVENTUALLY_DEADLINE, "it waits for the key", || {
            reqwest::get(&health)
        })
        .await;
        let e = ask_for_key(&c, giver, gone).await;
        let given = dir.path().join(cluster_key::FILE).exists();
        assert!(!given, "it was given the key: {release:?}");
        assert!(e.to_string().contains("not caught up"), "{release:?}: {e}");
        assert!(!knows(&c), "the giver is not behind");

        waiting.abort();
        let _aborted = waiting.await;
    }

    let giver_node = &c.nodes[giver as usize - 1].as_ref().unwrap().node;
    giver_node.set_system_outage(true);
    let (e, ()) = tokio::join!(ask_for_key(&c, giver, gone), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        calimero_log::testing::release_apply(&giver_dir, calimero_node::node::SYSTEM_GROUP);
        giver_node.set_system_outage(false);
    });
    assert!(e.to_string().contains("not a node of this cluster"), "{e}");
}

/// The giver looks a node up again once it attested it. Requests that wait there keep no
/// other from being attested, up to the most a node holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_a_registered_node_gets_the_cluster_key() {
    let mut c = Cluster::start_dense(3).await;
    let gone = c.join().await as u64 + 1;
    let leader = system_leader(&c);
    let url = &c.urls[leader as usize - 1];
    testing::hold_key_requests(url, true);
    let waiting = |count: usize| {
        harness::poll::until(EVENTUALLY_DEADLINE, "they are attested", move || {
            testing::key_requests_waiting(url) == count
        })
    };
    let most = calimero_node::api::MAX_HELD_KEY_REQUESTS;
    let (c, waiting) = (&c, &waiting);
    let asked = (0..most).map(|before| async move {
        waiting(before).await;
        ask_for_key(c, leader, gone).await
    });
    let (refusals, ()) = tokio::join!(futures_util::future::join_all(asked), async {
        waiting(most).await;
        let e = ask_for_key(c, leader, gone).await;
        assert_eq!(e.code(), Some("BUSY"), "{e}");
        super::removal::remove(c, leader, gone).await.unwrap();
        testing::hold_key_requests(url, false);
    });
    for e in refusals {
        assert!(e.to_string().contains("not a node of this cluster"), "{e}");
    }
}

/// Only a node of the cluster gives the cluster key.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_a_node_of_the_cluster_gives_the_cluster_key() {
    let mut c = Cluster::start_dense(3).await;
    let giver = c.join().await as u64 + 1;
    let gone = c.join().await as u64 + 1;
    let leader = system_leader(&c);
    super::removal::remove(&c, leader, giver).await.unwrap();
    super::removal::remove(&c, leader, gone).await.unwrap();
    let node = &c.nodes[giver as usize - 1].as_ref().unwrap().node;
    assert!(node.key_recipient_addr(gone).is_some(), "it heard of it");
    let e = ask_for_key(&c, giver, gone).await;
    assert_eq!(e.code(), Some("NODE_REMOVED"), "{e}");
}

/// A giver that leads the system group and has not applied what the cluster committed says to ask
/// again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_that_is_behind_what_it_committed_gives_no_cluster_key() {
    let mut c = Cluster::start_dense(3).await;
    let gone = c.join().await as u64 + 1;
    let node = |id: u64| &c.nodes[id as usize - 1].as_ref().unwrap().node;
    let leader = system_leader(&c);
    super::removal::drain(&c, leader, gone).await;
    let dir = c._dirs[leader as usize - 1].path();
    calimero_log::testing::hold_apply(dir, calimero_node::node::SYSTEM_GROUP);
    let struck = harness::poll::until(EVENTUALLY_DEADLINE, "the others know", || {
        let mut others = (1..=3).filter(|id| *id != leader);
        others.all(|id| node(id).key_recipient_addr(gone).is_none())
    });
    tokio::select! {
        _ = super::removal::strike(&c, leader, gone) => panic!("the leader applied it"),
        () = struck => {}
    }
    assert!(node(leader).system.status().is_leader);
    assert!(node(leader).key_recipient_addr(gone).is_some());
    let e = ask_for_key(&c, leader, gone).await;
    assert!(e.to_string().contains("not caught up"), "{e}");
    calimero_log::testing::release_apply(dir, calimero_node::node::SYSTEM_GROUP);
}

/// Only a founder whose system group had no leader yet goes by its own state at once: not one started
/// again without the others, though it did not note that its cluster is founded.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_founder_awaits_the_first_leader_only_until_there_was_one() {
    let peers: BTreeMap<u64, String> = (1..=3)
        .map(|id| (id, format!("http://127.0.0.1:{}/", free_port())))
        .collect();
    let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
    let name = harness::cluster_name();
    let config = |id: u64| {
        let mut config = node_config(id, &peers, dirs[id as usize - 1].path());
        config.cluster.clone_from(&name);
        config
    };
    let founder = run(config(1)).await.unwrap();
    // Several elections it cannot win.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(founder.node.awaits_the_first_leader());
    note_founding(&founder, Founding::Founded);
    assert!(!founder.node.awaits_the_first_leader());
    note_founding(&founder, Founding::New);
    let (second, third) = tokio::join!(run(config(2)), run(config(3)));
    for joined in [second.unwrap(), third.unwrap()] {
        past_genesis(&joined).await;
        assert!(!joined.node.awaits_the_first_leader());
        joined.stop().await;
    }
    past_genesis(&founder).await;
    founder.stop().await;

    // Held there, it does not note it again.
    cut_founding(dirs[0].path(), Some(("genesis applied", false)));
    let founder = start(&config(1)).await.unwrap();
    note_founding(&founder, Founding::New);
    assert!(founder.node.system.status().leader.is_none());
    assert!(!founder.node.awaits_the_first_leader());
    cut_founding(dirs[0].path(), None);
    founder.stop().await;
}

/// The last node of a cluster without a majority gives the cluster key to the replacement that
/// restores the majority.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_without_a_majority_gives_the_cluster_key_to_a_replacement() {
    let mut c = Cluster::start_dense(3).await;
    let key = *c.nodes[0].as_ref().unwrap().node.cluster_key();
    c.stop(1).await;
    c.stop(2).await;
    let giver = &c.nodes[0].as_ref().unwrap().node;
    assert!(!giver.sys_fresh().await, "a majority answers");

    let dir = tempfile::tempdir().unwrap();
    let config = replacement(&c, 2, dir.path(), 1, None);
    let node = tokio::time::timeout(EVENTUALLY_DEADLINE, start(&config))
        .await
        .expect("it is given the key")
        .unwrap();
    assert_eq!(node.node.cluster_key(), &key);
    node.stop().await;
}
