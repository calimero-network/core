//! `CloudError`, the exception the bindings raise for a node's answer, and
//! the subclasses a caller acts on without reading the code: `LoginRequired`
//! (`401 UNAUTHENTICATED`), `WrongNode` (`421 WRONG_NODE`),
//! `FeatureNotActive` (`409 FEATURE_NOT_ACTIVE`), `PasskeySiteRefused` (a
//! passkey held to another site), `AdmissionRequired` (`403
//! ADMISSION_REQUIRED`) and `InstancesFull` (`409 INSTANCES_FULL`).

use calimero_client::Error;
use pyo3::PyErr;

mod exception {
    use pyo3::create_exception;
    use pyo3::exceptions::PyException;

    create_exception!(
        calimero_client_py,
        CloudError,
        PyException,
        "An error from a cloud node: args are (message, status, code, details); status is 0 when the node could not be reached or attested."
    );
    create_exception!(
        calimero_client_py,
        LoginRequired,
        CloudError,
        "401 UNAUTHENTICATED that the client's own refresh did not answer (or there was no refresh token): sign in again."
    );
    create_exception!(
        calimero_client_py,
        WrongNode,
        CloudError,
        "421 WRONG_NODE: the node's release may not serve this account, and the client knows no other node that took the request: use another node of the cluster."
    );
    create_exception!(
        calimero_client_py,
        FeatureNotActive,
        CloudError,
        "409 FEATURE_NOT_ACTIVE: the command needs a cluster version not every node supports yet (a rollout from an older release is under way); nothing was done. details names the feature, the version it needs and the cluster's (null when not every node said). Retry once the old nodes have left."
    );
    create_exception!(
        calimero_client_py,
        PasskeySiteRefused,
        CloudError,
        "A passkey held to another site: 401 UNAUTHENTICATED or 403 ASSERTION_REFUSED \"this passkey was registered for another site\". A passkey made on an app's page opens that site alone; neither a refresh nor the same passkey again helps, so it is never retried. See https://calimero-network.github.io/core/protocol/identities/#registered-origins"
    );
    create_exception!(
        calimero_client_py,
        AdmissionRequired,
        CloudError,
        "403 ADMISSION_REQUIRED: the deployment the sign-up came through takes new accounts only with an admission from a gate it trusts, bound to the new passkey; no account was made. Run the gate's step, then finish the sign-up again with its admission. details is the node's (which gate, say)."
    );
    create_exception!(
        calimero_client_py,
        InstancesFull,
        CloudError,
        "409 INSTANCES_FULL: the deployment holds as many instances as it may now (its cap, or its rate); nothing was created. Try again later."
    );
}
pub use exception::{
    AdmissionRequired, CloudError, FeatureNotActive, InstancesFull, LoginRequired,
    PasskeySiteRefused, WrongNode,
};

/// What the node says when a passkey is held to another site (core's
/// `check_assertion_for`).
pub(crate) const ANOTHER_SITE: &str = "registered for another site";

pub(crate) fn cloud_err(e: Error) -> PyErr {
    match e {
        Error::Api {
            status,
            code,
            message,
            details,
        } => {
            let args = (
                format!("{status} {code}: {message}"),
                status,
                code.clone(),
                details.to_string(),
            );
            match (status, code.as_str()) {
                (401, "UNAUTHENTICATED") | (403, "ASSERTION_REFUSED")
                    if message.contains(ANOTHER_SITE) =>
                {
                    PasskeySiteRefused::new_err(args)
                }
                (401, "UNAUTHENTICATED") => LoginRequired::new_err(args),
                (403, "ADMISSION_REQUIRED") => AdmissionRequired::new_err(args),
                (409, "INSTANCES_FULL") => InstancesFull::new_err(args),
                (421, "WRONG_NODE") => WrongNode::new_err(args),
                (409, "FEATURE_NOT_ACTIVE") => FeatureNotActive::new_err(args),
                _ => CloudError::new_err(args),
            }
        }
        // Core's client names a `421 WRONG_NODE` itself.
        Error::WrongNode { message, details } => WrongNode::new_err((
            format!("421 WRONG_NODE: {message}"),
            421_u16,
            "WRONG_NODE".to_owned(),
            details.to_string(),
        )),
        Error::Transport(r) => CloudError::new_err((format!("{r:#}"), 0_u16, "TRANSPORT", "null")),
    }
}

/// The node directory gave no usable node (`Client.connect`): a `CloudError`
/// with code `DIRECTORY` and the directory's status (0 when it could not be
/// reached or answered no JSON).
pub(crate) fn directory_err(e: crate::client::DirectoryError) -> PyErr {
    CloudError::new_err((e.message, e.status, "DIRECTORY", "null"))
}
