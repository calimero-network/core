//! The size limits `calimero-client` exports are the node's own: a client that sizes its
//! batches and uploads by `calimero_client::limits` stays under what the node refuses
//! ([Limits](https://calimero-network.github.io/core/protocol/limits/)).

use calimero_client::limits;

#[test]
fn the_exported_limits_are_the_nodes() {
    assert_eq!(limits::MAX_ARGS_BYTES, calimero_node::node::MAX_ARGS_BYTES);
    assert_eq!(limits::MAX_ENTRY_BYTES, calimero_log::MAX_ENTRY_BYTES);
    assert_eq!(limits::MAX_BLOB_BYTES, calimero_node::node::MAX_BLOB_BYTES);
    assert_eq!(
        limits::MAX_SEALED_BYTES,
        calimero_sealed::server::MAX_SEALED_BYTES
    );
}
