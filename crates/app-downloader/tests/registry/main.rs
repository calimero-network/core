//! `HttpRegistry` against a real socket: what a fetch sends, and how each
//! registry answer comes back to the caller.

mod deny_lists;
mod fetch;
mod server;
