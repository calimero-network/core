use super::*;

fn egressing_call(args: Value) -> ComponentCmd {
    ComponentCmd::Call(Box::new(CallEntry {
        method: "m".into(),
        args,
        caller: Caller::Public,
        idempotency_key: None,
        consent: None,
        ts_ms: 0,
        base_index: 0,
        id_term: 0,
        id_seq: 0,
        outcome: Outcome::default(),
        xcall: None,
        delivery: None,
        base_digest: None,
        body: None,
        received: Vec::new(),
        body_hash: None,
        egressed: Some(crate::component::Egressed {
            refs: vec!["ab".repeat(32)],
            ref_count: 1,
            bytes: 5,
        }),
        opened: None,
        page_key: false,
        ring_events: false,
        judged: false,
        via: None,
        max_usage: None,
    }))
}

/// A call whose egress row `apply` would drop (a caller's name too long for it) is refused
/// at propose, so no answer goes out without its row.
#[test]
fn a_call_whose_row_would_not_fit_is_refused() {
    let row = |refs: Vec<String>| Egressed {
        refs,
        ref_count: 1,
        bytes: 5,
    };
    let id = "ab".repeat(32);
    let visitor = |key: &str| Caller::Visitor {
        link: "l".into(),
        key: key.into(),
    };
    assert!(call_row_refusal(&row(vec![id.clone()]), &visitor("k")).is_none());
    let long = "k".repeat(crate::component::blobs::MAX_EGRESS_BY_BYTES);
    assert!(call_row_refusal(&row(vec![id.clone()]), &visitor(&long)).is_some());
    assert!(call_row_refusal(&row(vec![]), &visitor("k")).is_some());
    assert!(call_row_refusal(&row(vec![id.clone(), id]), &visitor("k")).is_some());
}

/// An entry replaced for its size is a denied call: no bytes left, so no row is kept for it.
#[test]
fn an_oversize_call_keeps_no_egress_row() {
    let small = egressing_call(Value::Null);
    let ComponentCmd::Call(entry) = &small else {
        unreachable!()
    };
    assert!(entry.egressed.is_some());
    let mut big = egressing_call(Value::String("x".repeat(calimero_log::MAX_ENTRY_BYTES)));
    let (_bytes, replaced) = entry_bytes(&mut big);
    assert!(replaced);
    let ComponentCmd::Call(entry) = &big else {
        unreachable!()
    };
    assert!(entry.egressed.is_none(), "{:?}", entry.egressed);
}

/// A system state with the apps `sender` (org `o1`), `peer` (`o1`, named by the sender's
/// release) and `far` (`o2`), each of the release `declares` of its name says declares
/// `bytes.egress`.
fn sending_state(declares: &[&str]) -> crate::system::SystemState {
    let mut s = crate::system::SystemState::default();
    for (id, org, links) in [
        ("sender", "o1", json!({ "peer": "peer", "far": "far" })),
        ("peer", "o1", json!({})),
        ("far", "o2", json!({})),
        ("loner", "o1", json!({})),
    ] {
        let app: AppRecord = serde_json::from_value(json!({
            "appId": id, "name": id, "group": 1, "bundle": "b", "owner": "alice",
            "org": org, "grants": [], "replicas": [1], "createdAt": 0,
            "executor": "component", "links": links,
            "release": { "package": id, "version": "1.0.0" },
        }))
        .unwrap();
        let _prev = s.apps.records.insert(id.into(), app);
        let version = serde_json::from_value(json!({
            "version": "1.0.0", "mpk": "", "mpkSize": 0, "source": "upload",
            "services": {}, "installedBy": "alice", "installedAt": 0,
            "bytesEgress": declares.contains(&id),
        }))
        .unwrap();
        let package = crate::system::PackageRecord {
            name: id.into(),
            signer_id: String::new(),
            owner: "alice".into(),
            previous_signers: Vec::new(),
            governing_org: None,
            handovers: 0,
            version_signers: Default::default(),
            versions: [("1.0.0".to_owned(), version)].into(),
        };
        let _prev = s.packages.records.insert(id.into(), package);
    }
    s
}

#[test]
fn an_app_takes_refs_only_up_to_its_blob_limit() {
    assert!(!over_blob_limit(
        MAX_COMPONENT_BLOBS,
        MAX_COMPONENT_BLOBS - 1,
        1
    ));
    assert!(over_blob_limit(MAX_COMPONENT_BLOBS, MAX_COMPONENT_BLOBS, 1));
    assert!(!over_blob_limit(
        MAX_COMPONENT_BLOBS,
        MAX_COMPONENT_BLOBS,
        0
    ));
}

