//! Cross-app calls: the queued outbox and synchronous calls, views and batches.

use std::sync::Arc;

use calimero_app_host::{
    InvocationKind, Status, Usage, MAX_XCALLS, XCALL_BAD_TARGET, XCALL_TOO_MANY,
};

use crate::common::{base, core_for, inv};

#[test]
fn xcalls_wait_in_the_outbox_and_go_only_with_an_ok_run() {
    let state = base(&[]);
    let mut host = core_for(&state, &inv(InvocationKind::Call));
    assert_eq!(host.xcall_send("other", "deliver", b"{}"), Ok(Ok(())));
    assert_eq!(
        host.xcall_send("other", "__blob", b"{}"),
        Ok(Err(XCALL_BAD_TARGET.to_owned()))
    );
    assert_eq!(
        host.xcall_send("", "m", b"{}"),
        Ok(Err(XCALL_BAD_TARGET.to_owned()))
    );
    for _ in 1..MAX_XCALLS {
        host.xcall_send("other", "m", b"{}").unwrap().unwrap();
    }
    assert_eq!(
        host.xcall_send("other", "m", b"{}"),
        Ok(Err(XCALL_TOO_MANY.to_owned()))
    );
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.xcalls.len(), MAX_XCALLS);
    assert_eq!(out.xcalls[0].method, "deliver");

    let mut failed = core_for(&state, &inv(InvocationKind::Call));
    failed.xcall_send("other", "m", b"{}").unwrap().unwrap();
    let out = failed.finish(
        Status::AppError {
            code: "No".into(),
            message: "{}".into(),
        },
        Vec::new(),
        Usage::default(),
    );
    assert!(out.xcalls.is_empty(), "a failed run sends nothing");

    for kind in [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Migrate,
    ] {
        let mut host = core_for(&state, &inv(kind));
        assert!(host.xcall_send("other", "m", b"{}").is_err(), "{kind:?}");
    }
    let mut delivery = core_for(&state, &inv(InvocationKind::XcallDeliver));
    assert_eq!(delivery.xcall_send("other", "m", b"{}"), Ok(Ok(())));
}

