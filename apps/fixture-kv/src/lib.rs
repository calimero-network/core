//! The cluster tests' key-value fixture (v1's `apps/kv-store`, cut to what the
//! cluster tests call). Method names and arguments are the ABI's camelCase ones.

use calimero_sdk::files;
use calimero_sdk::prelude::*;
use calimero_sdk::Request;

#[derive(Record)]
#[table(key = "key")]
pub struct Entry {
    pub key: String,
    pub value: String,
}

/// A note.
#[derive(Record)]
#[table(key = "id")]
pub struct Note {
    pub id: String,
    pub title: String,
    pub body: String,
}

/// One tick of `beat`, in the order the ticks were applied.
#[derive(Record)]
#[table(key = "n")]
pub struct Beat {
    /// The tick's position, zero-padded so a scan returns ticks in order.
    pub n: String,
    pub scheduled: u64,
    /// `0`: the timer's first tick.
    pub previous: u64,
    /// The entry timestamp the tick ran at.
    pub at: u64,
}

/// A `beat` tick as `beats` lists it (64-bit integers as decimal strings).
#[derive(serde::Serialize, AbiType)]
pub struct BeatOut {
    pub scheduled: String,
    pub previous: Option<String>,
    pub at: String,
}

#[app::state(version = 1)]
pub struct Kv {
    entries: Table<Entry>,
    size: Counter,
    beats: Table<Beat>,
    beat_count: Counter,
    /// `failUntil` and `stallUntil`, app times in ms as decimal strings.
    beat_faults: UnorderedMap<String, String>,
    /// Uploaded blobs by name: a typed reference keeps the blob alive.
    files: UnorderedMap<String, BlobRef>,
    notes: Table<Note>,
    /// What `onXcallFailed` was told, by method: `"<app>|<reason>"`.
    xcall_failures: UnorderedMap<String, String>,
    /// What the `enrich` action brought back, by key.
    enrichments: UnorderedMap<String, String>,
    /// What `onActionFailed` was told, by method.
    action_failures: UnorderedMap<String, String>,
    /// The apps the node created with this instance (`uses` with `mode: create`), by name,
    /// as `init` was told them.
    links: UnorderedMap<String, String>,
}

/// `{ key }`, as an action passes it on.
#[derive(serde::Serialize)]
struct KeyArg<'a> {
    key: &'a str,
}

/// `{ account }`, as `askRole` passes it on.
#[derive(serde::Serialize)]
struct AccountArg<'a> {
    account: &'a str,
}

/// The role `account` holds in the app's organization, in lower case.
fn role_of(account: &str) -> Option<String> {
    env::org_role(account).map(|r| format!("{r:?}").to_lowercase())
}

/// The caller's own, as [`role_of`]; `None` for a caller without an account.
fn caller_role() -> Option<String> {
    match env::caller() {
        env::Caller::Account(a) | env::Caller::ApiKey { account: a, .. } => role_of(&a),
        _ => None,
    }
}

/// `{ app, account, key, viewed }`, as `startAskRoleTwice` passes them to its action.
#[derive(serde::Serialize)]
struct AskArgs<'a> {
    app: &'a str,
    account: &'a str,
    key: &'a str,
    viewed: bool,
}

/// `{ app, key }`, as `startWho` passes them to its action.
#[derive(serde::Serialize)]
struct WhoArgs<'a> {
    app: &'a str,
    key: &'a str,
}

/// A method that takes no arguments, as an xcall sends them.
#[derive(serde::Serialize)]
struct NoArgs {}

/// `{ method }`, as `relayStart` sends it.
#[derive(serde::Serialize)]
struct MethodArg<'a> {
    method: &'a str,
}

/// Who called and through which app, as the cluster tests compare it: `account:<id>`,
/// `key:<id>` or `app:<id>`, then ` via:<app>` when another app called as the person
/// (`env::via`).
fn who() -> String {
    let caller = match env::caller() {
        env::Caller::Account(a) => format!("account:{a}"),
        env::Caller::ApiKey { key_id, .. } => format!("key:{key_id}"),
        env::Caller::App(a) => format!("app:{a}"),
        env::Caller::Visitor { link, key } => format!("visitor:{link}:{key}"),
        other => format!("other:{other:?}"),
    };
    match env::via() {
        Some(via) => format!("{caller} via:{via}"),
        None => caller,
    }
}

/// `hop`'s arguments, as an xcall sends them.
#[derive(serde::Serialize)]
struct HopArgs {
    fanout: u32,
}

/// `{ run }`, as `viewWithRun` sends it.
#[derive(serde::Serialize)]
struct RunArg<'a> {
    run: &'a str,
}

/// `setFromApp`'s arguments, as an xcall sends them.
#[derive(serde::Serialize)]
struct SetArgs<'a> {
    key: &'a str,
    value: &'a str,
}

/// `stream`'s arguments, as `startStream` passes them.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct StreamArgs<'a> {
    prompt: &'a str,
    chunk: u32,
    pace_ms: u32,
}

/// A file as `file` lists it (the size as a decimal string).
#[derive(serde::Serialize, AbiType)]
pub struct FileOut {
    pub id: String,
    pub size: String,
    pub mime: String,
}

#[app::error]
pub enum Error {
    NotFound {
        key: String,
    },
    BeatFailed,
    /// The captcha service did not accept the answer.
    CaptchaFailed,
}

/// `{ token }`.
#[derive(serde::Serialize)]
struct TokenArg<'a> {
    token: &'a str,
}

/// `{ id }`.
#[derive(serde::Serialize)]
struct IdArg<'a> {
    id: &'a str,
}

