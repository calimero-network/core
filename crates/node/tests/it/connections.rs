//! The connections a node takes, on a node that serves
//! ([limits](https://calimero-network.github.io/core/protocol/limits/#node-limits)).

use std::future::Future;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use crate::common;
use calimero_client::Request;
use calimero_node::connections::Shares;
use common::{operator_sign, signed_up, typed, Cluster};
use reqwest::Method;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

fn address(c: &Cluster, i: usize) -> String {
    let url: reqwest::Url = c.urls[i].parse().unwrap();
    format!("127.0.0.1:{}", url.port().unwrap())
}

async fn sent(at: &str, request: &str) -> TcpStream {
    let mut io = TcpStream::connect(at).await.unwrap();
    io.write_all(request.as_bytes()).await.unwrap();
    io
}

/// The start of what the node answers on `io`, empty if it closed the connection.
async fn answered(io: &mut TcpStream) -> String {
    let mut got = vec![0; 4096];
    let n = tokio::time::timeout(Duration::from_secs(10), io.read(&mut got))
        .await
        .expect("an answer or the end")
        .unwrap_or(0);
    String::from_utf8_lossy(&got[..n]).into_owned()
}

const HEALTH: &str = "GET /health HTTP/1.1\r\nhost: n\r\n\r\n";

/// Connections that asked once and stay, `n` of them.
async fn clients(at: &str, n: usize) -> Vec<TcpStream> {
    let mut held = Vec::new();
    for _ in 0..n {
        let mut io = sent(at, HEALTH).await;
        let _whatever = answered(&mut io).await;
        held.push(io);
    }
    held
}

/// Whether a newcomer is served.
async fn healthy(at: &str) -> bool {
    let answer = answered(&mut sent(at, HEALTH).await).await;
    answer.starts_with("HTTP/1.1 200")
}

/// Whether a newcomer that is no peer is told to come back.
async fn refused(at: &str) -> bool {
    let ask = "GET /auth/me HTTP/1.1\r\nhost: n\r\n\r\n";
    let answer = answered(&mut sent(at, ask).await).await;
    answer.starts_with("HTTP/1.1 503") && answer.contains("retry-after: 1\r\n")
}

async fn soon<F: Future<Output = bool>>(what: &str, holds: impl Fn() -> F) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !holds().await {
        assert!(Instant::now() < deadline, "not in time: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_a_peer_or_the_operator_keeps_a_reserved_connection() {
    let c = Cluster::start_with(1, |cfg| {
        // So that a plain peer request reaches the route, which waits for its body.
        cfg.sealed_required = false;
        let shares = Shares {
            clients: 1,
            reserved: 1,
        };
        calimero_node::testing::connection_shares(&cfg.data_dir, shares);
    })
    .await;
    let at = address(&c, 0);
    let _client = clients(&at, 1).await;
    let secret = c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .cluster_secret()
        .to_owned();
    for (header, kept) in [
        (format!("x-cluster-auth: {secret}"), true),
        ("x-cluster-auth: another".to_owned(), false),
        ("authorization: Bearer ops-secret".to_owned(), true),
        ("authorization: Bearer another".to_owned(), false),
    ] {
        // Its body never ends, so the request holds the connection.
        let request = format!(
            "POST /internal/raft HTTP/1.1\r\nhost: n\r\ncontent-type: application/json\r\n\
             {header}\r\ncontent-length: 99\r\n\r\npart"
        );
        let mut held = sent(&at, &request).await;
        if kept {
            // A newcomer that comes before the proof is judged takes the place: ask again then.
            let deadline = Instant::now() + Duration::from_secs(10);
            while healthy(&at).await {
                assert!(Instant::now() < deadline, "{header}: not kept");
                held = sent(&at, &request).await;
            }
        } else {
            assert!(healthy(&at).await, "{header}: a newcomer's place");
            assert_eq!(answered(&mut held).await, "", "{header}: its place is gone");
        }
        drop(held.shutdown().await);
        drop(held);
        soon("a place comes free", || healthy(&at)).await;
    }
}

/// The operator's change of the clients' share, on a connection of its own.
async fn set_client_connections(c: &Cluster, most: u32) {
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let change = typed(json!({ "maxClientConnectionsPerNode": most }));
    let _set = (ops.ops().quotas_set(change, Some(&operator_sign)))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_operator_changes_the_clients_share_of_a_running_node() {
    const HELD: usize = 8;
    let c = Cluster::start_with(1, |cfg| cfg.sealed_required = false).await;
    let at = address(&c, 0);
    let mut held = clients(&at, HELD).await;
    assert!(!refused(&at).await, "the default share has room");

    set_client_connections(&c, 2).await;
    soon("more are open than it takes", || refused(&at)).await;
    for io in &mut held {
        io.write_all(HEALTH.as_bytes()).await.unwrap();
        assert!(answered(io).await.starts_with("HTTP/1.1 200"), "kept open");
    }

    // The clients' share is full, so the operator comes in on the reserve.
    set_client_connections(&c, 64).await;
    soon("room again", || async { !refused(&at).await }).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_changed_share_outlives_a_restart() {
    let mut c = Cluster::start_with(1, |cfg| cfg.sealed_required = false).await;
    set_client_connections(&c, 2).await;
    c.restart(0, |_| {}).await;
    let at = address(&c, 0);
    let _held = clients(&at, 2).await;
    soon("the share is still 2", || refused(&at)).await;
}

/// A reader of the system state keeps the next apply waiting, and each later reader behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_connection_is_taken_while_the_system_state_cannot_be_read() {
    let c = Cluster::start_with(1, |cfg| cfg.sealed_required = false).await;
    let at = address(&c, 0);
    let node = || Arc::clone(&c.nodes[0].as_ref().unwrap().node);
    let (release, held) = mpsc::channel::<()>();
    let (reading, begun) = mpsc::channel();
    let reader = std::thread::spawn({
        let node = node();
        move || {
            node.sys(|_| {
                reading.send(()).unwrap();
                let _released = held.recv();
            });
        }
    });
    begun.recv().unwrap();
    let change = set_client_connections(&c, 64);
    let served = async {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline, "the change never came to apply");
            let (read, done) = mpsc::channel();
            let node = node();
            drop(std::thread::spawn(move || {
                node.sys(|_| ());
                let _told = read.send(());
            }));
            tokio::time::sleep(Duration::from_millis(200)).await;
            if done.try_recv().is_err() {
                break;
            }
        }
        let served = tokio::time::timeout(Duration::from_secs(5), healthy(&at)).await;
        drop(release);
        served
    };
    let ((), served) = tokio::join!(change, served);
    reader.join().unwrap();
    assert_eq!(served, Ok(true), "a new connection waits for the state");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_serving_all_the_requests_it_takes_says_when_to_ask_again() {
    let c = Cluster::start_with(1, |cfg| {
        cfg.sealed_required = false;
        cfg.max_inflight_requests = 1;
    })
    .await;
    let at = address(&c, 0);
    // Its body never ends, so it is being served from its head on. It and the ask go on two
    // connections, so the ask may take the one slot first and turn it away: then it is sent
    // again, into the slot the ask left.
    const SERVED: &str = "POST /auth/passkey/register/begin HTTP/1.1\r\nhost: n\r\n\
                          content-type: application/json\r\ncontent-length: 99\r\n\r\npart";
    let mut served = sent(&at, SERVED).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let ask = "GET /auth/me HTTP/1.1\r\nhost: n\r\n\r\n";
        let refused = answered(&mut sent(&at, ask).await).await;
        if refused.starts_with("HTTP/1.1 503") {
            assert!(refused.contains("retry-after: 1\r\n"), "{refused}");
            assert!(refused.contains("serving as many requests"), "{refused}");
            break;
        }
        assert!(Instant::now() < deadline, "{refused}");
        let mut got = [0; 16];
        let turned_away =
            tokio::time::timeout(Duration::from_millis(100), served.read(&mut got)).await;
        if turned_away.is_ok() {
            served = sent(&at, SERVED).await;
        }
    }
}

