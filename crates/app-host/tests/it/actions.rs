//! Actions, outbound HTTP and the run's wall-clock deadline in host calls.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use std::time::Duration;

use std::time::Instant;

use calimero_app_host::{
    subcall_key, ActionHost, HostDenied, HttpHost, HttpRequest, HttpResponse, InvocationKind,
    Status, TrapKind, UnitMeter, Usage, DEFAULT_ACTION_WALL_SECS, USAGE_BAD_UNIT,
    USAGE_NOT_METERED, WALL_CLOCK_EXCEEDED,
};

use crate::common::{base, compute_inv, compute_run, core_for, inv};

/// An action's key, which a remote side takes as its idempotency key, is the app's own: under
/// the app's key, two apps whose runs carry the same unique ids start actions of different
/// keys, neither of them the guessable unique id, and the same app always the same one.
#[test]
fn an_actions_key_is_the_apps_own_and_not_guessable() {
    let state = base(&[]);
    let start = |key: [u8; 32]| {
        let mut host = core_for(&state, &inv(InvocationKind::Call)).with_mac_key(key);
        host.start_action("enrich", b"{}").unwrap().unwrap()
    };
    let (a, b) = (start([1; 32]), start([2; 32]));
    assert_ne!(a, b, "two apps never share an action's key");
    assert_eq!(a, start([1; 32]), "every node names it alike");
    assert_ne!(a, "a.3.42.0");
    assert_eq!(a, calimero_app_host::action_id(&[1; 32], "3.42.0"));
    assert_eq!(a.len(), 2 + 32, "{a}");
}

/// A logged run starts actions: a call, a timer tick or a delivered xcall, each with its own
/// unique ids. A view, an action, init or a migration does not.
#[test]
fn logged_runs_start_actions_and_others_do_not() {
    let state = base(&[]);
    for kind in [
        InvocationKind::Call,
        InvocationKind::Timer,
        InvocationKind::XcallDeliver,
    ] {
        let mut host = core_for(&state, &inv(kind));
        assert_eq!(
            host.start_action("enrich", b"{}"),
            Ok(Ok("a.3.42.0".to_owned())),
            "{kind:?}"
        );
    }
    for kind in [
        InvocationKind::View,
        InvocationKind::Action,
        InvocationKind::Init,
        InvocationKind::Migrate,
    ] {
        let mut host = core_for(&state, &inv(kind));
        assert!(
            matches!(host.start_action("enrich", b"{}"), Err(HostDenied(_))),
            "{kind:?}"
        );
    }
}

/// Only a plain action reports usage: every other kind of run, a compute run included, is
/// refused, and an action on a node that keeps no counters gets the soft error.
#[test]
fn only_a_plain_action_reports_usage() {
    let state = base(&[]);
    let units = UnitMeter::default();
    let runner = || Arc::new(Runner::default()) as Arc<dyn ActionHost>;
    for kind in [
        InvocationKind::Call,
        InvocationKind::Timer,
        InvocationKind::XcallDeliver,
        InvocationKind::View,
        InvocationKind::Init,
        InvocationKind::Migrate,
    ] {
        let mut host = core_for(&state, &inv(kind))
            .with_action(runner())
            .with_units(units.clone());
        assert!(
            matches!(host.action_usage("tokens", 1), Err(HostDenied(_))),
            "{kind:?}"
        );
    }
    let mut compute = core_for(&state, &compute_inv(compute_run("r", &[])))
        .with_action(runner())
        .with_units(units.clone());
    assert!(matches!(
        compute.action_usage("tokens", 1),
        Err(HostDenied(_))
    ));
    assert!(units.totals().is_empty(), "a refused report counts nothing");

    let mut unmetered = core_for(&state, &inv(InvocationKind::Action)).with_action(runner());
    assert_eq!(
        unmetered.action_usage("tokens", 1),
        Ok(Err(USAGE_NOT_METERED.to_owned()))
    );
    let mut action = core_for(&state, &inv(InvocationKind::Action))
        .with_action(runner())
        .with_units(units.clone());
    assert_eq!(action.action_usage("tokens_in:m-1", 5), Ok(Ok(())));
    assert_eq!(action.action_usage("tokens_in:m-1", 2), Ok(Ok(())));
    assert_eq!(
        action.action_usage("Tokens", 1),
        Ok(Err(USAGE_BAD_UNIT.to_owned()))
    );
    assert_eq!(units.totals(), [("tokens_in:m-1".to_owned(), 7)].into());
}