#[test]
fn bytes_go_only_to_an_app_of_the_organization_the_release_names() {
    let s = sending_state(&[]);
    assert_eq!(xcall_bytes_refusal(&s, "sender", "peer"), None);
    for (to, why) in [
        ("far", "the apps are not in the same organization"),
        (
            "loner",
            "the sending release's uses does not name the target",
        ),
        ("sender", "an app cannot send bytes to itself"),
        ("nobody", "the target app does not exist"),
    ] {
        assert_eq!(xcall_bytes_refusal(&s, "sender", to), Some(why), "{to}");
    }
}

#[test]
fn a_receiver_that_declares_egress_takes_bytes_only_from_a_sender_that_declares_it() {
    let both = sending_state(&["sender", "peer"]);
    let only_sender = sending_state(&["sender"]);
    let only_receiver = sending_state(&["peer"]);
    assert_eq!(xcall_bytes_refusal(&both, "sender", "peer"), None);
    assert_eq!(xcall_bytes_refusal(&only_sender, "sender", "peer"), None);
    assert_eq!(
        xcall_bytes_refusal(&only_receiver, "sender", "peer"),
        Some("the target declares bytes.egress and the sending release does not")
    );
}

#[test]
fn a_call_that_starts_or_cancels_a_run_is_a_write() {
    assert!(!writes(&Outcome::default()));
    let mut start = Outcome::default();
    start.compute_starts.push(crate::component::ComputeStart {
        run: "r".into(),
        method: "digest".into(),
        args: calimero_log::Bytes(Vec::new()),
        inputs: Vec::new(),
        caps: crate::component::RunCaps {
            fuel: 1,
            memory_mib: 1,
            wall_secs: 1,
        },
        result_method: "onDone".into(),
        owner: String::new(),
    });
    assert!(writes(&start));
    let cancel = Outcome {
        compute_cancels: vec!["r".into()],
        ..Outcome::default()
    };
    assert!(writes(&cancel));
}

#[test]
fn a_call_that_submits_a_job_is_a_write() {
    let submit = Outcome {
        job_changes: vec![crate::component::jobs::JobChange::Submit {
            job: "j1".into(),
            submission: crate::component::jobs::Submission::default(),
            methods: std::collections::BTreeMap::new(),
            release: String::new(),
            owner: String::new(),
            modules: Vec::new(),
            charged: 0,
        }],
        ..Outcome::default()
    };
    assert!(writes(&submit), "a read-only member spends no budget");
    assert!(moves_runs(&submit));
}

#[test]
fn a_call_that_sends_an_xcall_or_starts_an_action_is_a_write() {
    let xcall = Outcome {
        xcalls: vec![crate::component::xcall::XcallOut {
            refs: Vec::new(),
            app: "other".into(),
            method: "set".into(),
            args: Value::Null,
            on_behalf_of: None,
            declared: None,
            budget: None,
        }],
        ..Outcome::default()
    };
    assert!(writes(&xcall));
    let action = Outcome {
        actions: vec![crate::component::action::ActionOut {
            id: "a.1.1.0".into(),
            method: "fetch".into(),
            args: Value::Null,
        }],
        ..Outcome::default()
    };
    assert!(writes(&action));
}

#[test]
fn a_final_is_charged_for_its_result_methods_files_only() {
    use crate::component::{FileMark, FinalEntry, FinalOutcome};
    use crate::job_wire::ReportUsage;
    let file = |size| FileMark {
        content_type: None,
        id: "ab".repeat(32),
        size,
        sha256: calimero_log::Bytes(vec![1; 32]),
        segments: vec!["cd".repeat(32)],
    };
    let entry = FinalEntry {
        run: "r".into(),
        attempt: 1,
        outcome: FinalOutcome::Done,
        report: None,
        signature: None,
        outputs: vec![file(10), file(20)],
        log: None,
        usage: ReportUsage::default(),
        result: Outcome {
            files: vec![file(4)],
            ..Outcome::default()
        },
        base_index: 0,
        ts_ms: 0,
        id_term: 0,
        id_seq: 0,
        origins: Default::default(),
        pins: Vec::new(),
        charged: 0,
    };
    assert_eq!(
        new_file_bytes(&ComponentCmd::ComputeFinal(Box::new(entry))),
        Some(4),
        "the outputs were charged before the entry"
    );
    let attempt = ComponentCmd::Barrier;
    assert_eq!(new_file_bytes(&attempt), Some(0));
}

