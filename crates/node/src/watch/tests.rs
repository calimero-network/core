use super::*;

fn read_set_of(state: &[(&[u8], &[u8])], key: &[u8]) -> ReadSet {
    recorded(state, |h| {
        let _ = h.storage_get(key).unwrap();
    })
}

/// A set taken from a view that read `account`'s role in the app's org.
fn role_read_set(account: &str) -> ReadSet {
    recorded(&[], |h| {
        let _ = h.org_role(account);
    })
}

fn member(org: &str, account: &str) -> SysEffect {
    SysEffect::Touches(vec![SysTouch::Member {
        org: Some(org.into()),
        account: account.into(),
    }])
}

fn recorded(state: &[(&[u8], &[u8])], read: impl FnOnce(&calimero_app_host::HostCore)) -> ReadSet {
    use calimero_app_host::{
        Directory, HostCore, Invocation, InvocationKind, OrgRole, Status, Usage,
    };
    struct Nobody;
    impl Directory for Nobody {
        fn org(&self) -> Option<String> {
            None
        }
        fn app_owner(&self) -> String {
            String::new()
        }
        fn org_role(&self, _: &str) -> Option<OrgRole> {
            None
        }
        fn in_team(&self, _: &str, _: &str) -> bool {
            false
        }
        fn team_exists(&self, _: &str) -> bool {
            false
        }
        fn orgs_of(&self, _: &str) -> Vec<(String, OrgRole)> {
            Vec::new()
        }
    }
    let state: BTreeMap<Vec<u8>, Vec<u8>> =
        state.iter().map(|(k, v)| (stored(k), v.to_vec())).collect();
    let inv = Invocation {
        kind: InvocationKind::View,
        method: "m".into(),
        args: Vec::new(),
        caller: calimero_app_host::Caller::Public,
        entry_ts_ms: 0,
        id_term: 0,
        id_seq: 0,
        seed: [0; 32],
        timer: None,
        compute: None,
    };
    let host = HostCore::new("a", Arc::new(state), 0, inv, Arc::new(Nobody))
        .unwrap()
        .with_read_set();
    read(&host);
    host.finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap()
}

fn stored(key: &[u8]) -> Vec<u8> {
    calimero_app_host::stored_key(calimero_app_host::GENERATION, key)
}

fn change(index: u64, key: &[u8]) -> Changed {
    Changed {
        index,
        keys: Some(vec![stored(key)]),
        blobs: false,
    }
}

fn holder() -> Holder {
    Holder {
        caller: Caller::Public,
        session: None,
        api_key: None,
        issuer_release: None,
    }
}

fn watch(rs: ReadSet, since: u64) -> Watch {
    Watch::new(
        "v".into(),
        Value::Null,
        rs,
        since,
        DEFAULT_WATCH_INTERVAL,
        &Ok(Value::Null),
    )
}

fn due_now(stream: &WatchStream) -> Vec<Due> {
    stream.take_due(Instant::now()).0
}

#[test]
fn changes_mark_only_the_watches_they_touch_and_coalesce() {
    let watches = Watches::default();
    let stream = watches.open("s".into(), "app".into(), holder()).unwrap();
    let rs = read_set_of(&[(b"a", b"1")], b"a");
    watches
        .add(&stream, "w1".into(), watch(rs, 5), || 5)
        .unwrap();
    // At or before the index the set was taken at: already in what the view read.
    stream.mark(&change(5, b"a"));
    assert!(due_now(&stream).is_empty());
    stream.mark(&change(6, b"b"));
    assert!(due_now(&stream).is_empty());
    // The first change runs at once.
    stream.mark(&change(7, b"a"));
    let due = due_now(&stream);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].index, 7);
    // Changes within the interval wait for it, and coalesce to the newest.
    stream.mark(&change(8, b"a"));
    stream.mark(&change(9, b"a"));
    let (due, next) = stream.take_due(Instant::now());
    assert!(due.is_empty());
    let next = next.expect("the next run is scheduled");
    let (due, _) = stream.take_due(next);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].index, 9);
    assert!(stream.take_due(next + DEFAULT_WATCH_INTERVAL).0.is_empty());
    // A resumed client is sent what it missed after its last id, at once.
    let (tx, _rx) = mpsc::channel(1);
    stream.attach(tx, Some(8));
    assert_eq!(due_now(&stream)[0].index, 9);
    stream.attach(mpsc::channel(1).0, Some(9));
    assert!(stream.take_due(next + MAX_WATCH_INTERVAL).0.is_empty());
}