/// `{ parts: [{ id }] }`.
#[derive(serde::Serialize)]
struct PartsArg<'a> {
    parts: [IdArg<'a>; 1],
}

/// `slowBump`'s arguments.
#[derive(serde::Serialize)]
struct BumpArgs<'a> {
    key: &'a str,
    spins: u32,
}

/// `verify`'s arguments in the captcha service (`apps/fixture-captcha`).
#[derive(serde::Serialize)]
struct Verify<'a> {
    id: &'a str,
    answer: &'a str,
}

#[app::event]
pub enum Event {
    Inserted { key: String, value: String },
    Updated { key: String, value: String },
    Removed { key: String },
    Cleared,
    Told { text: String },
}

/// The most entries one `entries` call lists.
const LIST_LIMIT: u32 = 1000;
/// `beat`'s interval: long, so the other cluster tests see no ticks; timer tests move
/// the nodes' app clocks forward instead.
const BEAT_MS: u64 = 3_600_000;

#[app::logic]
#[allow(clippy::len_without_is_empty)]
impl Kv {
    /// `links`: the apps the node created with this instance, when its release creates
    /// any (the node passes them; a client never does).
    #[app::init]
    pub fn init(links: Option<std::collections::BTreeMap<String, String>>) -> app::Result<Self> {
        let mut s = Self::load();
        for (name, app) in links.unwrap_or_default() {
            let _prev = s.links.insert(&name, &app)?;
        }
        Ok(s)
    }

    /// What `init` was told of the apps created with this instance.
    #[app::view]
    pub fn links(&self) -> app::Result<std::collections::BTreeMap<String, String>> {
        let page = self.links.page(FindOpts::default().limit(LIST_LIMIT))?;
        Ok(page.items.into_iter().collect())
    }

    /// The app linked under `name` now (`env::linked`): a member made with this instance or
    /// an app its owner attached since.
    #[app::view]
    pub fn linked(&self, name: String) -> app::Result<Option<String>> {
        Ok(env::linked(&name))
    }

    /// The app's tag of `data` (`env::sign`).
    #[app::view]
    pub fn mac_sign(&self, data: Vec<u8>) -> app::Result<Vec<u8>> {
        env::sign(&data)
    }

    /// Whether `tag` is the app's tag of `data` (`env::verify`).
    #[app::view]
    pub fn mac_verify(&self, data: Vec<u8>, tag: Vec<u8>) -> app::Result<bool> {
        env::verify(&data, &tag)
    }

    /// An action: signs `data` and writes the tag, as a JSON byte array, under `key`.
    #[app::action]
    pub fn mac_sign_action(ctx: &mut ActionCtx, key: String, data: Vec<u8>) -> app::Result<()> {
        let tag = serde_json::to_string(&env::sign(&data)?).unwrap_or_default();
        ctx.call::<(), _>(
            "applyEnrichment",
            &SetArgs {
                key: &key,
                value: &tag,
            },
        )?;
        Ok(())
    }

    /// An action: reports `amount` of `unit` as the app's usage (`env::usage`).
    #[app::action]
    pub fn report_usage(_ctx: &mut ActionCtx, unit: String, amount: u64) -> app::Result<()> {
        env::usage(&unit, amount)
    }

    /// The instance whose unit this app is a member of (`env::unit_of`): the one whose
    /// release created it; none for an app created on its own.
    #[app::view]
    pub fn unit_of(&self) -> app::Result<Option<String>> {
        Ok(env::unit_of())
    }

    /// The scope of the caller's grant (`env::grant_scope`): what the instance's managers set
    /// on the person's grant, which the app would use to keep a guest to part of it; none for
    /// a caller reaching the app another way.
    #[app::view]
    pub fn grant_scope(&self) -> app::Result<Option<String>> {
        Ok(env::grant_scope())
    }

    /// Sets `key`; emits `Inserted` for a new key, `Updated` for an existing one.
    pub fn set(&mut self, key: String, value: String) -> app::Result<()> {
        let event = self.upsert(&key, &value)?;
        env::emit(event, Audience::All)?;
        Ok(())
    }

    /// Sets every row of `rows`, without events.
    pub fn set_many(
        &mut self,
        rows: std::collections::BTreeMap<String, String>,
    ) -> app::Result<()> {
        for (key, value) in &rows {
            let _event = self.upsert(key, value)?;
        }
        Ok(())
    }

    /// Keeps `count` files of `len` bytes each, the bytes of each `seed` its own.
    pub fn put_files(&mut self, seed: u32, count: u32, len: u32) -> app::Result<()> {
        use std::io::Write as _;

        let mut piece = vec![0_u8; 64 << 10];
        for n in 0..count {
            let mut left = len as usize;
            let mut state = (u64::from(seed) << 32) | u64::from(n);
            let mut writer = files::create()?;
            while left > 0 {
                let now = left.min(piece.len());
                for word in piece[..now.next_multiple_of(8)].as_chunks_mut::<8>().0 {
                    // splitmix64: bytes that do not compress and that no other file has.
                    state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
                    let mut z = state;
                    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                    *word = (z ^ (z >> 31)).to_le_bytes();
                }
                writer.write_all(&piece[..now])?;
                left -= now;
            }
            let blob = writer.finish()?;
            self.files.insert(&blob.id(), &blob)?;
        }
        Ok(())
    }

    /// Emits `Told { text }` to `to`: `all`, `caller`, `org`, `admins`, `team:<id>`,
    /// `accounts:<a>,<b>` or `visitors:<key>,<key>`.
    pub fn tell(&mut self, to: String, text: String) -> app::Result<()> {
        tell_to(&to, text)
    }

