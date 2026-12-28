//! The event and presence streams a node serves at once (`GET /apps/{app}/events`,
//! `GET /apps/{app}/presence/stream`), and the share of them one account and one app may
//! hold, so no caller takes every slot of a node from the others.
//!
//! Spec: [Node limits](https://calimero-network.github.io/core/protocol/limits/#node-limits)

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;

/// The most event and presence streams one node serves at once.
pub const MAX_EVENT_STREAMS: usize = 4096;

/// The most event and presence streams one account holds open on one node, through its
/// sessions and its API keys together.
pub const MAX_EVENT_STREAMS_PER_ACCOUNT: usize = 64;

/// The most event and presence streams one app's subscribers hold open on one node: a
/// quarter of [`MAX_EVENT_STREAMS`], so the subscribers of one app leave room for the others.
pub const MAX_EVENT_STREAMS_PER_APP: usize = MAX_EVENT_STREAMS / 4;

/// The most presence streams the visitors of one public link hold open on one node, besides the
/// share of callers without an account they count toward
/// ([Visitors](https://calimero-network.github.io/core/protocol/presence/#visitors)).
pub const MAX_VISITOR_STREAMS_PER_LINK: usize = 256;

/// The most presence streams one visitor (a link and a key) holds open on one node.
pub const MAX_STREAMS_PER_VISITOR: usize = 4;

/// Which share a refused stream would have gone past.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Full {
    /// The account's ([`MAX_EVENT_STREAMS_PER_ACCOUNT`]), or the share of callers without one.
    Account,
    /// A visitor's ([`MAX_STREAMS_PER_VISITOR`]) or its link's
    /// ([`MAX_VISITOR_STREAMS_PER_LINK`]).
    Visitor,
    /// The app's ([`MAX_EVENT_STREAMS_PER_APP`]).
    App,
    /// The node's ([`MAX_EVENT_STREAMS`]).
    Node,
}

#[derive(Default)]
struct Counts {
    total: usize,
    /// Only accounts holding at least one stream: at most [`MAX_EVENT_STREAMS`] entries.
    by_account: HashMap<String, usize>,
    /// Only apps with at least one stream: at most [`MAX_EVENT_STREAMS`] entries.
    by_app: HashMap<String, usize>,
    /// Streams of callers without an account, by app; entries only while one is open.
    anonymous: HashMap<String, usize>,
    /// Visitors' streams by link, and by link and key (`link key`); entries only while one is
    /// open. Each is also one of `anonymous`.
    by_link: HashMap<String, usize>,
    by_visitor: HashMap<String, usize>,
}

/// The shares of streams allowed: node, account, app, callers without an account per app, and
/// those callers on the whole node.
pub type Shares = (usize, usize, usize, usize, usize);

/// The streams open on this node, in total, by account and by app, and the shares allowed.
pub struct EventStreams(Mutex<Counts>, Shares);

impl Default for EventStreams {
    fn default() -> Self {
        Self::with_limits(
            MAX_EVENT_STREAMS,
            MAX_EVENT_STREAMS_PER_ACCOUNT,
            MAX_EVENT_STREAMS_PER_APP,
            MAX_EVENT_STREAMS_PER_APP,
            MAX_EVENT_STREAMS,
        )
    }
}

impl EventStreams {
    /// Streams limited to `node` in all, `account` per account, `app` per app, `anonymous`
    /// per app for callers without an account and `anonymous_node` of them on the whole node.
    #[must_use]
    pub fn with_limits(
        node: usize,
        account: usize,
        app: usize,
        anonymous: usize,
        anonymous_node: usize,
    ) -> Self {
        Self::with_shares((node, account, app, anonymous, anonymous_node))
    }

    /// Streams limited to `shares`.
    #[must_use]
    pub fn with_shares(shares: Shares) -> Self {
        Self(Mutex::default(), shares)
    }

    /// The shares it was made with.
    #[must_use]
    pub fn shares(&self) -> Shares {
        self.1
    }

    fn counts(&self) -> MutexGuard<'_, Counts> {
        // A panic while holding the lock leaves only counters, which stay consistent.
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The streams open on this node now.
    pub fn open(&self) -> usize {
        self.counts().total
    }

    /// A slot for one stream of `account` (`None`: a caller without an account, which an
    /// app any caller reaches admits; those of one app share a small share of their own)
    /// on `app`, held until the returned [`StreamSlot`] drops.
    ///
    /// # Errors
    /// The share the stream would go past, the account's (the anonymous callers', as
    /// [`Full::Account`]) judged first.
    pub fn take(self: &Arc<Self>, account: Option<&str>, app: &str) -> Result<StreamSlot, Full> {
        self.take_within(self.1, account, app)
    }