#[test]
fn actions_send_http_and_calls_record_what_they_send() {
    let state = base(&[(b"k", b"v")]);
    let runner = Arc::new(Runner::default());
    let mut action = core_for(&state, &inv(InvocationKind::Action))
        .with_action(Arc::clone(&runner) as Arc<dyn ActionHost>)
        .with_http(Arc::new(Echo));
    assert!(
        action.storage_get(b"k").is_err(),
        "an action has no state access"
    );
    assert_eq!(action.action_key().unwrap(), "a.1.1.0");
    assert_eq!(
        action.action_view("company", b"{}"),
        Ok(Ok(b"\"company\"".to_vec()))
    );
    // The node's reserved views and commands are never an action's, and reach no host.
    for reserved in ["__secrets", "__run"] {
        assert_eq!(
            action.action_view(reserved, b"{}"),
            Ok(Err(calimero_app_host::ACTION_RESERVED_METHOD.to_owned()))
        );
    }
    assert_eq!(
        action.action_call("__upgrade", b"{}"),
        Ok(Err(calimero_app_host::ACTION_RESERVED_METHOD.to_owned()))
    );
    assert!(runner.calls.lock().unwrap().is_empty());
    // The same call twice gets two keys; a retry would get the same two.
    action.action_call("apply", b"{}").unwrap().unwrap();
    action.action_call("apply", b"{}").unwrap().unwrap();
    action.action_call("apply", b"{\"x\":1}").unwrap().unwrap();
    let calls = runner.calls.lock().unwrap().clone();
    assert_eq!(calls[0].1, subcall_key("a.1.1.0", "apply", b"{}", 0));
    assert_eq!(calls[1].1, subcall_key("a.1.1.0", "apply", b"{}", 1));
    assert_eq!(calls[2].1, subcall_key("a.1.1.0", "apply", b"{\"x\":1}", 0));
    let sent = action
        .http_send(&get("https://enrich.test/v1"))
        .unwrap()
        .unwrap();
    assert_eq!(sent.body, b"https://enrich.test/v1");

    // An action's exchanges are not recorded: it has no entry of its own.
    let out = action.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.http.is_empty());

    // A call has no action context; it sends HTTP and records the exchange for its entry,
    // whatever its status. Views and `init` send none.
    let mut call = core_for(&state, &inv(InvocationKind::Call))
        .with_action(Arc::clone(&runner) as Arc<dyn ActionHost>)
        .with_http(Arc::new(Echo));
    assert!(call.action_key().is_err());
    assert!(call.action_call("apply", b"{}").is_err());
    let mut big = get("https://enrich.test/v1");
    big.method = "POST".into();
    big.body = vec![b'x'; calimero_app_host::MAX_RECORDED_BODY_BYTES + 10];
    assert_eq!(
        call.http_send(&big).unwrap().unwrap().body,
        b"https://enrich.test/v1"
    );
    let out = call.finish(
        Status::AppError {
            code: "Nope".into(),
            message: String::new(),
        },
        Vec::new(),
        Usage::default(),
    );
    assert_eq!(out.http.len(), 1);
    assert_eq!(
        out.http[0].request.body.len(),
        calimero_app_host::MAX_RECORDED_BODY_BYTES
    );
    assert_eq!(
        out.http[0].request_body_len,
        calimero_app_host::MAX_RECORDED_BODY_BYTES + 10
    );
    assert_eq!(out.http[0].response.as_ref().unwrap().status, 200);
    for kind in [InvocationKind::View, InvocationKind::Init] {
        let mut run = core_for(&state, &inv(kind)).with_http(Arc::new(Echo));
        assert!(
            run.http_send(&get("https://enrich.test/v1")).is_err(),
            "{kind:?}"
        );
    }
    let mut view = core_for(&state, &inv(InvocationKind::View)).with_http(Arc::new(Echo));
    assert!(view.start_action("enrich", b"{}").is_err());
    assert_eq!(DEFAULT_ACTION_WALL_SECS, 10);
}