#[test]
fn a_joined_file_is_charged_as_the_parts_it_consumes_were() {
    use crate::component::{FileMark, FinalEntry, FinalOutcome, JoinMark};
    use crate::job_wire::ReportUsage;
    let file = |id: &str, size| FileMark {
        content_type: None,
        id: id.repeat(32),
        size,
        sha256: calimero_log::Bytes(vec![1; 32]),
        segments: vec!["cd".repeat(32)],
    };
    let result = |joins| Outcome {
        files: vec![file("ab", 30), file("ef", 4)],
        joins,
        ..Outcome::default()
    };
    let charged = |joins| {
        let entry = FinalEntry {
            run: "r".into(),
            attempt: 1,
            outcome: FinalOutcome::Done,
            report: None,
            signature: None,
            outputs: Vec::new(),
            log: None,
            usage: ReportUsage::default(),
            result: result(joins),
            base_index: 0,
            ts_ms: 0,
            id_term: 0,
            id_seq: 0,
            origins: Default::default(),
            pins: Vec::new(),
            charged: 0,
        };
        new_file_bytes(&ComponentCmd::ComputeFinal(Box::new(entry)))
    };
    assert_eq!(charged(Vec::new()), Some(34));
    let join = JoinMark {
        id: "ab".repeat(32),
        parts: vec!["01".repeat(32), "02".repeat(32)],
    };
    assert_eq!(
        charged(vec![join]),
        Some(4),
        "the 30 are the parts' already"
    );
}

fn big_final(result_bytes: usize, outputs: usize) -> ComponentCmd {
    use crate::component::{FileMark, FinalEntry, FinalOutcome};
    use crate::job_wire::ReportUsage;
    let file = |i: usize| FileMark {
        content_type: None,
        id: format!("{i:064x}"),
        size: 10,
        sha256: calimero_log::Bytes(vec![1; 32]),
        segments: vec!["cd".repeat(32)],
    };
    ComponentCmd::ComputeFinal(Box::new(FinalEntry {
        run: "r".into(),
        attempt: 1,
        outcome: FinalOutcome::Done,
        report: None,
        signature: None,
        outputs: (0..outputs).map(file).collect(),
        log: None,
        usage: ReportUsage::default(),
        result: Outcome {
            diff: vec![crate::app::Write {
                key: calimero_log::Bytes(b"k".to_vec()),
                value: Some(calimero_log::Bytes(vec![0; result_bytes])),
            }],
            files: vec![file(9_999)],
            ..Outcome::default()
        },
        base_index: 0,
        ts_ms: 0,
        id_term: 0,
        id_seq: 0,
        origins: Default::default(),
        pins: Vec::new(),
        charged: 0,
    }))
}

#[test]
fn an_oversized_final_loses_only_its_result_methods_outcome() {
    let mut cmd = big_final(2 * calimero_log::MAX_ENTRY_BYTES, 3);
    assert_eq!(new_file_bytes(&cmd), Some(10), "the result's file");
    let (bytes, replaced) = entry_bytes(&mut cmd);
    assert!(replaced && bytes.len() <= calimero_log::MAX_ENTRY_BYTES);
    let ComponentCmd::ComputeFinal(entry) = &cmd else {
        panic!("not a final");
    };
    assert_eq!(entry.outputs.len(), 3, "the outputs stay");
    assert!(entry.result.diff.is_empty() && entry.result.files.is_empty());
    assert_eq!(new_file_bytes(&cmd), Some(0), "nothing is left to charge");
    let blobs: Vec<Blob> = [0usize, 9_999]
        .iter()
        .map(|i| Blob {
            id: format!("{i:064x}"),
            bytes: Some(vec![1].into()),
        })
        .collect();
    assert!(
        marked_blobs(&cmd, &blobs).is_empty(),
        "no blob is left to store"
    );
}

#[test]
fn file_sizes_that_overflow_refuse_the_entry() {
    let mut cmd = big_final(10, 2);
    if let ComponentCmd::ComputeFinal(entry) = &mut cmd {
        let mut second = entry.result.files[0].clone();
        entry.result.files[0].size = u64::MAX;
        second.size = 1;
        entry.result.files.push(second);
    }
    assert_eq!(new_file_bytes(&cmd), None);
}