    /// [`EventStreams::take`] under `shares` (node, account, app, anonymous per app, anonymous
    /// on the node) in place of the ones it was made with; streams already held are never cut.
    ///
    /// # Errors
    /// As [`EventStreams::take`].
    pub fn take_within(
        self: &Arc<Self>,
        shares: Shares,
        account: Option<&str>,
        app: &str,
    ) -> Result<StreamSlot, Full> {
        self.take_as(shares, account, None, app)
    }

    /// A slot for one stream of the visitor `key` of public link `link` on `app`: at most
    /// [`MAX_STREAMS_PER_VISITOR`] for it and [`MAX_VISITOR_STREAMS_PER_LINK`] for its link,
    /// each also one of the share of callers without an account.
    ///
    /// # Errors
    /// [`Full::Visitor`], or the share past which a caller without an account would go.
    pub fn take_visitor(
        self: &Arc<Self>,
        link: &str,
        key: &str,
        app: &str,
    ) -> Result<StreamSlot, Full> {
        self.take_as(self.1, None, Some((link, key)), app)
    }

    fn take_as(
        self: &Arc<Self>,
        shares: Shares,
        account: Option<&str>,
        visitor: Option<(&str, &str)>,
        app: &str,
    ) -> Result<StreamSlot, Full> {
        let (node, per_account, per_app, per_anonymous, anonymous_node) = shares;
        let mut c = self.counts();
        let visitor = visitor.map(|(link, key)| (link.to_owned(), format!("{link} {key}")));
        if let Some((link, id)) = &visitor {
            if c.by_link.get(link).copied().unwrap_or(0) >= MAX_VISITOR_STREAMS_PER_LINK
                || c.by_visitor.get(id).copied().unwrap_or(0) >= MAX_STREAMS_PER_VISITOR
            {
                return Err(Full::Visitor);
            }
        }
        let (held, share) = match account {
            Some(a) => (c.by_account.get(a), per_account),
            None => (c.anonymous.get(app), per_anonymous),
        };
        if held.copied().unwrap_or(0) >= share
            || (account.is_none() && c.anonymous.values().sum::<usize>() >= anonymous_node)
        {
            return Err(Full::Account);
        }
        if c.by_app.get(app).copied().unwrap_or(0) >= per_app {
            return Err(Full::App);
        }
        if c.total >= node {
            return Err(Full::Node);
        }
        c.total += 1;
        *c.by_app.entry(app.to_owned()).or_default() += 1;
        let by = match account {
            Some(a) => (&mut c.by_account, a),
            None => (&mut c.anonymous, app),
        };
        *by.0.entry(by.1.to_owned()).or_default() += 1;
        if let Some((link, id)) = &visitor {
            *c.by_link.entry(link.clone()).or_default() += 1;
            *c.by_visitor.entry(id.clone()).or_default() += 1;
        }
        Ok(StreamSlot {
            streams: Arc::clone(self),
            account: account.map(str::to_owned),
            visitor,
            app: app.to_owned(),
        })
    }
}

/// One open stream, counted until it drops, on whichever path the stream ends.
pub struct StreamSlot {
    streams: Arc<EventStreams>,
    account: Option<String>,
    /// A visitor's: its link, and its link and key.
    visitor: Option<(String, String)>,
    app: String,
}