    /// [`Self::tell`] as a public method: a visitor through a link calls it.
    #[app::public]
    pub fn tell_public(&mut self, to: String, text: String) -> app::Result<()> {
        tell_to(&to, text)
    }

    /// Sets `key` as `set` does, once the captcha service `captcha` (another app of the
    /// organization) accepted `answer` to its challenge `challenge`: a synchronous xcall,
    /// in this same call, before anything is written.
    pub async fn set_human(
        &mut self,
        key: String,
        value: String,
        captcha: String,
        challenge: String,
        answer: String,
    ) -> app::Result<()> {
        let solved: bool = env::xcall_call(
            &captcha,
            "verify",
            &Verify {
                id: &challenge,
                answer: &answer,
            },
        )
        .await?;
        if !solved {
            app::bail!(Error::CaptchaFailed);
        }
        self.set(key, value)
    }

    /// Sets `key` as `set` does, once the captcha service `captcha` accepted Cloudflare
    /// Turnstile token `token`: the service checks it with Turnstile from its own call,
    /// all inside this one.
    pub async fn set_human_turnstile(
        &mut self,
        key: String,
        value: String,
        captcha: String,
        token: String,
    ) -> app::Result<()> {
        let solved: bool =
            env::xcall_call(&captcha, "verifyTurnstile", &TokenArg { token: &token }).await?;
        if !solved {
            app::bail!(Error::CaptchaFailed);
        }
        self.set(key, value)
    }

    /// The state of challenge `challenge` in the captcha service `captcha`, read through
    /// a synchronous `xcall.view`.
    #[app::view]
    pub async fn captcha_status(&self, captcha: String, challenge: String) -> app::Result<String> {
        env::xcall_view(&captcha, "status", &IdArg { id: &challenge }).await
    }

    /// `method` of app `app` with `{ id }`, read through a synchronous `xcall.view`.
    #[app::view]
    pub async fn xview_id(&self, app: String, method: String, id: String) -> app::Result<String> {
        let seen: calimero_sdk::__private::serde_json::Value =
            env::xcall_view(&app, &method, &IdArg { id: &id }).await?;
        Ok(seen.to_string())
    }

    /// `method` of app `app` with `{ parts: [{ id }] }`, read through a synchronous `xcall.view`.
    #[app::view]
    pub async fn xview_parts(
        &self,
        app: String,
        method: String,
        id: String,
    ) -> app::Result<String> {
        let parts = [IdArg { id: &id }];
        let seen: calimero_sdk::__private::serde_json::Value =
            env::xcall_view(&app, &method, &PartsArg { parts }).await?;
        Ok(seen.to_string())
    }

    /// Sets `key` without an event (for values over the 16 KiB event limit).
    pub fn put(&mut self, key: String, value: String) -> app::Result<()> {
        let _event = self.upsert(&key, &value)?;
        Ok(())
    }

    /// Writes `n` keys (`fill-0` ..) of `size` bytes each, one `Inserted` event per new key.
    pub fn fill(&mut self, n: u32, size: u32) -> app::Result<()> {
        let value = "x".repeat(size as usize);
        for i in 0..n {
            let event = self.upsert(&format!("fill-{i}"), &value)?;
            env::emit(event, Audience::All)?;
        }
        Ok(())
    }

    /// Writes `n` keys (`quiet-0` ..) of `size` bytes each without events, so only the run's
    /// write limits (10,000 writes, 1 MiB) stop it: the refused write's typed `RunLimit`.
    pub fn fill_quiet(&mut self, n: u32, size: u32) -> app::Result<()> {
        let value = "x".repeat(size as usize);
        for i in 0..n {
            let _event = self.upsert(&format!("quiet-{i}"), &value)?;
        }
        Ok(())
    }

    /// Never returns: runs until the node's fuel or wall-clock budget stops it.
    pub fn spin(&mut self) -> app::Result<()> {
        let mut n: u64 = 0;
        loop {
            n = std::hint::black_box(n.wrapping_add(1));
        }
    }

    /// Grows memory by nothing `times` over, which takes long for the fuel it costs.
    pub fn linger(&mut self, times: u32) -> app::Result<u32> {
        #[cfg(target_arch = "wasm32")]
        for _ in 0..times {
            let _pages = core::arch::wasm32::memory_grow::<0>(0);
        }
        Ok(times)
    }

    /// Traps: past the run's memory, past its stack, or in a panic.
    pub fn trap(&mut self, how: String) -> app::Result<()> {
        // Keeps nothing in linear memory, whose own stack would end first.
        #[inline(never)]
        #[expect(unconditional_recursion, reason = "it is to run out of stack")]
        fn deeper(n: u64) -> u64 {
            deeper(n.wrapping_mul(31) ^ 7).rotate_left(3) ^ n
        }
        match how.as_str() {
            "memory" => drop(std::hint::black_box(vec![1_u8; 128 << 20])),
            "stack" => drop(std::hint::black_box(deeper(0))),
            _ => panic!("asked to"),
        }
        Ok(())
    }

    /// The entry timestamp this call ran at; writes nothing.
    pub fn stamp(&mut self) -> app::Result<u64> {
        Ok(env::time_now())
    }

    /// The time a view sees: the last applied entry's timestamp.
    #[app::view]
    pub fn time_now(&self) -> app::Result<u64> {
        Ok(env::time_now())
    }

    /// Holds `pages` 64 KiB pages of heap, one byte of each written (writing them all would
    /// spend the run's fuel), and returns how many bytes it held: the run's linear memory
    /// grows past what the module declares (the memory meter).
    #[app::view]
    pub fn hold(&self, pages: u32) -> app::Result<u64> {
        let mut held = vec![0_u8; pages as usize * 65_536];
        for byte in held.iter_mut().step_by(65_536) {
            *byte = 1;
        }
        Ok(std::hint::black_box(&held).len() as u64)
    }