#[test]
fn the_component_cache_key_matches_its_known_answer() {
    assert_eq!(
        hex::encode(component_cache_key(&[7; 32])),
        "76c96b3cbf04b23fd1e753c6b064af2c6825aca228d1be3897621b9d4714e8af"
    );
}

#[test]
fn the_due_slot_is_the_latest_one_aligned_to_the_install_time() {
    let every = Duration::from_secs(1);
    assert_eq!(due_slot(10_000, every, 9_000), None, "before install");
    assert_eq!(due_slot(10_000, every, 10_999), None, "no slot yet");
    assert_eq!(due_slot(10_000, every, 11_000), Some(11_000));
    assert_eq!(due_slot(10_000, every, 11_999), Some(11_000));
    // Five missed slots collapse into the latest one.
    assert_eq!(due_slot(10_000, every, 16_500), Some(16_000));
    assert_eq!(due_slot(10_000, Duration::ZERO, 16_500), None);
}

#[test]
fn compute_and_compute_result_methods_are_refused_to_every_caller() {
    let abi = calimero_app_host::Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "digest": { "kind": "compute", "compute": { "fuel": 1, "result": "onDone" } },
            "onDone": { "kind": "call", "computeResult": true, "allowSystem": true },
            "plain": { "kind": "call", "allowSystem": true, "public": true },
        }
    }))
    .unwrap();
    let prepared = Prepared {
        hash: String::new(),
        abi,
        inner: std::sync::Arc::new(()),
    };
    let account = Caller::Account {
        account: "alice".to_owned(),
    };
    for caller in [account, Caller::System, Caller::Public] {
        for (view, from_action) in [(false, false), (true, false), (false, true)] {
            for method in ["digest", "onDone"] {
                let refused = abi_check(
                    &prepared,
                    method,
                    &caller,
                    view,
                    true,
                    from_action,
                    false,
                    false,
                    false,
                )
                .unwrap_err();
                assert_eq!(refused.details["code"], "WrongKind", "{method} {caller:?}");
            }
        }
    }
    assert!(abi_check(
        &prepared,
        "plain",
        &Caller::System,
        false,
        true,
        false,
        false,
        false,
        false
    )
    .is_ok());
}

#[test]
fn a_job_delivery_method_is_reached_only_by_a_delivery() {
    let abi = calimero_app_host::Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "onDelivered": { "kind": "call", "jobDelivery": true },
            "plain": { "kind": "call", "allowSystem": true, "allowApps": ["*"] },
        }
    }))
    .unwrap();
    let prepared = Prepared {
        hash: String::new(),
        abi,
        inner: std::sync::Arc::new(()),
    };
    let check = |method: &str, caller: &Caller, view: bool, action: bool, delivery: bool| {
        abi_check(
            &prepared, method, caller, view, true, action, false, delivery, false,
        )
        .map_err(|e| e.details["code"].clone())
    };
    let account = Caller::Account {
        account: "alice".to_owned(),
    };
    let app = Caller::App {
        app: "com.other".to_owned(),
    };
    let refused = Err(json!("WrongKind"));
    // A client's call, with or without a body, a view, an xcall, a timer's or a handler's
    // system call, and an action: none is a delivery.
    assert_eq!(check("onDelivered", &account, false, false, false), refused);
    assert_eq!(check("onDelivered", &account, true, false, false), refused);
    assert_eq!(check("onDelivered", &app, false, false, false), refused);
    assert_eq!(
        check("onDelivered", &Caller::System, false, false, false),
        refused
    );
    assert_eq!(check("onDelivered", &account, false, true, false), refused);
    assert_eq!(
        check("onDelivered", &Caller::Public, false, false, false),
        refused
    );
    // A delivery runs that method alone, as the system, never as a view or from an action.
    assert_eq!(
        check("onDelivered", &Caller::System, false, false, true),
        Ok(())
    );
    assert_eq!(check("plain", &Caller::System, false, false, true), refused);
    assert_eq!(check("onDelivered", &account, false, false, true), refused);
    assert_eq!(check("onDelivered", &app, false, false, true), refused);
    assert_eq!(
        check("onDelivered", &Caller::System, true, false, true),
        refused
    );
    assert_eq!(
        check("onDelivered", &Caller::System, false, true, true),
        refused
    );
    assert_eq!(check("plain", &Caller::System, false, false, false), Ok(()));
}