/// Takes one from `key`'s count, dropping the entry at zero.
fn release(map: &mut HashMap<String, usize>, key: &str) {
    let Some(n) = map.get_mut(key) else {
        return;
    };
    *n = n.saturating_sub(1);
    if *n == 0 {
        let _gone = map.remove(key);
    }
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        let mut c = self.streams.counts();
        c.total = c.total.saturating_sub(1);
        release(&mut c.by_app, &self.app);
        match &self.account {
            Some(a) => release(&mut c.by_account, a),
            None => release(&mut c.anonymous, &self.app),
        }
        if let Some((link, id)) = &self.visitor {
            release(&mut c.by_link, link);
            release(&mut c.by_visitor, id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_at_its_share_leaves_slots_for_others_and_gets_them_back_on_drop() {
        let s = Arc::new(EventStreams::default());
        let mut held: Vec<_> = (0..MAX_EVENT_STREAMS_PER_ACCOUNT)
            .map(|_| s.take(Some("alice"), "app").expect("within the share"))
            .collect();
        assert_eq!(s.take(Some("alice"), "other").err(), Some(Full::Account));
        let _bob = s.take(Some("bob"), "app").expect("another account");
        let _anon = s.take(None, "app").expect("a caller without an account");
        drop(held.pop());
        let again = s
            .take(Some("alice"), "app")
            .expect("the dropped slot is back");
        drop(held);
        drop(again);
        assert!(!s.counts().by_account.contains_key("alice"));
        assert_eq!(s.open(), 2);
    }

    #[test]
    fn one_app_and_the_node_have_shares_of_their_own() {
        let s = Arc::new(EventStreams::default());
        let accounts: Vec<String> = (0..MAX_EVENT_STREAMS / MAX_EVENT_STREAMS_PER_ACCOUNT)
            .map(|n| format!("a{n}"))
            .collect();
        let mut held = Vec::new();
        for a in accounts
            .iter()
            .take(MAX_EVENT_STREAMS_PER_APP / MAX_EVENT_STREAMS_PER_ACCOUNT)
        {
            for _ in 0..MAX_EVENT_STREAMS_PER_ACCOUNT {
                held.push(s.take(Some(a), "busy").expect("within the app's share"));
            }
        }
        assert_eq!(s.take(Some("late"), "busy").err(), Some(Full::App));
        assert_eq!(s.take(None, "busy").err(), Some(Full::App));
        let busy = MAX_EVENT_STREAMS_PER_APP / MAX_EVENT_STREAMS_PER_ACCOUNT;
        for (n, a) in accounts.iter().enumerate().skip(busy) {
            for _ in 0..MAX_EVENT_STREAMS_PER_ACCOUNT {
                let app = format!("app{}", n % 4);
                held.push(s.take(Some(a), &app).expect("within every share"));
            }
        }
        assert_eq!(s.open(), MAX_EVENT_STREAMS);
        assert_eq!(s.take(Some("late"), "quiet").err(), Some(Full::Node));
    }

    #[test]
    fn callers_without_an_account_share_a_small_share_per_app_and_leave_accounts_theirs() {
        let s = Arc::new(EventStreams::with_limits(16, 4, 8, 2, 8));
        let anon: Vec<_> = (0..2).map(|_| s.take(None, "app").unwrap()).collect();
        assert_eq!(s.take(None, "app").err(), Some(Full::Account));
        s.take(None, "other").expect("another app's share");
        let _alice = s
            .take(Some("alice"), "app")
            .expect("an account is not held back");
        drop(anon);
        let _again = s.take(None, "app").expect("the dropped slots are back");
    }

    #[test]
    fn callers_without_an_account_cannot_take_the_nodes_streams_across_apps() {
        let s = Arc::new(EventStreams::with_limits(16, 4, 8, 2, 8));
        let anon: Vec<_> = (0..4)
            .flat_map(|n| (0..2).map(move |_| n))
            .map(|n| s.take(None, &format!("app{n}")).expect("within the shares"))
            .collect();
        assert_eq!(s.take(None, "app4").err(), Some(Full::Account));
        let _alice = s
            .take(Some("alice"), "app4")
            .expect("an account still starts");
        drop(anon);
        let _again = s.take(None, "app4").expect("the dropped slots are back");
    }

    #[test]
    fn a_visitor_and_a_link_have_shares_of_their_own_inside_the_anonymous_one() {
        let s = Arc::new(EventStreams::default());
        let held: Vec<_> = (0..MAX_STREAMS_PER_VISITOR)
            .map(|_| s.take_visitor("l1", "k1", "app").expect("within its share"))
            .collect();
        assert_eq!(s.take_visitor("l1", "k1", "app").err(), Some(Full::Visitor));
        let _other = s
            .take_visitor("l1", "k2", "app")
            .expect("another visitor of the link");
        let link: Vec<_> = (0..MAX_VISITOR_STREAMS_PER_LINK)
            .map(|n| {
                s.take_visitor("l2", &format!("k{n}"), "app")
                    .expect("within the link's share")
            })
            .collect();
        assert_eq!(
            s.take_visitor("l2", "late", "app").err(),
            Some(Full::Visitor)
        );
        drop(held);
        drop(link);
        let _again = s
            .take_visitor("l1", "k1", "app")
            .expect("the dropped slots are back");
        assert_eq!(s.counts().by_link.len(), 1);
        assert_eq!(s.counts().anonymous.get("app"), Some(&2));
    }

    #[test]
    fn shares_given_at_the_take_apply_to_the_next_stream_and_cut_none_held() {
        let s = Arc::new(EventStreams::with_limits(16, 4, 8, 2, 8));
        let held: Vec<_> = (0..4).map(|_| s.take(Some("a"), "app").unwrap()).collect();
        assert_eq!(
            s.take_within((16, 2, 8, 2, 8), Some("a"), "app").err(),
            Some(Full::Account)
        );
        assert_eq!(s.open(), 4, "the held streams stay");
        let _more = s
            .take_within((16, 5, 8, 2, 8), Some("a"), "app")
            .expect("a raised share admits one more");
        drop(held);
    }
}
