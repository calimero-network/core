//! The inbound routes fixture ([Inbound routes](https://calimero-network.github.io/core/protocol/inbound/)):
//! the routes its `Cargo.toml` declares, each handled here.
//!
//! - `stripe` (a call, signed by Stripe, checked by the node): applies each event once, by
//!   its id, and answers whether it was new.
//! - `status` (a view anyone may call): how many events were applied, as text.
//! - `open` (a call anyone may call): echoes what the handler saw of the request.
//!
//! `webhookSecret` hands the node the Stripe signing secret an admin set with `setSecrets`:
//! one, or two while it rotates.

use calimero_sdk::inbound::{first_delivery, InboundRequest, InboundResponse};
use calimero_sdk::prelude::*;
use calimero_sdk::{guards, AppError};

#[app::state(version = 1)]
pub struct Inbound {
    /// The signing secrets the `stripe` route is checked with.
    secrets: Cell<Vec<String>>,
    /// Event ids applied, with when.
    seen: UnorderedMap<String, u64>,
    /// Events applied.
    applied: Counter,
}

/// What `stripe` answers.
#[derive(serde::Serialize)]
struct Applied {
    applied: bool,
}

/// What `open` answers: what the handler saw.
#[derive(serde::Serialize)]
struct Seen<'a> {
    caller: String,
    method: &'a str,
    path: &'a str,
    query: &'a str,
    headers: &'a [(String, String)],
    body: &'a str,
    verified: Option<&'a str>,
}

/// What `stripe` reads of an event.
#[derive(serde::Deserialize)]
struct Event {
    id: String,
}

#[app::logic]
impl Inbound {
    #[app::init]
    pub fn init() -> app::Result<Self> {
        Ok(Self::load())
    }

    /// Sets the signing secrets (one, or the new and the old while rotating); admins only.
    pub fn set_secrets(&mut self, secrets: Vec<String>) -> app::Result<()> {
        let _admin = guards::require_admin()?;
        self.secrets.set(&secrets)?;
        Ok(())
    }

    /// The `stripe` route's secrets, for the node's check alone.
    #[app::inbound_secret]
    #[app::view]
    pub fn webhook_secret(&self) -> app::Result<Vec<String>> {
        Ok(self.secrets.get()?.unwrap_or_default())
    }

    /// A Stripe event, once per id: `{"applied": true}` the first time, `false` on a retry.
    #[app::inbound]
    pub fn stripe(&mut self, req: InboundRequest) -> app::Result<InboundResponse> {
        if req.verified.as_deref() != Some("stripe") {
            return Err(AppError::forbidden());
        }
        let event: Event = req.json()?;
        let new = first_delivery(&mut self.seen, &event.id)?;
        if new {
            let _n = self.applied.increment()?;
        }
        InboundResponse::json(&Applied { applied: new })
    }

    /// How many events were applied, as text.
    #[app::inbound]
    #[app::view]
    pub fn status(&self, req: InboundRequest) -> app::Result<InboundResponse> {
        let _ = req;
        Ok(InboundResponse::text(&self.applied.get()?.to_string()))
    }

    /// What the handler saw: the method, path, query, the headers that reached it, the body
    /// as text and who it says it is.
    #[app::inbound]
    pub fn open(&mut self, req: InboundRequest) -> app::Result<InboundResponse> {
        let caller = match env::caller() {
            env::Caller::Inbound { route } => format!("inbound:{route}"),
            other => format!("{other:?}"),
        };
        InboundResponse::json(&Seen {
            caller,
            method: &req.method,
            path: &req.path,
            query: &req.query,
            headers: &req.headers,
            body: req.text()?,
            verified: req.verified.as_deref(),
        })
        .map(|r| r.with_header("cache-control", "max-age=5"))
    }

    /// The events applied.
    #[app::view]
    pub fn applied(&self) -> app::Result<u64> {
        Ok(self.applied.get()?)
    }
}
