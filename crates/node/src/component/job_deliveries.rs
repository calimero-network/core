//! A job's files delivered to its app as calls of the app's `#[app::job_delivery]` method.

use serde::{Deserialize, Serialize};

/// Which job's delivery a call carries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryFrom {
    pub job: String,
    pub index: u32,
}