#[test]
fn an_answer_is_sent_only_when_it_differs_from_the_one_the_client_holds() {
    let watches = Watches::default();
    let stream = watches.open("s".into(), "app".into(), holder()).unwrap();
    watches
        .add(&stream, "w".into(), watch(ReadSet::default(), 0), || 0)
        .unwrap();
    // The client holds the answer `POST /watches` gave it.
    assert!(!stream.answer_changed("w", &Ok(Value::Null)));
    assert!(stream.answer_changed("w", &Ok(Value::from(1))));
    assert!(!stream.answer_changed("w", &Ok(Value::from(1))));
    // An app error with the same JSON is a different answer.
    assert!(stream.answer_changed("w", &Err(Value::from(1))));
    // A frame that could not be sent is sent again even if the answer repeats.
    stream.remark("w", 3, true);
    assert!(stream.answer_changed("w", &Err(Value::from(1))));
}

#[test]
fn the_app_sets_the_interval_and_a_client_can_only_slow_it() {
    let fast = Some(MIN_WATCH_INTERVAL);
    assert_eq!(interval_of(None, None), DEFAULT_WATCH_INTERVAL);
    assert_eq!(interval_of(fast, None), MIN_WATCH_INTERVAL);
    // A client asking faster than the app gets the app's rate.
    assert_eq!(interval_of(None, Some(1)), DEFAULT_WATCH_INTERVAL);
    assert_eq!(interval_of(fast, Some(1)), MIN_WATCH_INTERVAL);
    // Slower is allowed, up to the cap.
    assert_eq!(interval_of(fast, Some(2_000)), Duration::from_secs(2));
    assert_eq!(interval_of(None, Some(u64::MAX)), MAX_WATCH_INTERVAL);
}

#[test]
fn system_entries_mark_only_views_that_read_a_fact_they_change() {
    let watches = Watches::default();
    let stream = watches.open("s".into(), "app".into(), holder()).unwrap();
    let plain = read_set_of(&[], b"a");
    for (sub, rs) in [
        ("plain", plain),
        ("ada", role_read_set("ada")),
        ("bob", role_read_set("bob")),
    ] {
        watches
            .add(&stream, sub.into(), watch(rs, 4), || 4)
            .unwrap();
    }
    let subs = |stream: &WatchStream| -> Vec<String> {
        due_now(stream).into_iter().map(|d| d.sub).collect()
    };
    // A refreshed token or a revoked session changes no fact a view reads.
    assert_eq!(stream.mark_system(&SysEffect::Quiet, Some("o"), 4), 0);
    assert_eq!(stream.mark_system(&SysEffect::Access, Some("o"), 4), 0);
    // Ada promoted in another org: not this app's role.
    assert_eq!(stream.mark_system(&member("other", "ada"), Some("o"), 4), 0);
    // Ada promoted in the app's org: only Ada's view.
    assert_eq!(stream.mark_system(&member("o", "ada"), Some("o"), 4), 1);
    assert_eq!(subs(&stream), vec!["ada".to_owned()]);
    // An entry nobody classified: every view that read the system.
    assert_eq!(stream.mark_system(&SysEffect::All, Some("o"), 4), 2);
}

#[test]
fn a_clock_reader_follows_every_entry_and_a_file_reader_file_changes() {
    let watches = Watches::default();
    let stream = watches.open("s".into(), "app".into(), holder()).unwrap();
    let clock = recorded(&[], |h| {
        let _ = h.wall_ms();
    });
    let blobs = recorded(&[], |h| {
        let _ = h.files_info(&"0".repeat(64));
    });
    watches
        .add(&stream, "clock".into(), watch(clock, 1), || 1)
        .unwrap();
    watches
        .add(&stream, "blobs".into(), watch(blobs, 1), || 1)
        .unwrap();
    stream.mark(&change(2, b"z"));
    assert_eq!(due_now(&stream)[0].sub, "clock");
    stream.mark(&Changed {
        index: 3,
        keys: Some(Vec::new()),
        blobs: true,
    });
    let due: Vec<String> = stream
        .take_due(Instant::now() + MAX_WATCH_INTERVAL)
        .0
        .into_iter()
        .map(|d| d.sub)
        .collect();
    assert_eq!(due, vec!["blobs".to_owned(), "clock".to_owned()]);
}