#[test]
fn a_batch_is_checked_counted_and_keyed_as_the_same_xcalls_in_sequence() {
    use calimero_app_host::XcallKind::{Call, View};
    use calimero_app_host::{
        sync_xcall_key, MAX_SYNC_XCALLS, XCALL_BAD_TARGET, XCALL_SYNC_SELF, XCALL_SYNC_TOO_MANY,
        XCALL_SYNC_UNAVAILABLE,
    };
    let state = base(&[]);
    let apps = Arc::new(OtherApps::default());
    let with = |kind| {
        core_for(&state, &inv(kind))
            .with_xcall_host(Arc::clone(&apps) as Arc<dyn calimero_app_host::XcallHost>)
    };

    // One call before the batch, then a batch of two identical calls, a view, the app
    // itself and a reserved method: answers in order, refusals in place.
    let mut run = with(InvocationKind::Call);
    run.xcall_call("captcha", "verify", b"{}").unwrap().unwrap();
    let answers = run
        .xcall_batch(&[
            request(Call, "captcha", "verify"),
            request(View, "captcha", "status"),
            request(Call, "captcha", "verify"),
            request(Call, "app", "verify"),
            request(Call, "captcha", "__upgrade"),
        ])
        .unwrap();
    assert_eq!(
        answers,
        vec![
            Ok(b"true".to_vec()),
            Ok(b"\"captcha.status\"".to_vec()),
            Ok(b"true".to_vec()),
            Err(XCALL_SYNC_SELF.to_owned()),
            Err(XCALL_BAD_TARGET.to_owned()),
        ]
    );
    // The node got the three that passed in one batch; the calls' keys are the ones the
    // same calls made one after another would have had (occurrences 1 and 2).
    assert_eq!(*apps.batches.lock().unwrap(), vec![3]);
    let keys: Vec<String> = apps
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.2.clone())
        .collect();
    assert_eq!(
        keys,
        (0..3)
            .map(|n| sync_xcall_key("run-key", "captcha", "verify", b"{}", n))
            .collect::<Vec<_>>()
    );
    // A call after the batch carries on the count.
    run.xcall_call("captcha", "verify", b"{}").unwrap().unwrap();
    assert_eq!(
        apps.calls.lock().unwrap()[3].2,
        sync_xcall_key("run-key", "captcha", "verify", b"{}", 3)
    );

    // Each request counts: 2 + 13 made, so a batch of two would pass 16 and is refused
    // whole, nothing counted; one more still fits, then nothing does.
    let mut busy = with(InvocationKind::Call);
    for _ in 0..MAX_SYNC_XCALLS - 3 {
        busy.xcall_view("captcha", "status", b"{}")
            .unwrap()
            .unwrap();
    }
    let two = [
        request(View, "captcha", "status"),
        request(View, "other", "status"),
    ];
    busy.xcall_batch(&two)
        .unwrap()
        .into_iter()
        .for_each(|a| drop(a.unwrap()));
    let refused = busy
        .xcall_batch(&[two[0].clone(), two[1].clone(), request(Call, "app", "x")])
        .unwrap();
    assert_eq!(
        refused,
        vec![
            Err(XCALL_SYNC_TOO_MANY.to_owned()),
            Err(XCALL_SYNC_TOO_MANY.to_owned()),
            Err(XCALL_SYNC_SELF.to_owned()),
        ]
    );
    busy.xcall_batch(&two[..1]).unwrap()[0].clone().unwrap();
    assert_eq!(
        busy.xcall_batch(&two[..1]).unwrap(),
        vec![Err(XCALL_SYNC_TOO_MANY.to_owned())]
    );

    // An empty batch answers nothing and reaches nothing.
    let before = apps.batches.lock().unwrap().len();
    assert_eq!(with(InvocationKind::Call).xcall_batch(&[]), Ok(Vec::new()));
    assert_eq!(apps.batches.lock().unwrap().len(), before);

    // Views batch views only; a call in a view's batch, or any batch where synchronous
    // xcalls are not made, is refused outright.
    assert!(with(InvocationKind::View)
        .xcall_batch(&[request(View, "captcha", "status")])
        .is_ok());
    assert!(with(InvocationKind::View)
        .xcall_batch(&[
            request(View, "captcha", "status"),
            request(Call, "captcha", "verify")
        ])
        .is_err());
    for kind in [InvocationKind::XcallDeliver, InvocationKind::Init] {
        assert!(with(kind)
            .xcall_batch(&[request(View, "captcha", "status")])
            .is_err());
    }
    // Without the node's host, each request is told so.
    assert_eq!(
        core_for(&state, &inv(InvocationKind::Call)).xcall_batch(&[
            request(View, "captcha", "status"),
            request(View, "app", "x")
        ]),
        Ok(vec![
            Err(XCALL_SYNC_UNAVAILABLE.to_owned()),
            Err(XCALL_SYNC_SELF.to_owned()),
        ])
    );
}

#[test]
fn synchronous_xcalls_are_keyed_bounded_and_one_hop_deep() {
    use calimero_app_host::{
        sync_xcall_key, MAX_SYNC_XCALLS, XCALL_SYNC_SELF, XCALL_SYNC_TOO_MANY,
        XCALL_SYNC_UNAVAILABLE,
    };
    let state = base(&[]);
    let apps = Arc::new(OtherApps::default());
    let with = |kind| {
        core_for(&state, &inv(kind))
            .with_xcall_host(Arc::clone(&apps) as Arc<dyn calimero_app_host::XcallHost>)
    };
    let mut call = with(InvocationKind::Call);
    assert_eq!(
        call.xcall_call("captcha", "verify", b"{}"),
        Ok(Ok(b"true".to_vec()))
    );
    call.xcall_call("captcha", "verify", b"{}")
        .unwrap()
        .unwrap();
    assert_eq!(
        call.xcall_view("captcha", "status", b"{}"),
        Ok(Ok(b"\"captcha.status\"".to_vec()))
    );
    // Identical calls get keys by occurrence, so a re-run of the caller replays both.
    let calls = apps.calls.lock().unwrap().clone();
    assert_eq!(
        calls[0].2,
        sync_xcall_key("run-key", "captcha", "verify", b"{}", 0)
    );
    assert_eq!(
        calls[1].2,
        sync_xcall_key("run-key", "captcha", "verify", b"{}", 1)
    );
    // Soft refusals: the app itself, a reserved method, an oversized answer.
    assert_eq!(
        call.xcall_call("app", "verify", b"{}"),
        Ok(Err(XCALL_SYNC_SELF.to_owned()))
    );
    assert!(call
        .xcall_call("captcha", "__upgrade", b"{}")
        .unwrap()
        .is_err());
    assert!(call.xcall_call("captcha", "huge", b"{}").unwrap().is_err());
    // Past the per-run cap.
    let mut busy = with(InvocationKind::Call);
    for _ in 0..MAX_SYNC_XCALLS {
        busy.xcall_view("captcha", "status", b"{}")
            .unwrap()
            .unwrap();
    }
    assert_eq!(
        busy.xcall_view("captcha", "status", b"{}"),
        Ok(Err(XCALL_SYNC_TOO_MANY.to_owned()))
    );
    // Actions call (timers too, like calls); views only read; a delivered xcall, init and a
    // migration reach nothing.
    assert!(with(InvocationKind::Action)
        .xcall_call("captcha", "verify", b"{}")
        .is_ok());
    assert!(with(InvocationKind::View)
        .xcall_call("captcha", "verify", b"{}")
        .is_err());
    assert!(with(InvocationKind::View)
        .xcall_view("captcha", "status", b"{}")
        .is_ok());
    for kind in [InvocationKind::XcallDeliver, InvocationKind::Init] {
        assert!(with(kind).xcall_call("captcha", "verify", b"{}").is_err());
        assert!(with(kind).xcall_view("captcha", "status", b"{}").is_err());
    }
    // Without the node's host, the guest is told so.
    assert_eq!(
        core_for(&state, &inv(InvocationKind::Call)).xcall_call("captcha", "verify", b"{}"),
        Ok(Err(XCALL_SYNC_UNAVAILABLE.to_owned()))
    );
}

