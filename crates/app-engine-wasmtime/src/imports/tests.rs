use super::allowed;
use crate::World;

#[test]
fn an_import_of_the_earlier_minor_is_refused() {
    assert!(allowed(World::App, "calimero:app/files@1.1.1"));
    assert!(!allowed(World::App, "calimero:app/files@0.7.0"));
    assert!(!allowed(World::App, "calimero:app/files@0.6.0"));
    assert!(!allowed(World::App, "calimero:app/files@0.6.1"));
    assert!(!allowed(World::App, "calimero:app/files@0.5.1"));
}

#[test]
fn a_removed_interface_is_refused_at_any_version() {
    assert!(!allowed(World::App, "calimero:app/blobs@1.1.0"));
    assert!(!allowed(World::App, "calimero:app/search@1.2.0"));
    assert!(!allowed(World::App, "calimero:app/search@1.1.0"));
    assert!(!allowed(World::App, "calimero:app/search@1.0.8"));
    assert!(!allowed(World::App, "calimero:app/blobs@0.6.1"));
}

#[test]
fn the_compute_world_allows_job_files_and_wasi_but_no_state_or_http() {
    assert!(allowed(World::Compute, "calimero:app/job@1.1.1"));
    assert!(allowed(World::Compute, "calimero:app/files@1.1.1"));
    assert!(allowed(World::Compute, "wasi:random/random@0.2.12"));
    assert!(allowed(World::Compute, "wasi:cli/stdin@0.2.9"));
    assert!(allowed(
        World::Compute,
        "wasi:sockets/ip-name-lookup@0.2.12"
    ));
    assert!(!allowed(World::Compute, "calimero:app/job@1.3.0"));
    assert!(!allowed(World::Compute, "calimero:app/job@2.0.0"));
    for import in [
        "calimero:app/storage@1.1.1",
        "calimero:app/xcall@1.1.1",
        "calimero:app/context@1.1.1",
        "calimero:app/runs@1.1.1",
        "wasi:http/outgoing-handler@0.2.12",
        "wasi:http/types@0.2.12",
    ] {
        assert!(!allowed(World::Compute, import), "{import}");
    }
    assert!(!allowed(World::App, "calimero:app/job@1.1.1"));
    assert!(allowed(World::App, "calimero:app/runs@1.1.1"));
}

#[test]
fn imports_match_the_lists_with_older_patches_only() {
    for accepted in [
        "calimero:app/storage@1.2.0",
        "calimero:app/storage@1.1.1",
        "calimero:app/storage@1.1.0",
        "calimero:app/storage@1.0.8",
        "calimero:app/storage@1.0.0",
        "calimero:app/rebuild@1.1.1",
        "wasi:cli/stdin@0.2.12",
        "wasi:cli/stdin@0.2.0",
        "wasi:http/types@0.2.10",
        "wasi:random/insecure-seed@0.2.9",
        "wasi:sockets/tcp@0.2.12",
        "wasi:sockets/tcp@0.2.9",
    ] {
        assert!(allowed(World::App, accepted), "{accepted}");
    }
    for refused in [
        "calimero:app/storage@1.2.1",
        "calimero:app/storage@1.1.2",
        "calimero:app/storage@1.0.9",
        "calimero:app/storage@1.3.0",
        "calimero:app/storage@2.0.0",
        "calimero:app/rebuild@1.2.1",
        "calimero:app/rebuild@1.1.2",
        "calimero:app/rebuild@1.0.8",
        "calimero:app/rebuild@1.0.0",
        "calimero:app/storage@0.7.0",
        "calimero:app/storage@0.7.2",
        "calimero:app/storage@0.6.1",
        "calimero:app/storage@0.5.13",
        "calimero:app/storage@0.4.0",
        "calimero:app/nothing@1.2.0",
        "wasi:cli/stdin@0.2.13",
        "wasi:cli/stdin@0.3.0",
        "wasi:cli/stdin",
        "wasi:sockets/tcp@0.2.13",
        "wasi:random/insecure@0.2.12",
    ] {
        assert!(!allowed(World::App, refused), "{refused}");
    }
}
