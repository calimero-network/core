//! Acting for a joint account, which does what enough of its members approve: each member sends
//! the same request naming the account, answered with their own passkey.
//!
//! Spec: [Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)

use std::path::Path;

use calimero_sealed::file::ExportManifest;
use serde_json::{json, Map, Value};

use crate::transport::confirmation;
use crate::types::JointApprovals;
use crate::{Client, ExportedFile, Passkey, Result};

/// What came of a request for a joint account.
#[derive(Clone, Debug)]
pub enum Joint<T> {
    /// Enough members approved: it was done.
    Done(T),
    /// This member's approval is recorded. With `needed` 0, an export waits for the member it
    /// is for to send the request.
    Waiting(JointApprovals),
}

impl<T> Joint<T> {
    /// `sent`, a request that named a joint account, or the approvals its `409
    /// JOINT_APPROVALS_NEEDED` says it waits for.
    ///
    /// # Errors
    /// Any other refusal.
    pub fn of(sent: Result<T>) -> Result<Self> {
        match sent {
            Err(e) if e.code() == Some("JOINT_APPROVALS_NEEDED") => {
                let details = e.details().cloned().unwrap_or_default();
                let waiting = serde_json::from_value(details).map_err(eyre::Report::from)?;
                Ok(Self::Waiting(waiting))
            }
            sent => sent.map(Self::Done),
        }
    }
}

/// An export by joint account `account` to its member `to`, the caller when `None`.
#[derive(Clone, Copy, Debug)]
pub struct JointExport<'a> {
    pub account: &'a str,
    pub to: Option<&'a str>,
}

impl JointExport<'_> {
    fn body(&self) -> Map<String, Value> {
        let mut body = Map::new();
        let _prev = body.insert("jointAccount".into(), json!(self.account));
        if let Some(to) = self.to {
            let _prev = body.insert("to".into(), json!(to));
        }
        body
    }
}

impl Client {
    /// [`Self::export_app`] for a joint account: nothing is written until enough members
    /// approved it and the caller is the one it is for.
    ///
    /// # Errors
    /// As [`Self::export_app`].
    pub async fn export_app_jointly(
        &self,
        app: &str,
        dir: &Path,
        export: JointExport<'_>,
        passkey: Option<&mut dyn Passkey>,
    ) -> Result<Joint<ExportManifest>> {
        let sent = self.export_app_with(app, dir, export.body(), passkey);
        Joint::of(sent.await)
    }

    /// [`Self::export_ref`] for a joint account: nothing is written to `out` until enough members
    /// approved it and the caller is the one it is for.
    ///
    /// # Errors
    /// As [`Self::export_ref`], and `412` with no `passkey` to answer it.
    pub async fn export_ref_jointly<W>(
        &self,
        app: &str,
        reference: &str,
        out: &mut W,
        export: JointExport<'_>,
        passkey: Option<&mut dyn Passkey>,
    ) -> Result<Joint<ExportedFile>>
    where
        W: tokio::io::AsyncWrite + Unpin,
    {
        let mut body = export.body();
        let sent = self.export_ref_with(app, reference, out, Some(body.clone()));
        let sent = sent.await;
        let confirm = match (&sent, passkey) {
            (Err(e), Some(pk)) if e.code() == Some("CONFIRM_REQUIRED") => {
                confirmation(e.details().unwrap_or(&Value::Null), pk)?
            }
            _ => return Joint::of(sent),
        };
        let _prev = body.insert("confirm".into(), confirm);
        Joint::of(self.export_ref_with(app, reference, out, Some(body)).await)
    }
}
