//! Tests of the byte caps' defaults and of what the validation refuses.

use super::*;

fn refused(edit: impl FnOnce(&mut Quotas)) -> String {
    let mut q = Quotas::default();
    edit(&mut q);
    q.check_byte_caps().expect_err("a cap that must be refused")
}

#[test]
fn the_defaults_are_the_values_the_limiters_had() {
    let q = Quotas::default();
    assert_eq!(
        (q.max_bodies_per_account, q.max_egress_starts_per_minute),
        (2, 120)
    );
    assert_eq!(
        (
            q.max_view_streams_per_node,
            q.max_view_streams_per_account,
            q.max_view_streams_per_app,
            q.max_anonymous_view_streams_per_app,
            q.max_anonymous_view_streams_per_node,
        ),
        (16, 4, 8, 2, 8)
    );
    assert_eq!(
        (
            q.max_export_streams_per_node,
            q.max_ref_export_streams_per_node
        ),
        (32, 24)
    );
    q.check_byte_caps().expect("the defaults are valid");
    assert!(q.byte_caps_are_default());
}

#[test]
fn a_state_without_the_fields_reads_the_defaults() {
    let q: Quotas = serde_json::from_str(r#"{"maxAccounts":7}"#).unwrap();
    assert_eq!(q.max_accounts, 7);
    assert!(q.byte_caps_are_default());
    let q: Quotas = serde_json::from_str(r#"{"maxViewStreamsPerApp":3}"#).unwrap();
    assert_eq!(q.byte_caps().view_streams_per_app, 3);
}

#[test]
fn a_cap_of_zero_or_past_its_maximum_is_refused_by_name() {
    assert!(refused(|q| q.max_bodies_per_account = 0).contains("maxBodiesPerAccount"));
    assert!(
        refused(|q| q.max_bodies_per_account = MAX_BODIES_PER_ACCOUNT + 1)
            .contains("maxBodiesPerAccount")
    );
    assert!(refused(|q| q.max_view_streams_per_node = 0).contains("maxViewStreamsPerNode"));
    assert!(
        refused(|q| q.max_view_streams_per_node = MAX_VIEW_STREAMS_PER_NODE + 1)
            .contains("maxViewStreamsPerNode")
    );
    assert!(refused(|q| q.max_egress_starts_per_minute = 0).contains("maxEgressStartsPerMinute"));
    assert!(
        refused(|q| q.max_egress_starts_per_minute = MAX_EGRESS_STARTS_PER_MINUTE + 1)
            .contains("maxEgressStartsPerMinute")
    );
    assert!(refused(|q| q.max_anonymous_view_streams_per_app = 0)
        .contains("maxAnonymousViewStreamsPerApp"));
}

#[test]
fn a_share_past_the_node_s_or_the_anonymous_ones_past_each_other_is_refused_by_name() {
    assert!(refused(|q| q.max_view_streams_per_account = 17).contains("maxViewStreamsPerAccount"));
    assert!(refused(|q| q.max_view_streams_per_app = 17).contains("maxViewStreamsPerApp"));
    assert!(refused(|q| q.max_anonymous_view_streams_per_node = 17)
        .contains("maxAnonymousViewStreamsPerNode"));
    assert!(refused(|q| q.max_anonymous_view_streams_per_app = 9)
        .contains("maxAnonymousViewStreamsPerApp"));
    let q = Quotas {
        max_view_streams_per_node: 4,
        max_view_streams_per_account: 4,
        max_view_streams_per_app: 4,
        max_anonymous_view_streams_per_app: 2,
        max_anonymous_view_streams_per_node: 4,
        ..Quotas::default()
    };
    q.check_byte_caps().expect("equal to the node's is allowed");
}

#[test]
fn the_export_caps_are_refused_by_name_and_the_single_file_one_stays_within_the_whole() {
    assert!(refused(|q| q.max_export_streams_per_node = 0).contains("maxExportStreamsPerNode"));
    assert!(
        refused(|q| q.max_export_streams_per_node = MAX_EXPORT_STREAMS_PER_NODE + 1)
            .contains("maxExportStreamsPerNode")
    );
    assert!(
        refused(|q| q.max_ref_export_streams_per_node = 0).contains("maxRefExportStreamsPerNode")
    );
    assert!(
        refused(|q| q.max_ref_export_streams_per_node = 33).contains("maxRefExportStreamsPerNode")
    );
    assert!(refused(|q| q.max_export_streams_per_node = 23).contains("maxRefExportStreamsPerNode"));
    let q = Quotas {
        max_export_streams_per_node: 5,
        max_ref_export_streams_per_node: 5,
        ..Quotas::default()
    };
    q.check_byte_caps()
        .expect("equal to the whole cap is allowed");
}
