//! A node whose disk large files keep busy goes on leading its groups.
//!
//! Ignored: node 1 needs a volume as slow as a cloud node's (`scripts/capped-volume.sh`), named in
//! `DISK`, its speed in `DISK_MIB`; the other two nodes keep their stores in `OTHER_DISK`, in memory. `e2e.yml` runs it nightly.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use calimero_log::{
    testing, BoxFuture, Config, Engine, Group, GroupId, Machine, NodeId, Proposal, RpcRequest,
    RpcResponse, StateTx, Transport,
};
use ring::rand::{SecureRandom, SystemRandom};

const KEY: [u8; 32] = [5; 32];
/// Node 1's alone: its state is what the large files hold.
const LARGE: GroupId = 1;
/// On three nodes, led by node 1.
const SMALL: GroupId = 2;
const MIB: usize = 1024 * 1024;
const STATE_MIB: u64 = 900;
/// Without the steady writes, node 1 lost its lead within a minute in every run.
const FLOOD: Duration = Duration::from_secs(120);
const FORMED: Duration = Duration::from_secs(60);

/// A command names a row; the row is 1 MiB of random bytes, which no codec makes smaller.
struct Rows;

impl Machine for Rows {
    fn apply(&mut self, _index: u64, command: &[u8], state: &mut StateTx<'_>) -> Vec<u8> {
        let mut row = vec![0; MIB];
        SystemRandom::new().fill(&mut row).unwrap();
        state.put(command.to_vec(), row);
        Vec::new()
    }

    fn snapshot(&self) -> eyre::Result<Vec<u8>> {
        Ok(Vec::new())
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        Ok(())
    }
}

/// Keeps nothing: only its log reaches the disk.
struct Nothing;

impl Machine for Nothing {
    fn apply(&mut self, _index: u64, _command: &[u8], _state: &mut StateTx<'_>) -> Vec<u8> {
        Vec::new()
    }

    fn snapshot(&self) -> eyre::Result<Vec<u8>> {
        Ok(Vec::new())
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        Ok(())
    }
}

type Engines = Arc<RwLock<HashMap<NodeId, Arc<Engine>>>>;

struct Net(Engines);

impl Transport for Net {
    fn send(
        &self,
        to: NodeId,
        _addr: String,
        group: GroupId,
        req: RpcRequest,
    ) -> BoxFuture<Result<RpcResponse, String>> {
        let engine = self.0.read().unwrap().get(&to).cloned();
        Box::pin(async move { Ok(engine.ok_or("not started")?.handle_rpc(group, req).await) })
    }
}

async fn put<M: Machine>(group: &Group<M>, command: Vec<u8>) -> bool {
    let append = |_m: &M, _applied| Proposal::Append(command.clone());
    group.propose(append, testing::soon()).await.is_ok()
}

fn volume(var: &str) -> PathBuf {
    std::env::var_os(var)
        .unwrap_or_else(|| panic!("{var} names no directory"))
        .into()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the volume of scripts/capped-volume.sh"]
async fn a_leader_whose_disk_large_files_keep_busy_keeps_its_lead() {
    let speed: f64 = std::env::var("DISK_MIB").unwrap().parse().unwrap();
    let engines = Engines::default();
    let mut nodes = BTreeMap::new();
    for id in 1..=3 {
        let dir = volume(if id == 1 { "DISK" } else { "OTHER_DISK" }).join(id.to_string());
        let net = Arc::new(Net(Arc::clone(&engines)));
        let engine = Engine::open(id, &dir, &KEY, net, Config::default()).unwrap();
        let group = engine.start_group(SMALL, Nothing).await.unwrap();
        let _new = nodes.insert(id, (Arc::clone(&engine), group));
        let _new = engines.write().unwrap().insert(id, engine);
    }
    let small = Arc::clone(&nodes[&1].1);
    let large = nodes[&1].0.start_group(LARGE, Rows).await.unwrap();
    large.initialize([(1, "n1".into())].into()).await.unwrap();
    small
        .initialize((1..=3).map(|id| (id, format!("n{id}"))).collect())
        .await
        .unwrap();

    let row = |n: u64| (n % STATE_MIB).to_be_bytes().to_vec();
    let formed = Instant::now();
    while !put(&large, row(0)).await {
        assert!(formed.elapsed() < FORMED, "the large group has no leader");
    }
    for n in 1..STATE_MIB {
        assert!(put(&large, row(n)).await, "row {n}");
    }
    while !small.status().is_leader {
        assert!(formed.elapsed() < FORMED * 5, "node 1 never led");
        if let Some((_, group)) = nodes.values().find(|(_, g)| g.status().is_leader) {
            let _asked = group.hand_lead_to(1).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let term = small.status().term;
    let done = Arc::new(AtomicBool::new(false));
    // Both groups are written to all the time, as a node's are.
    let writes = tokio::spawn({
        let (small, done) = (Arc::clone(&small), Arc::clone(&done));
        async move {
            let (mut written, mut slowest) = (0_u64, Duration::ZERO);
            while !done.load(Ordering::Relaxed) {
                let at = Instant::now();
                written += u64::from(put(&small, vec![7; 4096]).await);
                slowest = slowest.max(at.elapsed());
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            (written, slowest)
        }
    });
    let rewrites = tokio::spawn({
        let (large, done) = (Arc::clone(&large), Arc::clone(&done));
        async move {
            let mut n = 0;
            while !done.load(Ordering::Relaxed) {
                let _written = put(&large, row(n)).await;
                n += 1;
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
        }
    });

    let start = Instant::now();
    let mut files = Vec::new();
    while start.elapsed() < FLOOD {
        let at = Instant::now();
        let _file = large.sealed_snapshot(FLOOD).await.unwrap();
        files.push(at.elapsed().as_secs_f64());
    }
    done.store(true, Ordering::Relaxed);
    let (written, slowest) = writes.await.unwrap();
    rewrites.await.unwrap();
    eprintln!("state files took {files:.1?} s; {written} small writes, the slowest {slowest:.1?}");

    let fastest = files.iter().copied().fold(f64::INFINITY, f64::min);
    let least = f64::from(u32::try_from(STATE_MIB).unwrap()) / speed;
    assert!(
        fastest >= least,
        "the volume is not capped: a file took {fastest:.1} s"
    );
    // A lead lost and won again shows as a later term.
    for (id, (_, group)) in &nodes {
        let now = group.status();
        assert_eq!(
            (now.leader, now.term),
            (Some(1), term),
            "as node {id} knows"
        );
    }
}