    /// A fresh unique id; writes nothing.
    pub fn new_id(&mut self) -> app::Result<String> {
        Ok(env::unique_id())
    }

    /// A timer: records the tick's slot and the previous one. A tick fails while
    /// its slot is within a `failBeats` window, and spins (until the node's deadline)
    /// while its entry time is within a `stallBeats` window.
    #[app::every("24h")]
    pub fn beat(&mut self) -> app::Result<()> {
        let Some(tick) = env::timer() else {
            app::bail!(Error::BeatFailed);
        };
        let now = env::time_now();
        if now < self.fault("stallUntil")? {
            let mut n: u64 = 0;
            loop {
                n = std::hint::black_box(n.wrapping_add(1));
            }
        }
        if tick.scheduled <= self.fault("failUntil")? {
            app::bail!(Error::BeatFailed);
        }
        let n = self.beat_count.increment()?;
        self.beats.upsert(Beat {
            n: format!("{n:020}"),
            scheduled: tick.scheduled,
            previous: tick.previous.unwrap_or(0),
            at: now,
        })?;
        Ok(())
    }

    /// Every `beat` tick applied, oldest first (up to 1000).
    #[app::view]
    pub fn beats(&self) -> app::Result<Vec<BeatOut>> {
        let page = self.beats.scan(FindOpts::default().limit(LIST_LIMIT))?;
        Ok(page
            .items
            .into_iter()
            .map(|b| BeatOut {
                scheduled: b.scheduled.to_string(),
                previous: (b.previous != 0).then(|| b.previous.to_string()),
                at: b.at.to_string(),
            })
            .collect())
    }

    /// Makes the `beat` ticks of the next `n` slots (from this call's time) fail.
    pub fn fail_beats(&mut self, n: u32) -> app::Result<()> {
        let until = env::time_now() + u64::from(n) * BEAT_MS;
        self.beat_faults
            .insert(&"failUntil".to_owned(), &until.to_string())?;
        Ok(())
    }

    /// Makes `beat` ticks that run within `ms` of this call's time spin until they time
    /// out; returns the app time the window ends at.
    pub fn stall_beats(&mut self, ms: u64) -> app::Result<u64> {
        let until = env::time_now() + ms;
        self.beat_faults
            .insert(&"stallUntil".to_owned(), &until.to_string())?;
        Ok(until)
    }

    /// Names a file the app holds `name`: state refers to it from now on.
    pub fn attach(&mut self, name: String, blob: BlobRef) -> app::Result<()> {
        self.files.insert(&name, &blob)?;
        Ok(())
    }

    /// Keeps the byte body of the call under its id and answers the id; none for a call without one.
    #[app::accepts_body]
    pub fn put_body(&mut self) -> app::Result<Option<String>> {
        let Some(blob) = files::body() else {
            return Ok(None);
        };
        self.files.insert(&blob.id(), &blob)?;
        Ok(Some(blob.id()))
    }

    /// Keeps a byte body of at most 1 MiB, a public link visitor's included, under its id;
    /// answers `<id> <who sent it>`, none for a call without one. Without `keep` it fails after
    /// reading the body, so no call keeps it.
    #[app::public]
    #[app::accepts_body(visitors, max = "1MiB")]
    pub fn put_visitor_body(&mut self, keep: bool) -> app::Result<Option<String>> {
        let Some(blob) = files::body() else {
            return Ok(None);
        };
        if !keep {
            app::bail!(Error::BeatFailed);
        }
        self.files.insert(&blob.id(), &blob)?;
        Ok(Some(format!("{} {}", blob.id(), who())))
    }

    /// Answers the id of the call's byte body and keeps nothing: the file goes after its hold.
    #[app::accepts_body]
    pub fn drop_body(&mut self) -> app::Result<Option<String>> {
        Ok(files::body().map(|blob| blob.id()))
    }

    /// Drops the name; the file goes once nothing refers to it.
    pub fn detach(&mut self, name: String) -> app::Result<bool> {
        Ok(self.files.remove(&name)?.is_some())
    }

    /// The file named `name`, with what the node recorded of it; `null` if the name is
    /// unknown or the file is gone.
    #[app::view]
    pub fn file(&self, name: String) -> app::Result<Option<FileOut>> {
        let Some(blob) = self.files.get(&name)? else {
            return Ok(None);
        };
        Ok(files::info(&blob).map(|i| FileOut {
            id: blob.id(),
            size: i.size.to_string(),
            mime: i.content_type,
        }))
    }

    /// Sends `setFromApp { key, value }` to app `app`.
    pub fn relay(&mut self, app: String, key: String, value: String) -> app::Result<()> {
        env::xcall(
            &app,
            "setFromApp",
            &SetArgs {
                key: &key,
                value: &value,
            },
        )?;
        Ok(())
    }

    /// Sends `set { key, value }` to app `app`, which takes no xcalls.
    pub fn relay_to_set(&mut self, app: String, key: String, value: String) -> app::Result<()> {
        env::xcall(
            &app,
            "set",
            &SetArgs {
                key: &key,
                value: &value,
            },
        )?;
        Ok(())
    }

    /// Sets `key` from another app's xcall.
    #[app::allow(app = "*")]
    pub fn set_from_app(&mut self, key: String, value: String) -> app::Result<()> {
        let _event = self.upsert(&key, &value)?;
        Ok(())
    }