/// The run's deadline holds in host calls too. A call that comes back past it ends the
/// run `Timeout` (`WALL_CLOCK_EXCEEDED`, as the engine's own deadline does), whatever the
/// guest would do next, and one made past it is not sent; within it, nothing changes.
#[test]
fn a_host_call_past_the_runs_deadline_ends_it_timed_out() {
    let state = base(&[]);
    let slow = Arc::new(Slow {
        delay: Duration::from_millis(50),
        sent: std::sync::Mutex::new(0),
    });
    let mut run = core_for(&state, &inv(InvocationKind::Call))
        .with_http(Arc::clone(&slow) as Arc<dyn HttpHost>)
        .with_deadline(Instant::now() + Duration::from_millis(20));
    let e = run.http_send(&get("https://enrich.test/v1")).unwrap_err();
    assert_eq!(e.0, WALL_CLOCK_EXCEEDED);
    assert!(run.http_send(&get("https://enrich.test/v2")).is_err());
    assert_eq!(
        *slow.sent.lock().unwrap(),
        1,
        "nothing is sent past the deadline"
    );
    // Whatever status the engine reports for the trap, the run timed out.
    let out = run.finish(
        Status::Trap {
            kind: TrapKind::HostDenied,
            detail: WALL_CLOCK_EXCEEDED.to_owned(),
        },
        Vec::new(),
        Usage::default(),
    );
    assert_eq!(
        out.status,
        Status::Trap {
            kind: TrapKind::Timeout,
            detail: WALL_CLOCK_EXCEEDED.to_owned(),
        }
    );
    assert!(out.http.is_empty(), "a timed-out exchange is not recorded");

    let mut within = core_for(&state, &inv(InvocationKind::Call))
        .with_http(slow as Arc<dyn HttpHost>)
        .with_deadline(Instant::now() + Duration::from_secs(60));
    assert!(within
        .http_send(&get("https://enrich.test/v1"))
        .unwrap()
        .is_ok());
    let out = within.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.status, Status::Ok);
    assert_eq!(out.http.len(), 1);
}

/// A run cut while it waits in a host call ends there, so the guest does not act on the answer it
/// did not get, and nothing it asks for after that is sent.
#[test]
fn a_host_call_of_a_run_that_was_cut_ends_it() {
    struct CutMeanwhile(Arc<AtomicBool>, AtomicU32);
    impl HttpHost for CutMeanwhile {
        fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, String> {
            let _before = self.1.fetch_add(1, Ordering::Relaxed);
            self.0.store(true, Ordering::Release);
            Err("the node is shutting down".to_owned())
        }
    }
    let state = base(&[]);
    let cut = Arc::<AtomicBool>::default();
    let host = Arc::new(CutMeanwhile(Arc::clone(&cut), AtomicU32::new(0)));
    let mut run = core_for(&state, &inv(InvocationKind::Action))
        .with_http(Arc::clone(&host) as Arc<dyn HttpHost>)
        .with_cut(cut);
    assert!(run.http_send(&get("https://enrich.test/v1")).is_err());
    assert!(run.http_send(&get("https://enrich.test/v2")).is_err());
    assert_eq!(
        host.1.load(Ordering::Relaxed),
        1,
        "nothing is sent once cut"
    );
}