#[test]
fn the_anonymous_caller_reaches_a_public_view_only_through_the_public_route() {
    let abi = calimero_app_host::Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "shown": { "kind": "view", "publicView": true },
            "hidden": { "kind": "view" },
        }
    }))
    .unwrap();
    let prepared = Prepared {
        hash: String::new(),
        abi,
        inner: std::sync::Arc::new(()),
    };
    let check = |method: &str, caller: &Caller, view: bool, route: bool| {
        abi_check(
            &prepared, method, caller, view, true, false, route, false, false,
        )
    };
    let account = Caller::Account {
        account: "alice".to_owned(),
    };
    assert!(check("shown", &Caller::Public, true, true).is_ok());
    for (what, got) in [
        (
            "an anonymous call elsewhere",
            check("shown", &Caller::Public, true, false),
        ),
        (
            "an unmarked view",
            check("hidden", &Caller::Public, true, true),
        ),
        (
            "an account through the route",
            check("shown", &account, true, true),
        ),
        (
            "a visitor through the route",
            check(
                "shown",
                &Caller::Visitor {
                    link: "l".to_owned(),
                    key: "k".to_owned(),
                },
                true,
                true,
            ),
        ),
        ("a call of it", check("shown", &Caller::Public, false, true)),
    ] {
        assert!(got.is_err(), "{what}");
    }
    assert!(
        check("shown", &account, true, false).is_ok(),
        "a signed-in caller as before"
    );
}

#[test]
fn a_delivery_whose_method_an_upgrade_moved_is_retried_not_dead_lettered() {
    // The release after the upgrade marks `onFiles`; the leader's request still names
    // `onDelivered`, read from the release before it. The conflicted entry runs again
    // inside `call_component` with the same request, judged against the new release.
    let abi = calimero_app_host::Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "onDelivered": { "kind": "call", "allowSystem": true },
            "onFiles": { "kind": "call", "jobDelivery": true },
        }
    }))
    .unwrap();
    let after = Prepared {
        hash: String::new(),
        abi,
        inner: std::sync::Arc::new(()),
    };
    let ran = abi_check(
        &after,
        "onDelivered",
        &Caller::System,
        false,
        false,
        false,
        false,
        true,
        false,
    )
    .map(|()| false);
    assert_eq!(
        settle(&ran, 0, 1),
        Settled::Retry,
        "a moved method is retried with the running release, not ended: {ran:?}"
    );
}

/// An `internal/call` answer that names the origin apps of the opened files but not `rowLogged`
/// reads as not logged, so a non-member's answer through it is withheld.
#[test]
fn an_internal_answer_without_row_logged_reads_as_not_logged() {
    let applied = Applied::unlogged(1, Outcome::default());
    let from = Some(vec!["app-a".to_owned()]);
    let logged = Opened {
        from: from.clone(),
        logged: true,
        judged: true,
        files: None,
    };
    let sent = applied_json(&applied, &logged).unwrap();
    let (_, read) = applied_with_opened(sent.clone()).unwrap();
    assert!(
        read.logged && read.judged && read.from == from,
        "{:?}",
        read.from
    );
    let mut bare = sent;
    let _row = bare.as_object_mut().unwrap().remove("rowLogged");
    let (_, read) = applied_with_opened(bare).unwrap();
    assert!(!read.logged);
    assert_eq!(read.from, from);
}

/// What the previous release's API node reads from an answer: `opened` as `[[hex, size], ...]`
/// under that name, and the applied call from the rest, which ignores the fields it does not know.
#[test]
fn the_leaders_answer_reads_as_the_previous_releases() {
    let applied = Applied::unlogged(7, Outcome::default());
    let id = "ab".repeat(32);
    let opened = Opened {
        files: Some(vec![(id.clone(), 5)]),
        from: Some(vec!["app-a".to_owned()]),
        logged: true,
        judged: true,
    };
    let sent = applied_json(&applied, &opened).unwrap();
    assert_eq!(sent["opened"], json!([[id, 5]]), "{sent}");
    assert_eq!(sent["openedFrom"], json!(["app-a"]));
    assert_eq!(sent["egressJudged"], json!(true));
    let mut previous = sent.clone();
    let files: Vec<(String, u64)> =
        serde_json::from_value(previous.as_object_mut().unwrap().remove("opened").unwrap())
            .unwrap();
    assert_eq!(files, [(id, 5)]);
    let read: Applied = serde_json::from_value(previous).unwrap();
    assert_eq!(read.index, 7);
    let none = applied_json(&applied, &Opened::fresh()).unwrap();
    assert!(none.get("opened").is_none(), "empty is omitted: {none}");
    assert_eq!(
        none["egressJudged"],
        json!(true),
        "the marker is always set"
    );
}

