use super::*;

#[test]
fn an_account_gets_its_exports_and_no_more_and_others_are_not_affected() {
    let limits = ExportLimits::default();
    let allowed = (0..100)
        .filter(|_| limits.take("a", MAX_EXPORTS_PER_MINUTE))
        .count();
    assert_eq!(allowed, MAX_EXPORTS_PER_MINUTE as usize);
    assert!(limits.take("b", MAX_EXPORTS_PER_MINUTE));
}

#[test]
fn a_refused_take_says_the_seconds_until_a_token_is_back() {
    let limits = ExportLimits::default();
    assert_eq!(limits.take_or_wait("a", 2.0, 1.0), Ok(()));
    assert_eq!(limits.take_or_wait("a", 2.0, 1.0), Ok(()));
    assert_eq!(limits.take_or_wait("a", 2.0, 1.0), Err(30));
    assert_eq!(limits.take_or_wait("b", 120.0, 120.0), Ok(()));
    assert_eq!(limits.take_or_wait("b", 120.0, 1.0), Err(1));
}

#[test]
fn a_node_tracking_too_many_busy_accounts_refuses_a_new_one() {
    let limits = ExportLimits::default();
    for n in 0..MAX_TRACKED_ACCOUNTS {
        assert!(limits.take(&format!("account-{n}"), MAX_EXPORTS_PER_MINUTE));
    }
    assert!(!limits.take("one-more", MAX_EXPORTS_PER_MINUTE));
    assert!(limits.take("account-0", MAX_EXPORTS_PER_MINUTE));
}
