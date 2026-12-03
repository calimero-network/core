//! Calls that carry a byte body, through the files fixture: the body is stored on the app's
//! replicas before the method runs, `files::body()` answers its ref, and a method that does not
//! keep the ref lets the node collect the bytes.

use super::*;

use calimero_client::Request;
use calimero_node::component::{CallBody, FileMark};
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::Method;

/// The bytes the call route takes in one request.
pub(super) const BODY_MAX: usize = 16 * MIB;
/// How long a leader that cannot reach a majority holds a body before it answers 503.
const SHORT_WAIT: Duration = Duration::from_secs(2);
/// A body that fails its call, what an unkept body counts as (a whole segment), and the unkept
/// bytes a node lets an account send: sixteen bodies.
const WASTED_BODY: usize = 256 << 10;
const COUNTED: u64 = calimero_node::files::PART_BYTES as u64;
const UNUSED_CAP: u64 = 16 * COUNTED;

mod content_type;
mod delivery;
mod keys;
mod leader;
mod pending;
mod support;
mod unused;

use crate::common::code;
pub(super) use support::shared_app;
use support::*;