/// An answer of the previous release (no marker) reads as not judged, with its `opened` kept.
#[test]
fn an_answer_of_the_previous_release_reads_as_not_judged() {
    let applied = Applied::unlogged(1, Outcome::default());
    let mut v = serde_json::to_value(&applied).unwrap();
    let _prev = v
        .as_object_mut()
        .unwrap()
        .insert("opened".into(), json!([["ab".repeat(32), 5]]));
    let (_, read) = applied_with_opened(v).unwrap();
    assert!(!read.judged && read.from.is_none());
    assert_eq!(read.files.map(|f| f.len()), Some(1));
}

/// An entry that carries an egress row is refused unless the logged version brings rows, whether
/// or not the gate that decides the row ran.
#[test]
fn an_egress_row_needs_the_logged_version() {
    assert!(require_row_logged(true, false).is_err_and(|e| e.code == "FEATURE_NOT_ACTIVE"));
    assert!(require_row_logged(true, true).is_ok());
    assert!(require_row_logged(false, false).is_ok());
}

#[test]
fn a_resume_charges_nothing_as_its_files_move_with_their_charge() {
    let resume = JobChange::Resume {
        job: "j1-1-0".into(),
        of: "j0-1-0".into(),
        max_usage: None,
        by_owner: false,
        release: String::new(),
        owner: String::new(),
    };
    let cmd = ComponentCmd::Call(Box::new(crate::component::CallEntry {
        base_digest: None,
        body: None,
        received: Vec::new(),
        body_hash: None,
        via: None,
        max_usage: None,
        method: "m".into(),
        args: serde_json::Value::Null,
        caller: Caller::Account {
            account: "a".into(),
        },
        idempotency_key: None,
        consent: None,
        ts_ms: 1,
        base_index: 0,
        id_term: 1,
        id_seq: 1,
        outcome: Outcome {
            job_changes: vec![resume],
            ..Outcome::default()
        },
        xcall: None,
        delivery: None,
        egressed: None,
        opened: None,
        page_key: false,
        ring_events: false,
        judged: false,
    }));
    assert_eq!(new_file_bytes(&cmd), Some(0));
}

/// A timer, an action's system follow-up and a run another app called serve no one, so their
/// calls to other apps run as the app whatever the release lists; an account, an API key and
/// an anonymous caller are passed on.
#[test]
fn only_a_person_is_forwarded_to_the_apps_a_run_calls() {
    use calimero_app_host::Caller as H;
    for caller in [H::System, H::App("a".into())] {
        assert_eq!(forwarded(&caller), None, "{caller:?}");
    }
    assert!(forwarded(&H::Account("acc".into())).is_some());
    // An anonymous caller is carried on, to be refused what needs a grant it cannot hold.
    assert_eq!(forwarded(&H::Public), Some(Caller::Public));
    assert_eq!(
        forwarded(&H::Visitor {
            link: "l".into(),
            key: "k".into()
        }),
        Some(Caller::Visitor {
            link: "l".into(),
            key: "k".into()
        })
    );
}

/// An action serves who its record names, as the call that started it did.
#[test]
fn an_action_serves_who_its_record_names() {
    assert_eq!(served(&Caller::System), None);
    assert_eq!(served(&Caller::App { app: "a".into() }), None);
    for caller in [
        Caller::Account {
            account: "acc".into(),
        },
        Caller::Public,
        Caller::Visitor {
            link: "l".into(),
            key: "k".into(),
        },
    ] {
        assert_eq!(served(&caller), Some(caller.clone()));
    }
}

