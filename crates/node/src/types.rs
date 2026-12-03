//! The records the node keeps and answers with: the control plane's
//! ([`calimero_control_plane::types`], re-exported here whole), and what only the node does
//! with them: read the clock, hand a caller or an audience to the app host, check a bundle's
//! executor, and answer an API error.

pub use calimero_control_plane::types::*;

use crate::error::ApiError;

/// Seconds since the epoch.
#[must_use]
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The time an update decision is logged at (an upgrade's `at`, an undo's, the automatic
/// pass's): [`now_secs`], moved ahead in tests by
/// `crate::testing::shift_update_clock` so a hold or the undo window can pass
/// without waiting for it. Every rule judges the logged time, never a node's clock.
#[must_use]
pub fn update_now() -> u64 {
    #[cfg(feature = "testing")]
    {
        now_secs().saturating_add(crate::testing::update_clock_shift())
    }
    #[cfg(not(feature = "testing"))]
    {
        now_secs()
    }
}

/// Milliseconds since the epoch.
#[must_use]
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// `422 NO_APP_COMPONENT` unless `app` has an app component to call, view, initialise or tick.
///
/// # Errors
/// The app has no app component.
pub fn require_app_component(app: &AppRecord) -> Result<(), ApiError> {
    if app.components.is_app() {
        Ok(())
    } else {
        Err(ApiError::no_app_component())
    }
}

/// `409 NOT_SUPPORTED` unless the app is a component app, the only kind that holds files.
pub fn require_files_app(app: &AppRecord) -> Result<(), ApiError> {
    if app.executor == Executor::Component {
        Ok(())
    } else {
        Err(ApiError::new(
            409,
            "NOT_SUPPORTED",
            "only a component app holds files",
        ))
    }
}

/// The executor for `wasm`: a component (its header's layer field says so,
/// `wasmparser::Parser::is_component`) runs on wasmtime; anything else is a
/// core module, which nothing here runs (`400 UNSUPPORTED_BUNDLE`).
#[must_use]
pub fn executor_of(wasm: &[u8]) -> Executor {
    if wasmparser::Parser::is_component(wasm) {
        Executor::Component
    } else {
        Executor::Wasmer
    }
}

/// `caller` as the component host core sees it (the WIT `caller`).
#[must_use]
pub fn host_caller(caller: &Caller) -> calimero_app_host::Caller {
    use calimero_app_host::Caller as H;
    match caller {
        Caller::Account { account } => H::Account(account.clone()),
        Caller::ApiKey { key, account } => H::ApiKey {
            key_id: key.clone(),
            account: account.clone(),
        },
        Caller::Public => H::Public,
        Caller::App { app } => H::App(app.clone()),
        Caller::System => H::System,
        Caller::Visitor { link, key } => H::Visitor {
            link: link.clone(),
            key: key.clone(),
        },
    }
}

/// An event's audience as the component host core named it.
#[must_use]
pub fn audience_of(a: calimero_app_host::Audience) -> Audience {
    use calimero_app_host::Audience as H;
    match a {
        H::All => Audience::All,
        H::Caller => Audience::Caller,
        H::Accounts(accounts) => Audience::Accounts { accounts },
        H::Team(team) => Audience::Team { team },
        H::OrgMembers(org) => Audience::OrgMembers { org },
        H::OrgAdmins(org) => Audience::OrgAdmins { org },
    }
}
