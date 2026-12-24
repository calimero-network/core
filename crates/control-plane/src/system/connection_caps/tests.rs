//! Tests of the connection caps' defaults, of what a stored row keeps and of what is refused.

use serde_json::json;

use super::*;

const PROXY_PORTS: u32 = 28_232; // Linux's default range of source ports

fn check(clients: u32, reserved: u32) -> Result<(), String> {
    Quotas {
        max_client_connections_per_node: clients,
        max_reserved_connections_per_node: reserved,
        ..Quotas::default()
    }
    .check_connection_caps()
}

#[test]
fn a_cap_out_of_its_range_is_refused_by_name() {
    for (clients, reserved, named) in [
        (0, 8_192, "maxClientConnectionsPerNode is 0"),
        (12_289, 8_192, "maxClientConnectionsPerNode is 12289"),
        (8_192, 1_023, "maxReservedConnectionsPerNode is 1023"),
        (8_192, 8_193, "maxReservedConnectionsPerNode is 8193"),
    ] {
        let why = check(clients, reserved).expect_err(named);
        assert!(why.contains(named), "{why}");
    }
    for (clients, reserved) in [(1, 1_024), (8_192, 8_192), (12_288, 8_192)] {
        check(clients, reserved).expect("within the ranges");
    }
}

#[test]
fn both_maxima_leave_a_proxy_a_quarter_of_its_ports() {
    let most = MAX_CLIENT_CONNECTIONS_PER_NODE + MAX_RESERVED_CONNECTIONS_PER_NODE;
    assert!(most <= PROXY_PORTS / 4 * 3, "{most}");
}

#[test]
fn a_row_keeps_a_cap_only_when_it_is_not_the_default() {
    let row = serde_json::to_value(Quotas::default()).unwrap();
    assert!(row.get("maxClientConnectionsPerNode").is_none());
    assert!(row.get("maxReservedConnectionsPerNode").is_none());
    let old: Quotas = serde_json::from_value(row).unwrap();
    assert!(old.connection_caps_are_default());

    for (clients, reserved) in [(100, 8_192), (8_192, 2_048)] {
        let q = Quotas {
            max_client_connections_per_node: clients,
            max_reserved_connections_per_node: reserved,
            ..Quotas::default()
        };
        assert!(!q.connection_caps_are_default());
        let back: Quotas = serde_json::from_value(serde_json::to_value(&q).unwrap()).unwrap();
        assert_eq!(back, q);
    }
}

#[test]
fn the_api_shows_the_caps_at_their_defaults() {
    let shown = Quotas::default().to_api_json();
    assert_eq!(shown["maxClientConnectionsPerNode"], json!(8_192));
    assert_eq!(shown["maxReservedConnectionsPerNode"], json!(8_192));
}