    /// Counts one more under `hops`, then sends this app `hop { fanout }` `fanout` times:
    /// a chain of xcalls that, once a client starts it, no client keeps going.
    #[app::allow(app = "*")]
    pub fn hop(&mut self, fanout: u32) -> app::Result<()> {
        let hops = self
            .entries
            .get("hops")?
            .and_then(|e| e.value.parse::<u32>().ok())
            .unwrap_or(0)
            + 1;
        let _event = self.upsert("hops", &hops.to_string())?;
        let me = env::app_id();
        for _ in 0..fanout {
            env::xcall(&me, "hop", &HopArgs { fanout })?;
        }
        Ok(())
    }

    /// Counts one more under `bounces`, then sends `bounce` to app `app`. To an app that does
    /// not exist it is dead-lettered, and `onXcallFailed` sends it again: a loop through
    /// failures that, once a client starts it, no client keeps going.
    pub fn bounce(&mut self, app: String) -> app::Result<()> {
        let bounces = self
            .entries
            .get("bounces")?
            .and_then(|e| e.value.parse::<u32>().ok())
            .unwrap_or(0)
            + 1;
        let _event = self.upsert("bounces", &bounces.to_string())?;
        env::xcall(&app, "bounce", &NoArgs {})?;
        Ok(())
    }

    /// Sends `recordWho { key }` to app `app`: the target stores whom this run served.
    pub fn relay_who(&mut self, app: String, key: String) -> app::Result<()> {
        env::xcall(&app, "recordWho", &KeyArg { key: &key })?;
        Ok(())
    }

    /// Calls `recordWho { key }` on app `app` synchronously.
    pub async fn call_who(&mut self, app: String, key: String) -> app::Result<()> {
        let _done: Option<()> = env::xcall_call(&app, "recordWho", &KeyArg { key: &key }).await?;
        Ok(())
    }

    /// [`Self::call_who`] as a public method: a visitor through a link calls it.
    #[app::public]
    pub async fn visit_who(&mut self, app: String, key: String) -> app::Result<()> {
        let _done: Option<()> = env::xcall_call(&app, "recordWho", &KeyArg { key: &key }).await?;
        Ok(())
    }

    /// Starts the `whoAction` action for `app` and `key`; returns its key.
    pub fn start_who(&mut self, app: String, key: String) -> app::Result<String> {
        env::start_action(
            "whoAction",
            &WhoArgs {
                app: &app,
                key: &key,
            },
        )
    }

    /// An action: asks app `app`'s `whoView` and writes what it answered, or the refusal,
    /// under `key` through `applyEnrichment`.
    #[app::action]
    pub fn who_action(ctx: &mut ActionCtx, app: String, key: String) -> app::Result<()> {
        let seen = app::block_on(env::xcall_view::<String, _>(&app, "whoView", &NoArgs {}));
        let value = seen.unwrap_or_else(|e| format!("error:{}", e.fields));
        ctx.call::<(), _>(
            "applyEnrichment",
            &SetArgs {
                key: &key,
                value: &value,
            },
        )?;
        Ok(())
    }

    /// Starts the `roleAction` action for `key`; returns its key.
    pub fn start_role(&mut self, key: String) -> app::Result<String> {
        env::start_action("roleAction", &KeyArg { key: &key })
    }

    /// An action: writes its starter's role in the app's organization, as `myRole` answers it,
    /// under `key` through `applyEnrichment`.
    #[app::action]
    pub fn role_action(ctx: &mut ActionCtx, key: String) -> app::Result<()> {
        let value = caller_role().unwrap_or_else(|| "none".to_owned());
        ctx.call::<(), _>(
            "applyEnrichment",
            &SetArgs {
                key: &key,
                value: &value,
            },
        )?;
        Ok(())
    }

    /// Asks app `app`'s `roleOf` synchronously: the role it sees `account` hold.
    pub async fn ask_role(&mut self, app: String, account: String) -> app::Result<String> {
        env::xcall_call(&app, "roleOf", &AccountArg { account: &account }).await
    }

    /// The role `account` holds in the app's organization (`none` for none), for another app.
    #[app::allow(app = "*")]
    pub fn role_of(&mut self, account: String) -> app::Result<String> {
        Ok(role_of(&account).unwrap_or_else(|| "none".to_owned()))
    }

    /// As `roleOf`, read, for another app or an action of its own.
    #[app::view]
    #[app::allow(app = "*")]
    pub fn role_seen(&self, account: String) -> app::Result<String> {
        Ok(role_of(&account).unwrap_or_else(|| "none".to_owned()))
    }

    /// Asks app `app`'s `whoView` synchronously: whom it saw this run serve.
    pub async fn ask_who(&mut self, app: String) -> app::Result<String> {
        env::xcall_view(&app, "whoView", &NoArgs {}).await
    }

    /// Calls `recordWho { key }` and views `whoView` on app `app` in one batch: answers each
    /// outcome (`ok`, the view's answer, or `error:<fields>`), so one refused request does
    /// not hide the other.
    pub async fn who_both(&mut self, app: String, key: String) -> app::Result<Vec<String>> {
        let (call, view) = app::join!(
            env::xcall_call::<Option<()>, _>(&app, "recordWho", &KeyArg { key: &key }),
            env::xcall_view::<String, _>(&app, "whoView", &NoArgs {}),
        );
        Ok(vec![
            call.map_or_else(|e| format!("error:{}", e.fields), |_| "ok".to_owned()),
            view.unwrap_or_else(|e| format!("error:{}", e.fields)),
        ])
    }

    /// Views `method` of app `app` with `{ run }`, as a hand-written xcall would.
    #[app::view]
    pub async fn view_with_run(&self, app: String, method: String, run: String) -> app::Result<()> {
        let _seen: Option<calimero_sdk::__private::serde_json::Value> =
            env::xcall_view(&app, &method, &RunArg { run: &run }).await?;
        Ok(())
    }

