//! Method attributes from the bundle's signed ABI; the host checks them before `handle`.

use std::collections::BTreeMap;
use std::time::Duration;

use calimero_app_wit::names_compute_world;
use serde_json::{Map, Value};

use crate::engine::PrepareError;

/// ABI versions this host reads. A bundle declares its own in `abiVersion`.
pub const SUPPORTED_ABI_VERSIONS: &[u64] = &[1];

/// Most fuel a compute method may declare; about the wall cap of CPU at 1 G fuel per second.
pub const MAX_COMPUTE_FUEL: u64 = 1_000_000_000_000;
/// Most memory a compute method may declare.
pub const MAX_COMPUTE_MEMORY_MIB: u32 = 4_096;
/// Most wall time a compute method may declare.
pub const MAX_COMPUTE_WALL_SECS: u32 = 900;
/// An action's wall time when it declares none.
pub const DEFAULT_ACTION_WALL_SECS: u32 = 10;
/// Most wall time an action may declare.
pub const MAX_ACTION_WALL_SECS: u32 = 300;

/// What a method is for; timers are the only methods with an interval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MethodKind {
    Init,
    Call,
    View,
    Timer,
    /// Runs outside the log on the leader, with outbound HTTP; started, never called.
    /// `wall_secs` is its declared budget, its outbound requests' too.
    Action {
        wall_secs: u32,
    },
    /// Runs on a job node under these caps; only the node starts it.
    Compute(ComputeCaps),
}

/// What a compute method declares: its budget and the method that receives its outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputeCaps {
    pub fuel: u64,
    pub memory_mib: u32,
    pub wall_secs: u32,
    /// The ABI name of the `computeResult` method.
    pub result: String,
}

/// One method's attributes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MethodAbi {
    pub kind: MethodKind,
    /// Needs the owner's passkey confirmation; never runs as a view.
    pub confirm: bool,
    /// Callable without signing in.
    pub public: bool,
    /// A timer's interval; `Some` exactly for timers.
    pub every: Option<Duration>,
    /// Accepts `Caller::System`.
    pub allow_system: bool,
    /// The apps whose xcalls it accepts (`Caller::App`); `"*"` is any app the
    /// platform delivers from.
    pub allow_apps: Vec<String>,
    /// `allow(action)`: called only by this app's actions, never directly by clients.
    pub action_only: bool,
    /// Receives a compute run's outcome; only the node invokes it.
    pub compute_result: bool,
    /// A call that takes the byte body of the request that calls it (`acceptsBody`).
    pub accepts_body: bool,
    /// Receives a job's delivered files (`jobDelivery`); only the node's delivery runs it.
    pub job_delivery: bool,
    /// A view served to anyone, with no credentials, at `GET /apps/{app}/public/{method}`
    /// (`publicView`).
    pub public_view: bool,
    /// A view clients may watch for its answer to change; views only.
    pub subscribable: bool,
    /// The most often a watch of it is sent a new answer (`watchIntervalMs`), set by the
    /// app; subscribable views only, [`MIN_WATCH_INTERVAL`] to [`MAX_WATCH_INTERVAL`].
    pub watch_interval: Option<Duration>,
    /// A public method's rate (`#[app::public(rate = "<n>/s|min|h")]`): how often callers
    /// without an account (anonymous, or visitors through a public link) may run it, on each
    /// node, all of them together; public methods only.
    pub rate: Option<Rate>,
    /// The handler of an inbound route (`inbound`, `#[app::inbound]`): a call or a view only
    /// the node's inbound layer runs, for the route the release's manifest binds to it.
    pub inbound: bool,
    /// The method that hands the node an inbound route's verification secret
    /// (`inboundSecret`, `#[app::inbound_secret]`): a view no caller reaches; only the node's
    /// own check runs it ([Inbound routes](https://calimero-network.github.io/core/protocol/inbound/)).
    pub inbound_secret: bool,
}

/// A public method's declared rate: `calls` per `per`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate {
    pub calls: u32,
    pub per: Duration,
}

impl Rate {
    /// `"<n>/s"`, `"<n>/min"` or `"<n>/h"`, `n` at least 1 with no leading zero, as the
    /// SDK writes it.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let (count, unit) = text.split_once('/')?;
        let per = match unit {
            "s" => Duration::from_secs(1),
            "min" => Duration::from_secs(60),
            "h" => Duration::from_secs(3600),
            _ => return None,
        };
        if count.starts_with('0') || !count.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let calls = count.parse::<u32>().ok().filter(|n| *n > 0)?;
        Some(Self { calls, per })
    }
}

/// The fastest watch interval an app may set.
pub const MIN_WATCH_INTERVAL: Duration = Duration::from_millis(250);
/// The slowest watch interval an app may set.
pub const MAX_WATCH_INTERVAL: Duration = Duration::from_millis(10_000);

