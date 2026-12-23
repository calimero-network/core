//! The connections a node takes, on a node that serves
//! ([limits](https://calimero-network.github.io/core/protocol/limits/#node-limits)).

use std::time::Duration;

use crate::common;
use calimero_client::Request;
use calimero_node::connections::Shares;
use common::{signed_up, typed, Cluster};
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

/// Whether a newcomer is soon served, or refused, as `wanted` says.
async fn healthy(at: &str, wanted: bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        let answer = answered(&mut sent(at, HEALTH).await).await;
        if answer.starts_with(if wanted {
            "HTTP/1.1 200"
        } else {
            "HTTP/1.1 503"
        }) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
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
        let mut held = sent(
            &at,
            &format!(
                "POST /internal/raft HTTP/1.1\r\nhost: n\r\ncontent-type: application/json\r\n\
                 {header}\r\ncontent-length: 99\r\n\r\npart"
            ),
        )
        .await;
        assert!(healthy(&at, !kept).await, "{header}: a newcomer's place");
        drop(held.shutdown().await);
        drop(held);
        assert!(healthy(&at, true).await, "{header}: its place again");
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
    let (mut streams, mut watches) = (Vec::new(), Vec::new());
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
                    streams.len() + watches.len() < 32,
                    "an empty stream, not a refusal"
                ),
            }
        };
        assert_eq!(refused.code(), Some("UNAVAILABLE"), "{watched}: {refused}");
        let path = format!("apps/{app}/events");
        let again = Request::new(Method::GET, path).query("watch", watched.to_string());
        let refused = alice.transport().send(again).await.unwrap();
        assert_eq!(refused.status().as_u16(), 503);
        assert_eq!(refused.headers()["retry-after"], "1");
    }
    drop((held, streams, watches));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _served_again = alice.events(&app, 0).await.expect("room again");
}