#[test]
fn a_deferred_watch_waits_a_longer_interval_and_keeps_its_mark() {
    let watches = Watches::default();
    let stream = watches.open("s".into(), "app".into(), holder()).unwrap();
    watches
        .add(&stream, "w".into(), watch(read_set_of(&[], b"a"), 1), || 1)
        .unwrap();
    stream.mark(&change(2, b"a"));
    assert_eq!(due_now(&stream).len(), 1);
    stream.defer("w", 2);
    stream.defer("w", 2);
    let now = Instant::now();
    // Two deferrals in a row: three intervals before it may run again.
    assert!(stream
        .take_due(now + DEFAULT_WATCH_INTERVAL * 2)
        .0
        .is_empty());
    let due = stream.take_due(now + DEFAULT_WATCH_INTERVAL * 3).0;
    assert_eq!(due[0].index, 2);
    stream.ran("w");
    stream.mark(&change(3, b"a"));
    let at = Instant::now() + DEFAULT_WATCH_INTERVAL * 4;
    assert_eq!(stream.take_due(at).0.len(), 1);
}

#[test]
fn the_run_budget_is_per_second_and_slots_are_shared_by_key() {
    let runs = Runs::default();
    runs.set_per_sec(2);
    assert!(runs.take() && runs.take());
    assert!(!runs.take());
    let key = |caller: Option<&str>| {
        (
            "app".to_owned(),
            "v".to_owned(),
            "{}".to_owned(),
            caller.map(str::to_owned),
        )
    };
    let a = runs.slot(key(Some("ada")));
    assert!(Arc::ptr_eq(&a, &runs.slot(key(Some("ada")))));
    assert!(!Arc::ptr_eq(&a, &runs.slot(key(Some("bob")))));
    let free = runs.slot(key(None));
    *free.try_lock().unwrap() = Some(Arc::new(SharedRun {
        version: (5, 9),
        answer: Arc::new(Ok(Value::Null)),
        read_set: ReadSet::default(),
        last_entry: 5,
        opened: false,
    }));
    assert!(runs.caller_free("app", "v", "{}", (5, 9)).is_some());
    // A state moved on: the kept answer is of a state gone by.
    assert!(runs.caller_free("app", "v", "{}", (6, 9)).is_none());
}

#[test]
fn a_run_that_opened_files_is_not_taken_by_another_caller() {
    let run = |opened| SharedRun {
        version: (5, 9),
        answer: Arc::new(Ok(Value::Null)),
        read_set: ReadSet::default(),
        last_entry: 5,
        opened,
    };
    assert!(run(false).for_any_caller());
    assert!(!run(true).for_any_caller());
}

#[test]
fn a_change_applied_while_a_watch_is_added_is_not_lost() {
    let watches = Watches::default();
    let stream = watches.open("s".into(), "app".into(), holder()).unwrap();
    let rs = read_set_of(&[], b"a");
    // The task saw entry 6 before the watch was in place; the app is at 6 now.
    watches
        .add(&stream, "w".into(), watch(rs, 5), || 6)
        .unwrap();
    assert_eq!(due_now(&stream)[0].index, 6);
}

fn holder_of(account: &str) -> Holder {
    Holder {
        caller: Caller::Account {
            account: account.into(),
        },
        ..holder()
    }
}

#[test]
fn one_caller_holds_at_most_its_share_of_streams_and_watches() {
    let watches = Watches::default();
    for i in 0..MAX_WATCH_STREAMS_PER_CALLER {
        assert!(watches
            .open(format!("a{i}"), "app".into(), holder_of("ada"))
            .is_ok());
    }
    let over = watches.open("a-over".into(), "app".into(), holder_of("ada"));
    assert_eq!(over.err(), Some(Full::Caller));
    assert!(watches
        .open("b".into(), "app".into(), holder_of("bob"))
        .is_ok());
    // A stream forgotten gives its place back.
    watches.close("a0");
    assert!(watches
        .open("a0".into(), "app".into(), holder_of("ada"))
        .is_ok());

    let mut added = 0;
    'fill: for i in 0..MAX_WATCH_STREAMS_PER_CALLER {
        let stream = watches.stream(&format!("a{i}")).unwrap();
        for j in 0..MAX_WATCHES_PER_STREAM {
            let w = watch(ReadSet::default(), 0);
            match watches.add(&stream, format!("w{i}.{j}"), w, || 0) {
                Ok(()) => added += 1,
                Err(full) => {
                    assert_eq!(full, Full::Caller);
                    break 'fill;
                }
            }
        }
    }
    assert_eq!(added, MAX_WATCHES_PER_CALLER);
    assert_eq!(watches.held_by(&holder_of("ada").caller).1, added);
    let bob = watches.stream("b").unwrap();
    assert!(watches
        .add(&bob, "bw".into(), watch(ReadSet::default(), 0), || 0)
        .is_ok());
    // Removed or closed, watches give their place back.
    assert!(watches.remove(&watches.stream("a0").unwrap(), "w0.0"));
    watches.close("a1");
    let (streams, held) = watches.held_by(&holder_of("ada").caller);
    assert_eq!(streams, MAX_WATCH_STREAMS_PER_CALLER - 1);
    assert_eq!(held, MAX_WATCHES_PER_CALLER - 1 - MAX_WATCHES_PER_STREAM);
}