#[test]
fn started_actions_leave_only_with_an_ok_run() {
    let state = base(&[]);
    let mut host = core_for(&state, &inv(InvocationKind::Call));
    let id = host.start_action("enrich", b"{}").unwrap().unwrap();
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.actions.len(), 1);
    assert_eq!(out.actions[0].id, id);
    let mut host = core_for(&state, &inv(InvocationKind::Call));
    host.start_action("enrich", b"{}").unwrap().unwrap();
    let out = host.finish(
        Status::Trap {
            kind: calimero_app_host::TrapKind::Fault,
            detail: String::new(),
        },
        Vec::new(),
        Usage::default(),
    );
    assert!(out.actions.is_empty());
}

/// A run attempted on an async worker makes no call that waits or reaches outside: each is
/// refused before its host hears of it, so running again in full makes it once.
#[test]
fn an_attempt_ends_before_a_call_that_waits_reaches_its_host() {
    let state = base(&[]);
    let http = Arc::new(Slow {
        delay: Duration::ZERO,
        sent: std::sync::Mutex::new(0),
    });
    let far = Instant::now() + Duration::from_secs(60);
    let request = get("https://api.example.com/v1/x");
    let host =
        |kind| core_for(&state, &inv(kind)).with_http(Arc::clone(&http) as Arc<dyn HttpHost>);
    let mut attempt = host(InvocationKind::Call).with_attempt(far);
    assert!(attempt.http_send(&request).is_err());
    assert_eq!(*http.sent.lock().unwrap(), 0);
    let mut full = host(InvocationKind::Call);
    assert!(full.http_send(&request).unwrap().is_ok());
    assert_eq!(*http.sent.lock().unwrap(), 1);

    let runner = Arc::new(Runner::default());
    let mut action = host(InvocationKind::Action)
        .with_action(Arc::clone(&runner) as Arc<dyn ActionHost>)
        .with_attempt(far);
    assert!(action.action_call("m", b"{}").is_err());
    assert!(runner.calls.lock().unwrap().is_empty());
}

/// An attempt makes light calls until its time is up, then none; a run in full has no such
/// time.
#[test]
fn an_attempt_makes_no_host_call_from_its_time_on() {
    let run = || core_for(&base(&[]), &inv(InvocationKind::Call));
    let now = Instant::now();
    assert_eq!(
        run()
            .with_attempt(now + Duration::from_secs(60))
            .begin_call(),
        Ok(())
    );
    assert!(run().with_attempt(now).begin_call().is_err());
    assert_eq!(run().begin_call(), Ok(()));
}

/// Records what an action asked of the node.
#[derive(Default)]
struct Runner {
    calls: std::sync::Mutex<Vec<(String, String)>>,
}

struct Echo;

fn get(url: &str) -> HttpRequest {
    HttpRequest {
        method: "GET".into(),
        url: url.into(),
        headers: Vec::new(),
        body: Vec::new(),
    }
}

/// An outbound host that answers after `delay`, counting what it was sent.
struct Slow {
    delay: Duration,
    sent: std::sync::Mutex<u32>,
}

impl ActionHost for Runner {
    fn key(&self) -> String {
        "a.1.1.0".to_owned()
    }
    fn view(&self, method: &str, _args: &[u8]) -> Result<Vec<u8>, String> {
        Ok(format!("\"{method}\"").into_bytes())
    }
    fn call(&self, method: &str, _args: &[u8], key: &str) -> Result<Vec<u8>, String> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_owned(), key.to_owned()));
        Ok(b"null".to_vec())
    }
}

impl HttpHost for Echo {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, String> {
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: request.url.clone().into_bytes(),
        })
    }
}

impl HttpHost for Slow {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, String> {
        *self.sent.lock().unwrap() += 1;
        std::thread::sleep(self.delay);
        Echo.send(request)
    }
}