impl MethodAbi {
    /// Whether a delivered xcall from `app` may run it.
    #[must_use]
    pub fn allows_app(&self, app: &str) -> bool {
        self.allow_apps.iter().any(|a| a == "*" || a == app)
    }
}

/// The methods an app declares, by ABI (camelCase) name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Abi {
    pub methods: BTreeMap<String, MethodAbi>,
}

impl Abi {
    /// The name of the app's `jobDelivery` method, if it declares one.
    #[must_use]
    pub fn job_delivery_method(&self) -> Option<&str> {
        let mut found = self.methods.iter().filter(|(_, m)| m.job_delivery);
        found.next().map(|(name, _)| name.as_str())
    }

    /// Reads the `calimero:abi` JSON. `abiVersion` is required and must be supported.
    /// Unknown keys, top level or per method, are ignored so newer builds stay readable;
    /// a known key with a value of the wrong shape is refused.
    pub fn from_json(json: &Value) -> Result<Self, PrepareError> {
        let top = object(json, "abi")?;
        let version = match top.get("abiVersion") {
            None => return Err(PrepareError::MissingAbiVersion),
            Some(Value::Number(n)) => n
                .as_u64()
                .filter(|v| *v > 0)
                .ok_or_else(|| bad(format!("abiVersion is not a positive integer: {n}")))?,
            Some(other) => return Err(bad(format!("abiVersion is not a number: {other}"))),
        };
        if !SUPPORTED_ABI_VERSIONS.contains(&version) {
            return Err(PrepareError::UnsupportedAbiVersion(version));
        }
        let Some(methods) = top.get("methods") else {
            return Err(bad("abi has no methods"));
        };
        let methods = object(methods, "methods")?
            .iter()
            .map(|(name, method)| Ok((name.clone(), method_abi(name, method)?)))
            .collect::<Result<BTreeMap<_, _>, PrepareError>>()?;
        if top
            .get("world")
            .and_then(Value::as_str)
            .is_some_and(names_compute_world)
        {
            check_compute_world(&methods)?;
        } else {
            check_compute(&methods)?;
        }
        if methods.values().filter(|m| m.job_delivery).count() > 1 {
            return Err(bad("an app declares at most one jobDelivery method"));
        }
        Ok(Self { methods })
    }
}

