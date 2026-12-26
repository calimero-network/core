//! API errors: `{ "error": CODE, "message": ..., ... }` with an HTTP status.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Seconds a refusal at a concurrency cap asks the caller to wait: a slot frees on its own soon.
pub const CAP_RETRY_AFTER_SECS: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize, thiserror::Error)]
#[error("{code}: {message}")]
pub struct ApiError {
    #[serde(default = "default_status")]
    pub status: u16,
    #[serde(rename = "error")]
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "is_null")]
    pub details: Box<Value>,
    /// Seconds for the `Retry-After` header of the answer, if any.
    #[serde(skip)]
    pub retry_after: Option<u32>,
}

#[allow(clippy::borrowed_box, reason = "serde passes the field by reference")]
fn is_null(v: &Box<Value>) -> bool {
    v.is_null()
}

const fn default_status() -> u16 {
    500
}

impl ApiError {
    #[must_use]
    pub fn new(status: u16, code: &str, message: &str) -> Self {
        Self {
            status,
            code: code.to_owned(),
            message: message.to_owned(),
            details: Box::new(Value::Null),
            retry_after: None,
        }
    }

    #[must_use]
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Box::new(details);
        self
    }

    /// The `Retry-After` header and the `RetryAfter` details, both saying `secs`.
    #[must_use]
    pub fn with_retry_after(mut self, secs: u32) -> Self {
        self.retry_after = Some(secs);
        self.with_details(serde_json::json!({ "retryAfter": secs }))
    }

    /// `429 code` at a concurrency cap: a slot frees soon, so try again after
    /// [`CAP_RETRY_AFTER_SECS`].
    #[must_use]
    pub fn at_cap(code: &str, message: &str) -> Self {
        Self::new(429, code, message).with_retry_after(CAP_RETRY_AFTER_SECS)
    }

    #[must_use]
    pub fn bad_request(code: &str, message: &str) -> Self {
        Self::new(400, code, message)
    }

    #[must_use]
    pub fn unauthenticated(message: &str) -> Self {
        Self::new(401, "UNAUTHENTICATED", message)
    }

    #[must_use]
    pub fn forbidden(message: &str) -> Self {
        Self::new(403, "FORBIDDEN", message)
    }

    #[must_use]
    pub fn not_found(message: &str) -> Self {
        Self::new(404, "NOT_FOUND", message)
    }

    #[must_use]
    pub fn conflict(message: &str) -> Self {
        Self::new(409, "CONFLICT", message)
    }

    #[must_use]
    pub fn unavailable(message: &str) -> Self {
        Self::new(503, "UNAVAILABLE", message)
    }

    /// [`Self::unavailable`] with `Retry-After: 1`: only for the moment.
    #[must_use]
    pub fn unavailable_now(message: &str) -> Self {
        Self {
            retry_after: Some(1),
            ..Self::unavailable(message)
        }
    }

    /// `503 BUSY` with `Retry-After: 1`: too many requests at once, send it
    /// again in a second.
    #[must_use]
    pub fn busy(message: &str) -> Self {
        Self {
            retry_after: Some(1),
            ..Self::new(503, "BUSY", message)
        }
    }

    #[must_use]
    pub fn internal(message: &str) -> Self {
        Self::new(500, "INTERNAL", message)
    }

    /// `410 UNSUPPORTED_ENGINE`: the app is an SDK 0.12 (wasmer) app, which this
    /// node no longer runs. It can be listed and deleted, nothing else.
    #[must_use]
    pub fn unsupported_engine() -> Self {
        Self::new(410, "UNSUPPORTED_ENGINE", crate::app::WASMER_GONE)
    }

    /// `422 NO_APP_COMPONENT`: the app has a compute component only, so there is
    /// nothing to call, view, initialise or tick.
    #[must_use]
    pub fn no_app_component() -> Self {
        Self::new(
            422,
            "NO_APP_COMPONENT",
            "this app has a compute component only: it has no methods to call or view",
        )
    }

    /// `400 UNSUPPORTED_BUNDLE`: the bundle's WASM is a core module (SDK 0.12, for
    /// wasmer), not a `calimero:app` component, so no app can run it here.
    #[must_use]
    pub fn unsupported_bundle() -> Self {
        Self::bad_request("UNSUPPORTED_BUNDLE", UNSUPPORTED_BUNDLE)
    }
}

/// Why a core-module bundle is refused ([`ApiError::unsupported_bundle`]).
pub const UNSUPPORTED_BUNDLE: &str = "this bundle is a WASM core module (an SDK 0.12 app, for wasmer), which this node no longer runs; rebuild it with calimero-sdk into a calimero:app component";

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let code = crate::metrics::ErrorCode(self.code.clone());
        let retry_after = self.retry_after;
        let mut response = (status, axum::Json(self)).into_response();
        let _prev = response.extensions_mut().insert(code);
        if let Some(secs) = retry_after {
            let _prev = response
                .headers_mut()
                .insert(axum::http::header::RETRY_AFTER, secs.into());
        }
        response
    }
}
