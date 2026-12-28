//! Bytes egress ([Bytes egress](https://calimero-network.github.io/core/protocol/blobs/#bytes-egress)):
//! a view's stream to a caller who is neither the app's owner nor a member of its organization
//! goes only when the release declares `bytes.egress` and the owner turned it on; core logs it.
//!
//! Builds the files fixture `apps/fixture-files` from this checkout.

use std::sync::Arc;

use calimero_client::types::{TeamJoin, ViewsRequestConsistency};
use calimero_client::{Client, Passkey, Request};
use calimero_node::node::CallRequest;
use calimero_node::types::Caller;
use futures_util::StreamExt;
use reqwest::Method;
use serde_json::{json, Value};

use crate::common::egress::*;
use crate::common::{self, code, drain, signed_up, typed, wire};

mod action_reads;
mod call_starts;
mod cuts;
mod errors;
mod inside;
mod keys;
mod lag;
mod moves;
mod page;
mod reads;
mod rechecks;
mod replays;
mod retries;
mod rollout;
mod row_fits;
mod shared_runs;
mod streams;
mod switch;
mod watches;