/// An account's API keys draw on the account's one share: a new key buys no more.
#[test]
fn an_accounts_api_keys_share_its_watch_streams() {
    let watches = Watches::default();
    let key = |i: usize| Holder {
        caller: Caller::ApiKey {
            key: format!("k{i}"),
            account: "ada".into(),
        },
        ..holder()
    };
    for i in 0..MAX_WATCH_STREAMS_PER_CALLER {
        assert!(watches.open(format!("s{i}"), "app".into(), key(i)).is_ok());
    }
    let over = watches.open("s-over".into(), "app".into(), key(999));
    assert_eq!(over.err(), Some(Full::Caller));
    let over = watches.open("s-ada".into(), "app".into(), holder_of("ada"));
    assert_eq!(over.err(), Some(Full::Caller));
}

/// The last entry of a burst is always run for: one that lands while the view runs
/// (its notice before or after the run's read set is in place) runs it again after the
/// interval, and a frame that could not be sent is sent again then.
#[test]
fn the_last_change_of_a_burst_is_run_for_even_mid_run() {
    let watches = Watches::default();
    let stream = watches.open("s".into(), "app".into(), holder()).unwrap();
    let rs = || read_set_of(&[], b"a");
    watches
        .add(&stream, "w".into(), watch(rs(), 5), || 5)
        .unwrap();
    stream.mark(&change(6, b"a"));
    let due = due_now(&stream);
    assert_eq!(due[0].index, 6);

    // Entry 7 is noticed while the view runs on the state at 6.
    stream.mark(&change(7, b"a"));
    stream.refresh("w", rs(), 6, || 7);
    let (due, next) = stream.take_due(Instant::now());
    assert!(due.is_empty());
    let next = next.expect("run again after the interval");
    let due = stream.take_due(next).0;
    assert_eq!(due[0].index, 7);

    // Entry 8 applied during that run, its notice not yet read: the refresh sees it.
    stream.refresh("w", rs(), 7, || 8);
    stream.mark(&change(8, b"a"));
    let later = next + DEFAULT_WATCH_INTERVAL;
    let due = stream.take_due(later).0;
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].index, 8);

    // Its frame did not fit: it is due again, and sent even though it repeats.
    stream.refresh("w", rs(), 8, || 8);
    assert!(stream.answer_changed("w", &Ok(Value::from(8))));
    stream.remark("w", 8, true);
    let due = stream.take_due(later + DEFAULT_WATCH_INTERVAL).0;
    assert_eq!(due[0].index, 8);
    assert!(stream.answer_changed("w", &Ok(Value::from(8))));
    assert!(stream
        .take_due(later + DEFAULT_WATCH_INTERVAL * 2)
        .0
        .is_empty());
}

#[test]
fn watches_are_bounded_per_stream_and_freed_with_it() {
    let watches = Watches::default();
    let stream = watches.open("s".into(), "app".into(), holder()).unwrap();
    for i in 0..MAX_WATCHES_PER_STREAM {
        watches
            .add(&stream, format!("w{i}"), watch(ReadSet::default(), 0), || 0)
            .unwrap();
    }
    let over = watches.add(&stream, "x".into(), watch(ReadSet::default(), 0), || 0);
    assert_eq!(over, Err(Full::Stream));
    assert_eq!(watches.total(), MAX_WATCHES_PER_STREAM);
    assert!(watches.stream_of("w3").is_some());
    watches.close("s");
    assert_eq!(watches.total(), 0);
    assert!(watches.stream_of("w3").is_none());
}

#[test]
fn a_key_held_to_an_app_watches_as_that_apps_page_does() {
    let by_key = |package: Option<&str>| {
        let key = serde_json::json!({
            "keyId": "k", "label": "", "account": "ada", "expiresAt": 1, "package": package,
        });
        Holder {
            api_key: Some(serde_json::from_value(key).unwrap()),
            ..holder_of("ada")
        }
    };
    assert!(by_key(Some("com.test.chat")).reach().page);
    assert!(!by_key(None).reach().page);
}
