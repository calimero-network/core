//! Acting for a joint account, which does what enough of its members approve: each member sends
//! the same request naming the account, answered with their passkey or, when they registered one,
//! the signature of their signing key.
//!
//! Spec: [Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)

use std::path::Path;

use calimero_identity::joint_key::approval_message;
use calimero_sealed::file::ExportManifest;
use reqwest::Method;
use serde_json::{json, Map, Value};

use crate::transport::{confirmation, Request};
use crate::types::JointApprovals;
use crate::{route, Body, Client, Error, ExportedFile, Passkey, Result};

const APPROVE: &str = "__approve_joint_action"; // the method a member's approval states

/// Signs with a member's registered key, wherever it is kept.
pub trait KeySigner: Send {
    /// The base64 signature of `message` (P-256 with SHA-256 as ASN.1 DER, or Ed25519), which
    /// approves `action`: `{ subject, method, args }`, checked to be what `message` stands for.
    ///
    /// # Errors
    /// The key did not sign.
    fn sign(&mut self, message: &[u8], action: &Value) -> eyre::Result<String>;
}

/// What a member approves with. Without the one the node asks for, its refusal is returned.
#[derive(Default)]
pub struct Approver<'a> {
    pub passkey: Option<&'a mut dyn Passkey>,
    pub signer: Option<&'a mut dyn KeySigner>,
}

/// What came of a request for a joint account.
#[derive(Clone, Debug)]
pub enum Joint<T> {
    /// Enough members approved: it was done.
    Done(T),
    /// This member's approval is recorded. With `needed` 0, an export waits for the member it
    /// is for to send the request.
    Waiting(JointApprovals),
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

/// `sent`, or the approvals a `409 JOINT_APPROVALS_NEEDED` says it waits for.
fn waiting<T>(sent: Result<T>) -> Result<Joint<T>> {
    match sent {
        Err(e) if e.code() == Some("JOINT_APPROVALS_NEEDED") => {
            let details = e.details().cloned().unwrap_or_default();
            Ok(Joint::Waiting(
                serde_json::from_value(details).map_err(eyre::Report::from)?,
            ))
        }
        sent => sent.map(Joint::Done),
    }
}

/// The field and value that answer the refusal `e` of a request for `account`, on `subject` if
/// named; `None` when `approver` has nothing for it.
fn answer(
    e: &Error,
    (account, subject): (&str, Option<&str>),
    approver: &mut Approver<'_>,
) -> Result<Option<(&'static str, Value)>> {
    let details = e.details().unwrap_or(&Value::Null);
    Ok(
        match (e.code(), &mut approver.passkey, &mut approver.signer) {
            (Some("CONFIRM_REQUIRED"), Some(pk), _) => {
                Some(("confirm", confirmation(details, &mut **pk)?))
            }
            (Some("JOINT_SIGNATURE_REQUIRED"), _, Some(signer)) => {
                let statement = &details["statement"];
                let (message, action) = approval(statement, account, subject)?;
                let signature = signer.sign(&message, &action)?;
                Some((
                    "jointSignature",
                    json!({ "statement": statement, "signature": signature }),
                ))
            }
            _ => None,
        },
    )
}

/// The message that approves `statement`, made here from what it says, and the action it approves:
/// refused unless it is an approval for `account`, on `subject` if named.
fn approval(
    statement: &Value,
    account: &str,
    subject: Option<&str>,
) -> eyre::Result<(Vec<u8>, Value)> {
    let text = |v: &Value, field: &str| {
        v[field]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| eyre::eyre!("the node asked for a signature of nothing it names"))
    };
    let args = text(statement, "args")?;
    let stated: Value = serde_json::from_str(&args)?;
    let (on, method) = (text(statement, "subject")?, text(statement, "method")?);
    let action = &stated["action"];
    let acts_on = text(action, "subject")?;
    if on != format!("account:{account}")
        || method != APPROVE
        || subject.is_some_and(|s| s != acts_on)
    {
        eyre::bail!("the node asked for a signature of another action: {statement}");
    }
    let nonce = calimero_identity::from_b64url(&text(statement, "nonce")?)
        .map_err(|e| eyre::eyre!("{e}"))?;
    let challenge = calimero_identity::confirm_challenge(&on, &method, args.as_bytes(), &nonce);
    let shown: Value = serde_json::from_str(&text(action, "args")?)?;
    let action = json!({ "subject": acts_on, "method": action["method"], "args": shown });
    Ok((approval_message(&challenge), action))
}