/// A stream a node relays for its client takes no place of the replicas' reserve, and the client
/// is told, rather than given an empty stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_relayed_stream_a_full_replica_refuses_is_refused_to_the_client() {
    const CLIENTS: usize = 48;
    let c = Cluster::start_with(3, |cfg| {
        cfg.replicas = 2;
        let shares = Shares {
            clients: CLIENTS,
            reserved: 64,
        };
        calimero_node::testing::connection_shares(&cfg.data_dir, shares);
    })
    .await;
    let (owner, mut pk) = signed_up(&c, 0, "alice").await;
    let bundle = (owner.packages())
        .bundle_put(common::component("fixture-kv"))
        .await
        .unwrap()
        .hash;
    let app = (owner.apps())
        .create(typed(json!({ "name": "kv", "bundle": bundle })))
        .await
        .unwrap()
        .app_id;
    let hosts = |i: &usize| c.nodes[*i].as_ref().unwrap().node.hosted(&app).is_some();
    let mut outsider = None;
    for _ in 0..100 {
        let without: Vec<usize> = (0..3).filter(|i| !hosts(i)).collect();
        if let ([one], Some(_)) = (&without[..], c.app_leader(&app)) {
            outsider = Some(*one);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let outsider = outsider.expect("the app settles on two replicas");
    let alice = c.client(outsider);
    let _session = alice.sign_in(&mut pk).await.unwrap();
    let _open = alice.events(&app, 0).await.expect("the replicas have room");

    let mut held = Vec::new();
    for i in (0..3).filter(|i| *i != outsider) {
        held.push(clients(&address(&c, i), CLIENTS).await);
    }
    // Held to the end: a closed one leaves its connection to the next.
    let (mut streams, mut watches, mut raw) = (Vec::new(), Vec::new(), Vec::new());
    for watched in [false, true] {
        // The first ones may go over connections the outsider had open.
        let refused = loop {
            let opened = if watched {
                (alice.watch_stream(&app, None).await).map(|s| watches.push(s))
            } else {
                (alice.events(&app, 0).await).map(|s| streams.push(s))
            };
            match opened {
                Err(e) => break e,
                Ok(()) => assert!(
                    streams.len() + watches.len() + raw.len() < 32,
                    "an empty stream, not a refusal"
                ),
            }
        };
        assert_eq!(refused.code(), Some("UNAVAILABLE"), "{watched}: {refused}");
        let path = format!("apps/{app}/events");
        // One of the outsider's connections may be free again since.
        let refused = loop {
            let again = Request::new(Method::GET, &path).query("watch", watched.to_string());
            let answer = alice.transport().send(again).await.unwrap();
            if answer.status().as_u16() != 200 {
                break answer;
            }
            raw.push(answer);
            assert!(
                streams.len() + watches.len() + raw.len() < 32,
                "an empty stream, not a refusal"
            );
        };
        assert_eq!(refused.status().as_u16(), 503);
        assert_eq!(refused.headers()["retry-after"], "1");
    }
    drop((held, streams, watches, raw));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _served_again = alice.events(&app, 0).await.expect("room again");
}