/// A system state with the app `src`, whose release's `uses` is `uses` (`null`: it keeps no
/// record of its release), and the app `dst` of package `dst`.
fn calling_state(uses: Value) -> crate::system::SystemState {
    let mut s = crate::system::SystemState::default();
    for id in ["src", "dst"] {
        let app: AppRecord = serde_json::from_value(json!({
            "appId": id, "name": id, "group": 1, "bundle": "b", "owner": "alice",
            "org": "o1", "grants": [], "replicas": [1], "createdAt": 0,
            "executor": "component", "links": {},
            "release": { "package": id, "version": "1.0.0" },
        }))
        .unwrap();
        let _prev = s.apps.records.insert(id.into(), app);
        if id == "src" && uses.is_null() {
            continue;
        }
        let version = serde_json::from_value(json!({
            "version": "1.0.0", "mpk": "", "mpkSize": 0, "source": "upload",
            "services": { "": format!("bundle-{id}") }, "installedBy": "alice", "installedAt": 0,
            "uses": if id == "src" { uses.clone() } else { json!({}) },
        }))
        .unwrap();
        let package = crate::system::PackageRecord {
            name: id.into(),
            signer_id: String::new(),
            owner: "alice".into(),
            previous_signers: Vec::new(),
            governing_org: None,
            handovers: 0,
            version_signers: Default::default(),
            versions: [("1.0.0".to_owned(), version)].into(),
        };
        let _prev = s.packages.records.insert(id.into(), package);
    }
    s
}

fn declaration_of(s: &crate::system::SystemState, method: &str) -> Declaration {
    let (src, dst) = (&s.apps.records["src"], &s.apps.records["dst"]);
    s.declaration(src, dst, method)
}

/// A release lists a method for the target's package only when its record says so; a record
/// that kept no methods, or none at all, is the manifest's to say, never "nothing listed".
#[test]
fn a_release_lists_a_method_only_as_its_record_says() {
    let uses = |methods: Value| {
        json!({ "cal": { "package": "dst", "range": "^1", "methods": methods },
                "other": { "package": "elsewhere", "range": "^1", "methods": ["send"] } })
    };
    let s = calling_state(uses(json!(["send", "read"])));
    assert_eq!(declaration_of(&s, "send"), Declaration::Listed);
    assert_eq!(declaration_of(&s, "write"), Declaration::Unlisted);
    let none_listed = calling_state(uses(json!([])));
    assert_eq!(declaration_of(&none_listed, "send"), Declaration::Unlisted);
    let unrecorded = calling_state(json!({
        "cal": { "package": "dst", "range": "^1" },
    }));
    assert_eq!(declaration_of(&unrecorded, "send"), Declaration::Unrecorded);
    let no_record = calling_state(Value::Null);
    assert_eq!(declaration_of(&no_record, "send"), Declaration::Unrecorded);
}

/// An app that runs no release, or whose target runs none, lists nothing: only a release's
/// signed manifest declares methods.
#[test]
fn an_app_with_no_release_lists_nothing() {
    let mut s =
        calling_state(json!({ "cal": { "package": "dst", "range": "^1", "methods": ["send"] } }));
    s.apps.records.get_mut("dst").unwrap().release = None;
    assert_eq!(declaration_of(&s, "send"), Declaration::Unlisted);
}

/// A refusal's `details` reach the guest only for `DELEGATION_REQUIRED`: others name nodes
/// and leaders.
#[test]
fn only_a_delegation_refusal_hands_its_details_to_the_guest() {
    let leader = ApiError::new(421, "NOT_LEADER", "ask the leader")
        .with_details(json!({ "leader": "http://10.0.0.3:2501" }));
    let said: Value = serde_json::from_str(&refusal_text(&leader)).unwrap();
    assert_eq!(
        said,
        json!({ "message": "ask the leader", "error": "NOT_LEADER" })
    );
    let delegation = ApiError::new(403, DELEGATION_REQUIRED, "no")
        .with_details(json!({ "target": "t", "method": "m" }));
    let said: Value = serde_json::from_str(&refusal_text(&delegation)).unwrap();
    assert_eq!(said["details"], json!({ "target": "t", "method": "m" }));
}

/// An outbox row records what the release that ran lists: a state whose release is another
/// (an upgrade since the run, or a replica behind it) says nothing, so the delivery reads it.
#[test]
fn an_outbox_row_records_the_declaration_only_of_the_release_that_ran() {
    let s = calling_state(json!({
        "cal": { "package": "dst", "range": "^1", "methods": ["send"] },
    }));
    assert_eq!(
        declared_in(&s, "src", "dst", "send", "bundle-src"),
        Some(true)
    );
    assert_eq!(
        declared_in(&s, "src", "dst", "read", "bundle-src"),
        Some(false)
    );
    assert_eq!(declared_in(&s, "src", "dst", "read", "bundle-older"), None);
    assert_eq!(declared_in(&s, "src", "dst", "send", "bundle-older"), None);
}