    /// Calls `slowBump { key, spins }` on apps `a` and `b` together (`app::join!`): one
    /// batch, which the node runs at once, so this run waits for the slower of the two, not
    /// for both. Answers their counts; with `stall`, then runs until the node's deadline
    /// stops it (a timeout is not logged, so a retry with the same key runs this again, and
    /// the two calls replay their answers instead of counting twice).
    pub async fn bump_both(
        &mut self,
        a: String,
        b: String,
        key: String,
        spins: u32,
        stall: Option<bool>,
    ) -> app::Result<Vec<u32>> {
        let args = BumpArgs { key: &key, spins };
        let (x, y) = app::join!(
            env::xcall_call::<u32, _>(&a, "slowBump", &args),
            env::xcall_call::<u32, _>(&b, "slowBump", &args),
        );
        let counts = vec![x?, y?];
        // Host calls, not a busy loop. Each costs fuel per byte, so the test that
        // stalls gives its cluster fuel enough for the wall clock to stop the run first.
        while stall == Some(true) {
            let _ = std::hint::black_box(env::random_bytes(1 << 20));
        }
        Ok(counts)
    }

    /// Draws 1 MiB of randomness from the host `spins` times, then counts one more under
    /// `key` and answers the count: a slow target for `bumpBoth`. The host fills the bytes,
    /// which costs fuel per byte, so the test sizing it in wall time lifts its fuel.
    /// Also stores the run's time
    /// (the entry's, stamped as the run starts) under `<key>@<count>`, so a test tells calls
    /// that started together from calls that took turns.
    #[app::allow(app = "*")]
    pub fn slow_bump(&mut self, key: String, spins: u32) -> app::Result<u32> {
        let started = env::time_now();
        for _ in 0..spins {
            let _ = std::hint::black_box(env::random_bytes(1 << 20));
        }
        let count = self
            .entries
            .get(&key)?
            .and_then(|e| e.value.parse::<u32>().ok())
            .unwrap_or(0)
            + 1;
        let _event = self.upsert(&key, &count.to_string())?;
        let _event = self.upsert(&format!("{key}@{count}"), &started.to_string())?;
        Ok(count)
    }

    /// Stores under `key` who called and through which app (`env::caller`, `env::via`).
    #[app::allow(app = "*")]
    pub fn record_who(&mut self, key: String) -> app::Result<()> {
        let _event = self.upsert(&key, &who())?;
        Ok(())
    }

    /// Who called and through which app, as `recordWho` stores it.
    #[app::view]
    #[app::allow(app = "*")]
    pub fn who_view(&self) -> app::Result<String> {
        Ok(who())
    }

    /// A public method: anyone the instance lets in calls it, a visitor through a public
    /// link included (whatever the instance's access). Stores who signed under `sign:<who>`
    /// and answers who it was (`visitor:<link>:<key>` for a visitor).
    #[app::public]
    pub fn sign_guestbook(&mut self, note: String) -> app::Result<String> {
        let who = who();
        let _event = self.upsert(&format!("sign:{who}"), &note)?;
        Ok(who)
    }

    /// A public view: who is calling (`visitor:<link>:<key>` for a visitor).
    #[app::view]
    #[app::public]
    pub fn whoami_public(&self) -> app::Result<String> {
        Ok(who())
    }

    /// The platform's report of an xcall it dead-lettered.
    #[app::allow(system)]
    pub fn on_xcall_failed(
        &mut self,
        app: String,
        method: String,
        reason: String,
    ) -> app::Result<()> {
        self.xcall_failures
            .insert(&method, &format!("{app}|{reason}"))?;
        if method == "bounce" {
            return self.bounce(app);
        }
        Ok(())
    }

    /// What `onXcallFailed` was told, by method.
    #[app::view]
    pub fn xcall_failures(&self) -> app::Result<std::collections::BTreeMap<String, String>> {
        let page = self
            .xcall_failures
            .page(FindOpts::default().limit(LIST_LIMIT))?;
        Ok(page.items.into_iter().collect())
    }

    /// Starts the `enrich` action for `key`; returns its key.
    pub fn start_enrich(&mut self, key: String) -> app::Result<String> {
        env::start_action("enrich", &KeyArg { key: &key })
    }

    /// An action: reads `key` through `enrichSource`, sends it to the echo host with the
    /// action's key, and writes what came back through `applyEnrichment`. A secret the
    /// release binds to the echo host (`ECHO_KEY`, in tests) is attached by the node, never
    /// named here.
    #[app::action]
    pub fn enrich(ctx: &mut ActionCtx, key: String) -> app::Result<()> {
        let value: Option<String> = ctx.view("enrichSource", &KeyArg { key: &key })?;
        let request = Request::get(format!(
            "https://echo.outbound.test/v1/enrich?v={}",
            value.unwrap_or_default()
        ))
        .header("Idempotency-Key", &ctx.key());
        let response = ctx.fetch(&request)?;
        let summary = format!("{} {}", response.status, response.text());
        ctx.call::<(), _>(
            "applyEnrichment",
            &SetArgs {
                key: &key,
                value: &summary,
            },
        )?;
        Ok(())
    }