impl Client {
    /// `POST {path}` with `body` for joint account `account`, on `subject` (an app) if named:
    /// recorded as the caller's approval, and done once enough members made it.
    ///
    /// # Errors
    /// The node's refusal, or a signature it asked for that is not of this request.
    pub async fn joint_request(
        &self,
        path: &str,
        body: Map<String, Value>,
        (account, subject): (&str, Option<&str>),
        mut approver: Approver<'_>,
    ) -> Result<Joint<Value>> {
        let mut req = Request::new(Method::POST, path).json(Value::Object(body));
        let sent = self.transport().json(req.clone()).await;
        let Err(e) = &sent else {
            return waiting(sent);
        };
        let Some((field, value)) = answer(e, (account, subject), &mut approver)? else {
            return waiting(sent);
        };
        if let Body::Json(Value::Object(b)) = &mut req.body {
            let _prev = b.insert(field.into(), value);
        }
        waiting(self.transport().json(req).await)
    }

    /// Approve the waiting action `action` (its `id` in [`crate::types::JointAction`]) of joint
    /// account `account`. It is done by the request that proposed it, sent again.
    ///
    /// # Errors
    /// As [`Self::joint_request`].
    pub async fn joint_approve(
        &self,
        account: &str,
        action: &str,
        approver: Approver<'_>,
    ) -> Result<JointApprovals> {
        let path = format!("joint-accounts/{}/approve", route::segment(account));
        let mut body = Map::new();
        let _prev = body.insert("action".into(), json!(action));
        match self
            .joint_request(&path, body, (account, None), approver)
            .await?
        {
            Joint::Done(v) => Ok(serde_json::from_value(v).map_err(eyre::Report::from)?),
            Joint::Waiting(w) => Ok(w),
        }
    }

    /// [`Self::export_app`] for a joint account: nothing is written until enough members
    /// approved it and the caller is the one it is for.
    ///
    /// # Errors
    /// As [`Self::export_app`] and [`Self::joint_request`].
    pub async fn export_app_jointly(
        &self,
        app: &str,
        dir: &Path,
        export: JointExport<'_>,
        mut approver: Approver<'_>,
    ) -> Result<Joint<ExportManifest>> {
        let subject = (export.account, Some(app));
        waiting(
            self.export_app_with(app, dir, export.body(), async |e| {
                answer(e, subject, &mut approver)
            })
            .await,
        )
    }

    /// [`Self::export_ref`] for a joint account: nothing is written to `out` until enough members
    /// approved it and the caller is the one it is for.
    ///
    /// # Errors
    /// As [`Self::export_ref`] and [`Self::joint_request`].
    pub async fn export_ref_jointly<W>(
        &self,
        app: &str,
        reference: &str,
        out: &mut W,
        export: JointExport<'_>,
        mut approver: Approver<'_>,
    ) -> Result<Joint<ExportedFile>>
    where
        W: tokio::io::AsyncWrite + Unpin,
    {
        let mut body = export.body();
        let sent = self.export_ref_with(app, reference, out, Some(body.clone()));
        let sent = sent.await;
        let Err(e) = &sent else {
            return waiting(sent);
        };
        let Some((field, value)) = answer(e, (export.account, Some(app)), &mut approver)? else {
            return waiting(sent);
        };
        let _prev = body.insert(field.into(), value);
        waiting(self.export_ref_with(app, reference, out, Some(body)).await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(account: &str, app: &str) -> Value {
        let action = json!({ "subject": app, "method": "__export", "args": "{\"to\":\"bob\"}", "nonce": "bm9uY2U" });
        let args = json!({ "action": action, "expiresAt": 9 }).to_string();
        json!({ "subject": format!("account:{account}"), "method": APPROVE, "args": args, "nonce": "bm9uY2U" })
    }

    /// The key signs what the client made of the statement, so a node cannot pass off another
    /// action, and only for the account and app the caller named.
    #[test]
    fn a_key_signs_only_the_action_the_caller_asked_for() {
        let (message, action) = approval(&asked("j", "room"), "j", Some("room")).unwrap();
        assert_eq!(action["method"], "__export");
        assert_eq!(action["args"]["to"], "bob");
        let args = asked("j", "room")["args"].as_str().unwrap().to_owned();
        let challenge =
            calimero_identity::confirm_challenge("account:j", APPROVE, args.as_bytes(), b"nonce");
        assert_eq!(message, approval_message(&challenge));
        assert!(approval(&asked("other", "room"), "j", Some("room")).is_err());
        assert!(approval(&asked("j", "other"), "j", Some("room")).is_err());
        let mut transfer = asked("j", "room");
        transfer["method"] = json!("__transfer");
        assert!(approval(&transfer, "j", Some("room")).is_err());
    }
}
