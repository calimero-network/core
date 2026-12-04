//! Actions and outbound HTTP, as a run uses them.
//!
//! A logged call starts an action (`start-action`); the action later runs on the leader,
//! outside the log, and reaches its app only through the node's [`ActionHost`]
//! (`action.view`, `action.call`). Calls, timers, deliveries and actions may send HTTP
//! through the node's [`HttpHost`]; a logged run records each exchange for its entry.
//! Spec: [Actions](https://calimero-network.github.io/core/protocol/execution/#actions-component-apps),
//! [Outbound HTTP](https://calimero-network.github.io/core/protocol/execution/#outbound-http-from-component-calls).

use std::sync::Arc;

use ring::hmac;

use super::{args_hash, next_occurrence, HostCore};
use crate::action::{
    subcall_key, ActionHost, ActionStart, HttpExchange, HttpRequest, HttpResponse,
    MAX_ACTION_SUBCALLS, MAX_HTTP_BODY_BYTES, MAX_HTTP_REQUESTS, MAX_STARTED_ACTIONS,
};
use crate::types::{HostDenied, InvocationKind};
use crate::units::USAGE_NOT_METERED;

/// An action's `view` or `call` of a reserved `__` method: the node's own views
/// (`__secrets`, `__run`, `__pipeline_run`) and commands are its routes', never an app's,
/// so an action cannot read its app's secret fingerprints through them.
pub const ACTION_RESERVED_METHOD: &str = "reserved method";
/// The refusal of an `action.*` call outside an action, or without the node's runner.
const NOT_AN_ACTION: &str = "only an action has an action context";

impl HostCore {
    /// Starts a durable action: logged calls only (calls, timers, deliveries). The action is
    /// queued on the outcome, logged as started with the entry only if the run ends `Ok`,
    /// and run by the leader's runner after. Its key ([`Self::action_id`], from the run's
    /// unique id) is returned. More than [`MAX_STARTED_ACTIONS`] is the WIT result's error.
    pub fn start_action(
        &mut self,
        method: &str,
        args: &[u8],
    ) -> Result<Result<String, String>, HostDenied> {
        let bytes = method.len().saturating_add(args.len());
        self.burn_bytes(bytes);
        if !self.is_logged_call() {
            return Err(self.denied("start_action"));
        }
        if self.started.len() >= MAX_STARTED_ACTIONS {
            return Ok(Err("too many actions started".to_owned()));
        }
        if method.is_empty() || method.starts_with("__") {
            return Ok(Err("not an action".to_owned()));
        }
        if let Err(limit) = self.charge(bytes) {
            return Ok(Err(limit.to_string()));
        }
        let unique = self.unique_id()?;
        let id = self.action_id(&unique);
        self.started.push(ActionStart {
            id: id.clone(),
            method: method.to_owned(),
            args: args.to_vec(),
        });
        Ok(Ok(id))
    }

    /// An action's key: [`action_id`] under the app's key ([`HostCore::with_mac_key`]).
    /// Without a key (a host its embedder gave none, as a test's): `a.<unique id>`.
    pub(crate) fn action_id(&self, unique: &str) -> String {
        match &self.mac_key {
            Some(key) => keyed_action_id(key, unique),
            None => format!("a.{unique}"),
        }
    }

    /// This action run's key: actions only.
    pub fn action_key(&self) -> Result<String, HostDenied> {
        Ok(self.action_host()?.key())
    }

    /// Runs view `method` for the action.
    pub fn action_view(
        &mut self,
        method: &str,
        args: &[u8],
    ) -> Result<Result<Vec<u8>, String>, HostDenied> {
        let Some(host) = self.begin_subcall(method, args)? else {
            return Ok(Err(ACTION_RESERVED_METHOD.to_owned()));
        };
        let answer = self.blocking(|_| host.view(method, args))?;
        Ok(self.answered(answer))
    }

    /// Runs `method` as one logged call for the action, under the [`subcall_key`] of this
    /// (method, args) pair's next occurrence in the run.
    pub fn action_call(
        &mut self,
        method: &str,
        args: &[u8],
    ) -> Result<Result<Vec<u8>, String>, HostDenied> {
        let Some(host) = self.begin_subcall(method, args)? else {
            return Ok(Err(ACTION_RESERVED_METHOD.to_owned()));
        };
        let occurrence =
            next_occurrence(&mut self.occurrences, (method.to_owned(), args_hash(args)));
        let key = subcall_key(&host.key(), method, args, occurrence);
        let answer = self.blocking(|_| host.call(method, args, &key))?;
        Ok(self.answered(answer))
    }