    /// An action: `enrich`, then reports `amount` of `unit` as what that request used, as a
    /// connector that meters what it calls does.
    #[app::action]
    pub fn enrich_metered(
        ctx: &mut ActionCtx,
        key: String,
        unit: String,
        amount: u64,
    ) -> app::Result<()> {
        let value: Option<String> = ctx.view("enrichSource", &KeyArg { key: &key })?;
        let request = Request::get(format!(
            "https://echo.outbound.test/v1/enrich?v={}",
            value.unwrap_or_default()
        ));
        let response = ctx.fetch(&request)?;
        let summary = format!("{} {}", response.status, response.text());
        ctx.call::<(), _>(
            "applyEnrichment",
            &SetArgs {
                key: &key,
                value: &summary,
            },
        )?;
        env::usage(&unit, amount)
    }

    /// `enrich` with a 120 s budget, which its request to the echo host gets too.
    #[app::action(wall_secs = 120)]
    pub fn long_enrich(ctx: &mut ActionCtx, key: String) -> app::Result<()> {
        let request = Request::get("https://echo.outbound.test/v1/long");
        let response = ctx.fetch(&request)?;
        let summary = format!("{} {}", response.status, response.text());
        ctx.call::<(), _>(
            "applyEnrichment",
            &SetArgs {
                key: &key,
                value: &summary,
            },
        )?;
        Ok(())
    }

    /// Asks app `app`, through a delivered xcall, to start its action `method`.
    pub fn relay_start(&mut self, app: String, method: String) -> app::Result<()> {
        env::xcall(&app, "startFromApp", &MethodArg { method: &method })?;
        Ok(())
    }

    /// A delivery that starts this app's action `method`, as the sending app.
    #[app::allow(app = "*")]
    pub fn start_from_app(&mut self, method: String) -> app::Result<String> {
        env::start_action(&method, &NoArgs {})
    }

    /// Starts the `stream` action for `prompt`, echoed back `chunk` characters an event,
    /// `pace_ms` apart; returns its key.
    pub fn start_stream(
        &mut self,
        prompt: String,
        chunk: u32,
        pace_ms: u32,
    ) -> app::Result<String> {
        env::start_action(
            "stream",
            &StreamArgs {
                prompt: &prompt,
                chunk,
                pace_ms,
            },
        )
    }

    /// An action: asks the echo host for a streamed answer, which echoes the request body
    /// back as events, and writes the answer under the action's key through `applyEnrichment`.
    #[app::action]
    pub fn stream(
        ctx: &mut ActionCtx,
        prompt: String,
        chunk: u32,
        pace_ms: u32,
    ) -> app::Result<()> {
        let body = serde_json::json!({ "prompt": prompt });
        let request = Request::post(
            format!("https://echo.outbound.test/v1/stream?chunk={chunk}&pace_ms={pace_ms}"),
            body.to_string(),
        )
        .header("content-type", "application/json")
        .header("calimero-stream", "sse");
        let answer = ctx.fetch(&request)?.text();
        ctx.call::<(), _>(
            "applyEnrichment",
            &SetArgs {
                key: &ctx.key(),
                value: &answer,
            },
        )?;
        Ok(())
    }

    /// An action that fails at once with an app error. Another app's delivery may start it.
    #[app::action]
    #[app::allow(app = "*")]
    pub fn explode(_ctx: &mut ActionCtx) -> app::Result<()> {
        app::bail!(Error::BeatFailed)
    }

    /// An action that reads app `app`'s `enrichSource` for `key` through a synchronous xcall.
    #[app::action]
    pub async fn enrich_from(_ctx: &mut ActionCtx, app: String, key: String) -> app::Result<()> {
        let _value: Option<String> =
            env::xcall_view(&app, "enrichSource", &KeyArg { key: &key }).await?;
        Ok(())
    }

    /// Starts the `askRoleTwice` action, for an app; returns its key.
    #[app::allow(app = "*")]
    pub fn start_ask_role_twice(
        &mut self,
        app: String,
        account: String,
        key: String,
        viewed: bool,
    ) -> app::Result<String> {
        env::start_action(
            "askRoleTwice",
            &AskArgs {
                app: &app,
                account: &account,
                key: &key,
                viewed,
            },
        )
    }

    /// An action: asks app `app`'s `roleOf` synchronously until it answers, then once again, and
    /// writes the role it saw `account` hold that last time under `key`. With `viewed` it asks
    /// that last time through `roleSeen`, of its own app and of `app`: `<role>,<role>`.
    #[app::action(wall_secs = 120)]
    #[app::allow(app = "*")]
    pub fn ask_role_twice(
        ctx: &mut ActionCtx,
        app: String,
        account: String,
        key: String,
        viewed: bool,
    ) -> app::Result<()> {
        let ask = AccountArg { account: &account };
        // Each question without an answer took the node's whole wait for one.
        while app::block_on(env::xcall_call::<String, _>(&app, "roleOf", &ask)).is_err() {}
        let role: String = if viewed {
            let own: String = ctx.view("roleSeen", &ask)?;
            let theirs: String = app::block_on(env::xcall_view(&app, "roleSeen", &ask))?;
            format!("{own},{theirs}")
        } else {
            app::block_on(env::xcall_call(&app, "roleOf", &ask))?
        };
        ctx.call::<(), _>(
            "applyEnrichment",
            &SetArgs {
                key: &key,
                value: &role,
            },
        )?;
        Ok(())
    }

    /// The value `enrich` sends for `key`. Only the app's own actions read it
    /// (`allow(action)`); `allow(app = "*")` leaves that the only check another app fails.
    #[app::view]
    #[app::allow(action)]
    #[app::allow(app = "*")]
    pub fn enrich_source(&self, key: String) -> app::Result<Option<String>> {
        self.get(key)
    }

    /// Only the app's own actions write here (`allow(action)`), whoever started them.
    #[app::allow(action)]
    #[app::allow(app = "*")]
    pub fn apply_enrichment(&mut self, key: String, value: String) -> app::Result<()> {
        self.enrichments.insert(&key, &value)?;
        Ok(())
    }

