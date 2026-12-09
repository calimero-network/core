//! Errors as an operator's log may name them: by kind, never by words that can quote the
//! input (a name, an email a stored row or entry holds).
//!
//! Spec: [Logs](https://calimero-network.github.io/core/operate/observability/#logs).

/// A CBOR error by its kind and where it is, never its message, which can quote the input
/// (a variant or field name a stored row or entry holds).
#[must_use]
pub fn cbor(e: &calimero_cbor::Error) -> String {
    match e {
        calimero_cbor::Error::Nan => "a CBOR NaN".to_owned(),
        calimero_cbor::Error::Syntax { offset, .. } => {
            format!("a CBOR syntax error at byte {offset}")
        }
        calimero_cbor::Error::TooDeep => "CBOR nested too deep".to_owned(),
        calimero_cbor::Error::Custom(_) => "a CBOR data error".to_owned(),
    }
}