fn method_abi(name: &str, json: &Value) -> Result<MethodAbi, PrepareError> {
    if name.starts_with("__") {
        return Err(bad(format!(
            "{name}: names starting with `__` belong to the node"
        )));
    }
    let fields = object(json, name)?;
    let kind = match fields.get("kind").and_then(Value::as_str) {
        Some("init") => MethodKind::Init,
        Some("call") => MethodKind::Call,
        Some("view") => MethodKind::View,
        Some("timer") => MethodKind::Timer,
        Some("action") => MethodKind::Action {
            wall_secs: action_wall_secs(fields, name)?,
        },
        Some("compute") => MethodKind::Compute(compute_caps(fields, name)?),
        other => return Err(bad(format!("{name}: unknown kind {other:?}"))),
    };
    let every = match fields.get("every") {
        None | Some(Value::Null) => None,
        Some(Value::String(every)) => {
            Some(interval(every).ok_or_else(|| bad(format!("{name}: bad every {every:?}")))?)
        }
        Some(other) => return Err(bad(format!("{name}: bad every {other}"))),
    };
    if !matches!(kind, MethodKind::Action { .. }) && fields.contains_key("action") {
        return Err(bad(format!("{name}: `action` is only for actions")));
    }
    if !matches!(kind, MethodKind::Compute(_)) && fields.contains_key("compute") {
        return Err(bad(format!(
            "{name}: `compute` is only for compute methods"
        )));
    }
    let compute_result = flag(fields, "computeResult", name)?;
    let subscribable = flag(fields, "subscribable", name)?;
    let accepts_body = flag(fields, "acceptsBody", name)?;
    if accepts_body && kind != MethodKind::Call {
        return Err(bad(format!(
            "{name}: `acceptsBody` is only for call methods"
        )));
    }
    if accepts_body && flag(fields, "confirm", name)? {
        return Err(bad(format!(
            "{name}: a `confirm` method takes no body, which would be lost across the step-up"
        )));
    }
    let public_view = flag(fields, "publicView", name)?;
    if public_view && kind != MethodKind::View {
        return Err(bad(format!("{name}: `publicView` is only for views")));
    }
    if public_view && flag(fields, "confirm", name)? {
        return Err(bad(format!("{name}: a `confirm` method is never a view")));
    }
    if subscribable && kind != MethodKind::View {
        return Err(bad(format!("{name}: `subscribable` is only for views")));
    }
    let watch_interval = match fields.get("watchIntervalMs") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let ms = v
                .as_u64()
                .map(Duration::from_millis)
                .filter(|d| (MIN_WATCH_INTERVAL..=MAX_WATCH_INTERVAL).contains(d))
                .ok_or_else(|| bad(format!("{name}: watchIntervalMs {v} is not 250 to 10000")))?;
            if !subscribable {
                return Err(bad(format!(
                    "{name}: `watchIntervalMs` is only for subscribable views"
                )));
            }
            Some(ms)
        }
    };
    let public = flag(fields, "public", name)?;
    let rate = match fields.get("rate") {
        None | Some(Value::Null) => None,
        Some(Value::String(r)) => {
            Some(Rate::parse(r).ok_or_else(|| bad(format!("{name}: bad rate {r:?}")))?)
        }
        Some(other) => return Err(bad(format!("{name}: bad rate {other}"))),
    };
    if rate.is_some() && !public {
        return Err(bad(format!("{name}: `rate` is only for public methods")));
    }
    if compute_result && kind != MethodKind::Call {
        return Err(bad(format!(
            "{name}: `computeResult` is only for call methods"
        )));
    }
    let job_delivery = flag(fields, "jobDelivery", name)?;
    if job_delivery && !node_only_call(fields, &kind, name)? {
        return Err(bad(format!(
            "{name}: `jobDelivery` is a plain call no caller but the node reaches"
        )));
    }
    if (kind == MethodKind::Timer) != every.is_some() {
        return Err(bad(format!(
            "{name}: `every` is required on timers and refused elsewhere"
        )));
    }
    let (inbound, inbound_secret) = inbound_flags(fields, &kind, name)?;
    Ok(MethodAbi {
        kind,
        confirm: flag(fields, "confirm", name)?,
        public,
        every,
        allow_system: flag(fields, "allowSystem", name)?,
        action_only: flag(fields, "allowAction", name)?,
        allow_apps: match fields.get("allowApps") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(apps)) => apps
                .iter()
                .map(|a| {
                    a.as_str()
                        .filter(|a| !a.is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| bad(format!("{name}: allowApps holds {a}")))
                })
                .collect::<Result<_, _>>()?,
            Some(other) => return Err(bad(format!("{name}: allowApps is not a list: {other}"))),
        },
        compute_result,
        accepts_body,
        job_delivery,
        public_view,
        subscribable,
        watch_interval,
        rate,
        inbound,
        inbound_secret,
    })
}

/// `inbound` (a call or a view) and `inboundSecret` (a view): methods only the node's inbound
/// layer runs, so no flag that lets another caller in goes with either, and never both.
fn inbound_flags(
    fields: &Map<String, Value>,
    kind: &MethodKind,
    name: &str,
) -> Result<(bool, bool), PrepareError> {
    let inbound = flag(fields, "inbound", name)?;
    let secret = flag(fields, "inboundSecret", name)?;
    if !inbound && !secret {
        return Ok((false, false));
    }
    if inbound && secret {
        return Err(bad(format!(
            "{name}: `inbound` and `inboundSecret` exclude each other"
        )));
    }
    if inbound && !matches!(kind, MethodKind::Call | MethodKind::View) {
        return Err(bad(format!(
            "{name}: `inbound` is only for calls and views"
        )));
    }
    if secret && *kind != MethodKind::View {
        return Err(bad(format!("{name}: `inboundSecret` is only for views")));
    }
    let reached = [
        "acceptsBody",
        "computeResult",
        "public",
        "publicView",
        "allowSystem",
        "allowAction",
        "confirm",
        "jobDelivery",
        "subscribable",
    ]
    .into_iter()
    .map(|key| flag(fields, key, name))
    .collect::<Result<Vec<_>, _>>()?;
    let apps = fields
        .get("allowApps")
        .is_some_and(|a| a.as_array().is_none_or(|a| !a.is_empty()));
    if apps || reached.contains(&true) {
        return Err(bad(format!(
            "{name}: an inbound method takes no other caller or access attribute: only the node runs it"
        )));
    }
    Ok((inbound, secret))
}