    /// What `enrich` wrote for `key`.
    #[app::view]
    pub fn enrichment(&self, key: String) -> app::Result<Option<String>> {
        Ok(self.enrichments.get(&key)?)
    }

    /// The platform's report of an action that failed for good, as its starter (another app,
    /// for one a delivery started), recorded with who that was.
    #[app::allow(app = "*")]
    pub fn on_action_failed(
        &mut self,
        action_id: String,
        method: String,
        reason: String,
    ) -> app::Result<()> {
        self.action_failures
            .insert(&method, &format!("{action_id}|{reason}|{}", who()))?;
        Ok(())
    }

    /// What `onActionFailed` was told, by method.
    #[app::view]
    pub fn action_failures(&self) -> app::Result<std::collections::BTreeMap<String, String>> {
        let page = self
            .action_failures
            .page(FindOpts::default().limit(LIST_LIMIT))?;
        Ok(page.items.into_iter().collect())
    }

    /// Writes note `id`.
    pub fn note(&mut self, id: String, title: String, body: String) -> app::Result<()> {
        self.notes.upsert(Note { id, title, body })?;
        Ok(())
    }

    /// The value of `key`, or `null`. Watches of it run at most every 250 ms.
    #[app::view(subscribable(interval = "250ms"))]
    pub fn get(&self, key: String) -> app::Result<Option<String>> {
        Ok(self.entries.get(&key)?.map(|e| e.value))
    }

    /// The value of `key`; `NotFound` when absent.
    #[app::view]
    pub fn get_result(&self, key: String) -> app::Result<String> {
        match self.entries.get(&key)? {
            Some(e) => Ok(e.value),
            None => Err(Error::NotFound { key }.into()),
        }
    }

    /// Every entry (up to 1000).
    #[app::view(subscribable)]
    pub fn entries(&self) -> app::Result<std::collections::BTreeMap<String, String>> {
        let page = self.entries.scan(FindOpts::default().limit(LIST_LIMIT))?;
        Ok(page.items.into_iter().map(|e| (e.key, e.value)).collect())
    }

    /// How many of the keys `p0` .. `p<n-1>` are set: `n` point reads, so a watch past the
    /// node's read-set cap is refused.
    #[app::view(subscribable)]
    pub fn probe(&self, n: u32) -> app::Result<u32> {
        let mut found = 0;
        for i in 0..n {
            if self.entries.get(&format!("p{i}"))?.is_some() {
                found += 1;
            }
        }
        Ok(found)
    }

    /// The caller's role in the app's org (`env::org_role`), or `null`: a view that reads
    /// the directory, which a system change (a promotion, a removal) changes.
    #[app::view(subscribable)]
    pub fn my_role(&self) -> app::Result<Option<String>> {
        Ok(caller_role())
    }

    /// How many keys there are.
    #[app::view]
    pub fn len(&self) -> app::Result<u32> {
        Ok(u32::try_from(self.size.get()?).unwrap_or(u32::MAX))
    }

    /// Removes `key`; returns the value it had.
    pub fn remove(&mut self, key: String) -> app::Result<Option<String>> {
        let Some(old) = self.entries.get(&key)? else {
            return Ok(None);
        };
        self.entries.remove(&key)?;
        self.size.add(-1)?;
        env::emit(Event::Removed { key }, Audience::All)?;
        Ok(Some(old.value))
    }

    /// Removes every entry. Needs a fresh passkey confirmation.
    #[app::confirm]
    pub fn clear(&mut self) -> app::Result<()> {
        self.remove_all()
    }

    /// The same as `clear`, under the brief's name.
    #[app::confirm]
    pub fn wipe(&mut self) -> app::Result<()> {
        self.remove_all()
    }

    fn upsert(&mut self, key: &str, value: &str) -> app::Result<Event> {
        let fresh = !self.entries.contains(key)?;
        self.entries.upsert(Entry {
            key: key.to_owned(),
            value: value.to_owned(),
        })?;
        if fresh {
            self.size.add(1)?;
            Ok(Event::Inserted {
                key: key.to_owned(),
                value: value.to_owned(),
            })
        } else {
            Ok(Event::Updated {
                key: key.to_owned(),
                value: value.to_owned(),
            })
        }
    }

    fn fault(&self, name: &str) -> app::Result<u64> {
        Ok(self
            .beat_faults
            .get(&name.to_owned())?
            .and_then(|v| v.parse().ok())
            .unwrap_or(0))
    }

    fn remove_all(&mut self) -> app::Result<()> {
        loop {
            let page = self.entries.scan(FindOpts::default().limit(LIST_LIMIT))?;
            if page.items.is_empty() {
                break;
            }
            for e in page.items {
                self.entries.remove(&e.key)?;
                self.size.add(-1)?;
            }
        }
        env::emit(Event::Cleared, Audience::All)?;
        Ok(())
    }
}

/// Emits `Told { text }` to the audience `to` names (see `tell`).
fn tell_to(to: &str, text: String) -> app::Result<()> {
    let audience = match to.split_once(':') {
        Some(("team", team)) => Audience::Team(team.to_owned()),
        Some(("accounts", list)) => {
            Audience::Accounts(list.split(',').map(str::to_owned).collect())
        }
        Some(("visitors", list)) => {
            Audience::Visitors(list.split(',').map(str::to_owned).collect())
        }
        _ => match to {
            "caller" => Audience::Caller,
            "org" => Audience::Org,
            "admins" => Audience::OrgAdmins,
            _ => Audience::All,
        },
    };
    env::emit(Event::Told { text }, audience)?;
    Ok(())
}