/// An attempt's xcalls are refused before the other app hears of them.
#[test]
fn an_attempt_calls_no_other_app() {
    use calimero_app_host::XcallKind::Call;
    let state = base(&[]);
    let apps = Arc::new(OtherApps::default());
    let host = || {
        core_for(&state, &inv(InvocationKind::Call))
            .with_xcall_host(Arc::clone(&apps) as Arc<dyn calimero_app_host::XcallHost>)
    };
    let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut attempt = host().with_attempt(far);
    assert!(attempt.xcall_call("other", "m", b"{}").is_err());
    assert!(attempt.xcall_view("other", "m", b"{}").is_err());
    assert!(attempt.xcall_batch(&[request(Call, "other", "m")]).is_err());
    assert!(apps.calls.lock().unwrap().is_empty());
    assert!(host().xcall_call("other", "m", b"{}").unwrap().is_ok());
    assert_eq!(apps.calls.lock().unwrap().len(), 1);
}

/// A node's reach into other apps, recording what it was asked.
#[derive(Default)]
struct OtherApps {
    calls: std::sync::Mutex<Vec<(String, String, String)>>,
    /// Each batch it was handed, by the length of the list.
    batches: std::sync::Mutex<Vec<usize>>,
}

fn request(
    kind: calimero_app_host::XcallKind,
    app: &str,
    method: &str,
) -> calimero_app_host::XcallRequest {
    calimero_app_host::XcallRequest {
        kind,
        app: app.to_owned(),
        method: method.to_owned(),
        args: b"{}".to_vec(),
    }
}

impl calimero_app_host::XcallHost for OtherApps {
    fn key(&self) -> String {
        "run-key".to_owned()
    }
    fn call(&self, app: &str, method: &str, _args: &[u8], key: &str) -> Result<Vec<u8>, String> {
        self.calls
            .lock()
            .unwrap()
            .push((app.to_owned(), method.to_owned(), key.to_owned()));
        if method == "huge" {
            return Ok(vec![
                b' ';
                calimero_app_host::MAX_SYNC_XCALL_RESULT_BYTES + 1
            ]);
        }
        Ok(b"true".to_vec())
    }
    fn view(&self, app: &str, method: &str, _args: &[u8]) -> Result<Vec<u8>, String> {
        Ok(format!("\"{app}.{method}\"").into_bytes())
    }
    fn batch(&self, requests: &[calimero_app_host::SyncXcall<'_>]) -> Vec<Result<Vec<u8>, String>> {
        self.batches.lock().unwrap().push(requests.len());
        requests
            .iter()
            .map(|r| match r.key {
                Some(key) => self.call(r.app, r.method, r.args, key),
                None => self.view(r.app, r.method, r.args),
            })
            .collect()
    }
}