/// The `compute` object of a compute method; fuel is required, memory and wall default to the maxima.
fn compute_caps(fields: &Map<String, Value>, name: &str) -> Result<ComputeCaps, PrepareError> {
    let caps = fields
        .get("compute")
        .ok_or_else(|| bad(format!("{name}: a compute method declares `compute`")))?;
    let caps = object(caps, name)?;
    let number = |key: &str, default: Option<u64>| match caps.get(key) {
        None => default.ok_or_else(|| bad(format!("{name}: compute.{key} is required"))),
        Some(value) => value
            .as_u64()
            .ok_or_else(|| bad(format!("{name}: compute.{key} is not an integer: {value}"))),
    };
    let fuel = number("fuel", None)?;
    let memory_mib = number("memoryMib", Some(MAX_COMPUTE_MEMORY_MIB.into()))?;
    let wall_secs = number("wallSecs", Some(MAX_COMPUTE_WALL_SECS.into()))?;
    let result = caps
        .get("result")
        .and_then(Value::as_str)
        .ok_or_else(|| bad(format!("{name}: compute.result is required")))?
        .to_owned();
    let within = |value: u64, max: u64, key: &str| {
        if value == 0 || value > max {
            return Err(bad(format!("{name}: compute.{key} is not in 1..={max}")));
        }
        Ok(())
    };
    within(fuel, MAX_COMPUTE_FUEL, "fuel")?;
    within(memory_mib, MAX_COMPUTE_MEMORY_MIB.into(), "memoryMib")?;
    within(wall_secs, MAX_COMPUTE_WALL_SECS.into(), "wallSecs")?;
    Ok(ComputeCaps {
        fuel,
        memory_mib: u32::try_from(memory_mib).unwrap_or(u32::MAX),
        wall_secs: u32::try_from(wall_secs).unwrap_or(u32::MAX),
        result,
    })
}

/// The `action` object of an action: `wallSecs` in `1..=MAX_ACTION_WALL_SECS`, default 10.
fn action_wall_secs(fields: &Map<String, Value>, name: &str) -> Result<u32, PrepareError> {
    let Some(action) = fields.get("action") else {
        return Ok(DEFAULT_ACTION_WALL_SECS);
    };
    object(action, name)?
        .get("wallSecs")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| (1..=MAX_ACTION_WALL_SECS).contains(v))
        .ok_or_else(|| {
            bad(format!(
                "{name}: action.wallSecs is not an integer in 1..={MAX_ACTION_WALL_SECS}"
            ))
        })
}

/// Whether a method of `kind` with `fields` is a call no client, app, action or system caller
/// reaches, and takes no body.
fn node_only_call(
    fields: &Map<String, Value>,
    kind: &MethodKind,
    name: &str,
) -> Result<bool, PrepareError> {
    let reached = [
        "acceptsBody",
        "computeResult",
        "public",
        "allowSystem",
        "allowAction",
        "confirm",
    ]
    .into_iter()
    .map(|key| flag(fields, key, name))
    .collect::<Result<Vec<_>, _>>()?;
    let apps = fields
        .get("allowApps")
        .is_some_and(|a| a.as_array().is_none_or(|a| !a.is_empty()));
    Ok(*kind == MethodKind::Call && !apps && !reached.contains(&true))
}

/// A compute method's `result` names a `computeResult` method of the same ABI.
fn check_compute(methods: &BTreeMap<String, MethodAbi>) -> Result<(), PrepareError> {
    for (name, method) in methods {
        let MethodKind::Compute(caps) = &method.kind else {
            continue;
        };
        if !methods.get(&caps.result).is_some_and(|m| m.compute_result) {
            return Err(bad(format!(
                "{name}: compute.result {:?} is not a computeResult method",
                caps.result
            )));
        }
    }
    Ok(())
}

/// A compute component's ABI lists compute methods only; their result methods live in the
/// app's own ABI.
fn check_compute_world(methods: &BTreeMap<String, MethodAbi>) -> Result<(), PrepareError> {
    match methods
        .iter()
        .find(|(_, m)| !matches!(m.kind, MethodKind::Compute(_)))
    {
        Some((name, _)) => Err(bad(format!(
            "{name}: a compute component runs compute methods only"
        ))),
        None => Ok(()),
    }
}

/// `"<n>s"`, `"<n>m"` or `"<n>h"` with `n > 0`.
fn interval(text: &str) -> Option<Duration> {
    let unit = match text.chars().last()? {
        's' => 1,
        'm' => 60,
        'h' => 3_600,
        _ => return None,
    };
    let count: u64 = text[..text.len() - 1].parse().ok()?;
    if count == 0 {
        return None;
    }
    Some(Duration::from_secs(count.checked_mul(unit)?))
}

fn flag(fields: &Map<String, Value>, key: &str, name: &str) -> Result<bool, PrepareError> {
    match fields.get(key) {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(other) => Err(bad(format!("{name}: {key} is not a bool: {other}"))),
    }
}

fn object<'v>(json: &'v Value, what: &str) -> Result<&'v Map<String, Value>, PrepareError> {
    json.as_object()
        .ok_or_else(|| bad(format!("{what} is not an object")))
}

fn bad(reason: impl Into<String>) -> PrepareError {
    PrepareError::BadAbi(reason.into())
}