    /// Adds `amount` to the app's counter of `unit`: plain actions only, which run once, on the
    /// leader. A malformed unit, a 33rd unit and a node that keeps no counters are soft errors.
    pub fn action_usage(
        &mut self,
        unit: &str,
        amount: u64,
    ) -> Result<Result<(), String>, HostDenied> {
        self.burn_bytes(unit.len());
        let _host = self.action_host()?;
        let Some(units) = &self.units else {
            return Ok(Err(USAGE_NOT_METERED.to_owned()));
        };
        Ok(units.add(unit, amount).map_err(str::to_owned))
    }

    /// Sends a run's outgoing HTTP request through the node's gate: actions, calls, timers
    /// and deliveries; views, `init`, migrations and compute runs are denied. Past
    /// [`MAX_HTTP_REQUESTS`] or a body over [`MAX_HTTP_BODY_BYTES`] the request is not sent
    /// and the guest gets the error. A logged run records the exchange for its entry
    /// ([`HttpExchange`]), so followers and replays read it and never fetch again.
    pub fn http_send(
        &mut self,
        request: &HttpRequest,
    ) -> Result<Result<HttpResponse, String>, HostDenied> {
        self.burn_bytes(request_bytes(request));
        let logged = self.is_logged_call();
        if self.is_compute() || (!logged && self.inv.kind != InvocationKind::Action) {
            return Err(HostDenied::new(
                "outgoing http is not allowed in views, init or migrations",
            ));
        }
        if self.http_requests >= MAX_HTTP_REQUESTS {
            return Ok(Err("too many requests in one run".to_owned()));
        }
        if request.body.len() > MAX_HTTP_BODY_BYTES {
            return Ok(Err("request body too large".to_owned()));
        }
        self.http_requests += 1;
        let response = self.blocking(|core| core.http.send(request))?;
        self.burn_bytes(response.as_ref().map_or_else(String::len, |r| r.body.len()));
        if logged {
            self.http_log.push(HttpExchange::record(request, &response));
        }
        Ok(response)
    }

    /// What `action.view` and `action.call` check first: the bytes owed, the subcall cap
    /// and the action context. `None` for a reserved `__` method.
    fn begin_subcall(
        &mut self,
        method: &str,
        args: &[u8],
    ) -> Result<Option<Arc<dyn ActionHost>>, HostDenied> {
        self.burn_bytes(method.len().saturating_add(args.len()));
        if self.subcalls >= MAX_ACTION_SUBCALLS {
            return Err(HostDenied::new("too many calls in one action run"));
        }
        self.subcalls += 1;
        let host = self.action_host()?;
        Ok((!method.starts_with("__")).then_some(host))
    }

    /// The node's runner, in a plain action that has one.
    fn action_host(&self) -> Result<Arc<dyn ActionHost>, HostDenied> {
        match (&self.action, self.inv.kind) {
            (Some(host), InvocationKind::Action) if !self.is_compute() => Ok(Arc::clone(host)),
            _ => Err(HostDenied::new(NOT_AN_ACTION)),
        }
    }
}

/// The bytes an HTTP request hands the host: URL, headers and body.
fn request_bytes(request: &HttpRequest) -> usize {
    request.headers.iter().fold(
        request.url.len().saturating_add(request.body.len()),
        |n, (k, v)| n.saturating_add(k.len()).saturating_add(v.len()),
    )
}

/// An action's key: `a.` and 32 hex characters of HMAC-SHA256 under the app's key over the
/// unique id of the run that started it, so no one outside the app can guess it and two apps'
/// actions never share one, while every node computes it alike (a remote side takes it as its
/// idempotency key). The node names an action a client starts directly the same way.
#[must_use]
pub fn action_id(app_mac_key: &[u8; 32], unique: &str) -> String {
    keyed_action_id(&hmac::Key::new(hmac::HMAC_SHA256, app_mac_key), unique)
}

fn keyed_action_id(key: &hmac::Key, unique: &str) -> String {
    let tag = hmac::sign(key, format!("calimero.action-id.v1|{unique}").as_bytes());
    format!("a.{}", hex::encode(&tag.as_ref()[..16]))
}