/// A manifest the node cannot read for a release whose record kept no methods refuses the
/// call, whatever the failure: an unreadable listing is never taken as "nothing listed". The
/// refusal is one to try again (`5xx`): the release was installed, so a registry that answers
/// it has no such release, or a peer that does not hold the upload yet, is passing, and a
/// queued message (`Node::deliver_one`) waits for it rather than being dead-lettered.
#[test]
fn an_unreadable_manifest_refuses_the_call_for_now() {
    let listed = || Ok(vec!["send".to_owned()]);
    assert!(listed_by_manifest(listed(), "send").unwrap());
    assert!(!listed_by_manifest(listed(), "read").unwrap());
    for e in [
        ApiError::not_found("the registry has no com.example@1.0.0"),
        ApiError::unavailable("no peer holds the blob"),
        ApiError::internal("the release's uses are not readable"),
    ] {
        let code = e.code.clone();
        let refused = listed_by_manifest(Err(e), "send").unwrap_err();
        assert!(refused.status >= 500, "{code} is tried again: {refused:?}");
    }
}

/// A state that cannot catch up judges nothing: no grant, no listed method and no unlisted one
/// the record could not tie to the run is answered on it.
#[test]
fn a_call_is_judged_only_on_a_fresh_state() {
    for granted in [true, false] {
        for declared in [true, false] {
            assert_eq!(verdict(granted, declared, false), Verdict::Stale);
        }
    }
    assert_eq!(verdict(true, true, true), Verdict::Person);
    assert_eq!(verdict(false, false, true), Verdict::App);
    assert_eq!(verdict(false, true, true), Verdict::Refuse);
    // A grant does not outlive the method the release lists.
    assert_eq!(verdict(true, false, true), Verdict::App);
}

/// A grant the person's reach or key no longer backs is refused with its own words, and both
/// refusals carry the target and method for the guest.
#[test]
fn a_grant_that_no_longer_reaches_is_refused_with_its_own_message() {
    let never = delegation_required("src", "dst", "send", false);
    let lost = delegation_required("src", "dst", "send", true);
    assert!(
        never.message.ends_with("the person has not granted it"),
        "{}",
        never.message
    );
    assert!(
        lost.message.contains("no longer reaches it"),
        "{}",
        lost.message
    );
    for e in [never, lost] {
        assert_eq!(e.code, DELEGATION_REQUIRED);
        assert_eq!(*e.details, json!({ "target": "dst", "method": "send" }));
    }
}

/// A key past its expiry reaches nothing through a grant, as at the request gate, so an action
/// started with it before it expired cannot call on as the person after.
#[test]
fn an_expired_key_reaches_nothing() {
    let mut s = calling_state(Value::Null);
    let key = |expires_at: u64| -> crate::types::ApiKeyRecord {
        serde_json::from_value(json!({
            "keyId": "k", "account": "alice", "label": "", "expiresAt": expires_at,
        }))
        .unwrap()
    };
    let person = Caller::ApiKey {
        key: "k".into(),
        account: "alice".into(),
    };
    for (expires_at, reaches) in [(1, false), (u64::MAX, true)] {
        let _prev = s.accounts.api_keys.insert("k".into(), key(expires_at));
        assert_eq!(key_reaches(&s, &person, "dst", "send", false), reaches);
    }
}

/// A deployment's hub reaches only an `allowHub` method, and `allowApps` never admits it,
/// not even `*`; an app of the target's own organization is never taken for the hub.
#[test]
fn a_hub_reaches_only_allow_hub_methods() {
    let abi = calimero_app_host::Abi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "nudge": { "kind": "call", "allowHub": true },
            "any": { "kind": "call", "allowApps": ["*"] },
            "both": { "kind": "call", "allowHub": true, "allowApps": ["*"] },
        }
    }))
    .unwrap();
    let prepared = Prepared {
        hash: String::new(),
        abi,
        inner: std::sync::Arc::new(()),
    };
    let hub = Caller::App {
        app: "hub".to_owned(),
    };
    let check = |method: &str, from_hub: bool| {
        abi_check(
            &prepared, method, &hub, false, false, false, false, false, from_hub,
        )
        .map_err(|e| e.details["code"].clone())
    };
    assert_eq!(check("nudge", true), Ok(()));
    assert_eq!(check("both", true), Ok(()));
    assert_eq!(check("any", true), Err(json!("Forbidden")));
    assert_eq!(check("nudge", false), Err(json!("Forbidden")));
    assert_eq!(check("any", false), Ok(()));
}
