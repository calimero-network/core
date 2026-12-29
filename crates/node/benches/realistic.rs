//! Deterministic app records for the storage benches: CBOR maps with the field names, ids,
//! timestamps, enums, numbers and English text a kind of app stores, at the value sizes the
//! pricing model assumes. English comes from a word model trained on a public-domain excerpt
//! (`english.txt`: Pride and Prejudice, https://www.gutenberg.org/ebooks/1342); sampling
//! whole sentences instead would repeat each of its few hundred sentences thousands of times
//! and flatter compression.

use std::collections::HashMap;
use std::sync::OnceLock;

use calimero_cbor::Value;

/// The app kinds a bench can store, in the order the pricing model lists them.
pub const APPS: [&str; 8] = [
    "crm", "chat", "wiki", "issues", "booking", "iot", "docs", "agent",
];

const CORPUS: &str = include_str!("english.txt");
const EMBEDDING_DIMS: usize = 768; // a common sentence-embedding size
const FIRST: [&str; 12] = [
    "Ada", "Ben", "Chen", "Dara", "Eli", "Fatima", "Goran", "Hana", "Ivan", "Jun", "Kofi", "Lena",
];
const LAST: [&str; 10] = [
    "Silva", "Novak", "Okafor", "Tanaka", "Weber", "Rossi", "Khan", "Moreau", "Ito", "Berg",
];
const COMPANY: [&str; 8] = [
    "Acme", "Globex", "Initech", "Umbrella", "Hooli", "Stark", "Wayne", "Soylent",
];
const STAGES: [&str; 5] = ["lead", "qualified", "proposal", "won", "lost"];
const STATUSES: [&str; 4] = ["open", "in_progress", "review", "closed"];
const PRIORITIES: [&str; 4] = ["low", "medium", "high", "urgent"];
const LABELS: [&str; 6] = ["bug", "feature", "docs", "infra", "design", "support"];
const MIMES: [&str; 3] = ["application/pdf", "image/png", "text/plain"];
const KINDS: [&str; 3] = ["fact", "preference", "episode"];
const TS_BASE: u64 = 1_760_000_000_000; // ms since the epoch

/// splitmix64: small, seedable and the same on every platform.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.below(hi - lo + 1)
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// The corpus as a word chain: each word's followers, and the words sentences start with.
struct Words {
    all: Vec<&'static str>,
    next: HashMap<&'static str, Vec<&'static str>>,
    starts: Vec<&'static str>,
}

fn words() -> &'static Words {
    static WORDS: OnceLock<Words> = OnceLock::new();
    WORDS.get_or_init(|| {
        let all: Vec<&str> = CORPUS.split_whitespace().collect();
        let mut next: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut starts = vec![all[0]];
        for w in all.windows(2) {
            next.entry(w[0]).or_default().push(w[1]);
            if w[0].ends_with(['.', '?', '!']) {
                starts.push(w[1]);
            }
        }
        Words { all, next, starts }
    })
}

/// Generates the records of one app kind, the same sequence for the same seed.
pub struct Records {
    app: &'static str,
    rng: Rng,
}

fn text(s: impl Into<String>) -> Value {
    Value::Text(s.into())
}

fn num(n: u64) -> Value {
    Value::Integer(i128::from(n))
}

fn map(fields: Vec<(&str, Value)>) -> Value {
    Value::Map(fields.into_iter().map(|(k, v)| (text(k), v)).collect())
}

impl Records {
    #[must_use]
    pub fn new(app: &str, seed: u64) -> Self {
        let app = *APPS.iter().find(|a| **a == app).expect("a known app kind");
        Self {
            app,
            rng: Rng(seed),
        }
    }

    /// About `len` bytes of English, cut at a word.
    fn text(&mut self, len: usize) -> String {
        let mut out = String::with_capacity(len + 16);
        let model = words();
        let mut word = self.rng.pick(&model.starts);
        while out.len() < len {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(word);
            word = match model.next.get(word) {
                Some(next) => next[self.rng.below(next.len())],
                None => model.all[self.rng.below(model.all.len())],
            };
        }
        out
    }

    fn sentence(&mut self, lo: usize, hi: usize) -> String {
        let len = self.rng.range(lo, hi);
        self.text(len)
    }

    fn id(&mut self) -> String {
        let (a, b) = (self.rng.next(), self.rng.next());
        format!(
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            a >> 32,
            a & 0xffff,
            (a >> 16) & 0xffff,
            b >> 48,
            b & 0xffff_ffff_ffff
        )
    }

    fn name(&mut self) -> String {
        let (f, l) = (self.rng.pick(&FIRST), self.rng.pick(&LAST));
        format!("{f} {l}")
    }

    fn at(&mut self, i: u64) -> u64 {
        TS_BASE + i * 4_000 + self.rng.below(4_000) as u64
    }

    /// Record `i`: its id and the value a row of the app's table holds.
    pub fn value(&mut self, i: u64) -> (String, Value) {
        let id = self.id();
        let at = self.at(i);
        let value = match self.app {
            "crm" => {
                let (name, company) = (self.name(), self.rng.pick(&COMPANY));
                let email = format!(
                    "{}@{}.example",
                    name.to_lowercase().replace(' ', "."),
                    company.to_lowercase()
                );
                let owner = self.id();
                let phone = format!("+1-555-{:04}", self.rng.below(10_000));
                let notes = self.sentence(150, 450);
                map(vec![
                    ("id", text(&id)),
                    ("name", text(name)),
                    ("email", text(email)),
                    ("company", text(company)),
                    ("phone", text(phone)),
                    ("stage", text(self.rng.pick(&STAGES))),
                    ("owner", text(owner)),
                    ("dealValue", num(self.rng.below(200_000) as u64)),
                    ("createdAt", num(at)),
                    ("updatedAt", num(at + self.rng.below(900_000) as u64)),
                    ("notes", text(notes)),
                ])
            }
            "chat" => {
                let (author, channel) = (self.id(), format!("c-{:04}", self.rng.below(500)));
                let body = self.sentence(15, 100);
                map(vec![
                    ("id", text(&id)),
                    ("channel", text(channel)),
                    ("author", text(author)),
                    ("sentAt", num(at)),
                    ("text", text(body)),
                    ("edited", Value::Bool(self.rng.below(10) == 0)),
                    ("reactions", Value::Array(vec![])),
                ])
            }
            "wiki" => {
                let (author, title) = (self.id(), self.sentence(20, 50));
                let body = self.sentence(3_800, 5_800);
                map(vec![
                    ("id", text(&id)),
                    (
                        "slug",
                        text(title.to_lowercase().replace([' ', ',', '.'], "-")),
                    ),
                    ("title", text(title)),
                    ("author", text(author)),
                    ("revision", num(self.rng.below(60) as u64)),
                    ("updatedAt", num(at)),
                    ("body", text(body)),
                ])
            }
            "issues" => {
                let (title, assignee) = (self.sentence(30, 90), self.id());
                let body = self.sentence(500, 900);
                map(vec![
                    ("id", text(&id)),
                    ("title", text(title)),
                    ("description", text(body)),
                    ("status", text(self.rng.pick(&STATUSES))),
                    ("priority", text(self.rng.pick(&PRIORITIES))),
                    ("assignee", text(assignee)),
                    (
                        "labels",
                        Value::Array(vec![
                            text(self.rng.pick(&LABELS)),
                            text(self.rng.pick(&LABELS)),
                        ]),
                    ),
                    ("comments", num(self.rng.below(12) as u64)),
                    ("createdAt", num(at)),
                    ("updatedAt", num(at + self.rng.below(9_000_000) as u64)),
                ])
            }
            "booking" => {
                let (user, resource) = (self.id(), format!("room-{:03}", self.rng.below(200)));
                let note = self.sentence(5, 25);
                map(vec![
                    ("id", text(&id)),
                    ("resource", text(resource)),
                    ("user", text(user)),
                    ("start", num(at)),
                    ("end", num(at + 3_600_000 * (1 + self.rng.below(3) as u64))),
                    ("party", num(1 + self.rng.below(8) as u64)),
                    (
                        "status",
                        text(self.rng.pick(&["held", "confirmed", "cancelled"])),
                    ),
                    ("note", text(note)),
                ])
            }
            "iot" => map(vec![
                ("device", text(format!("dev-{:05}", self.rng.below(5_000)))),
                ("ts", num(at)),
                (
                    "temp",
                    Value::Float((15.0 + self.rng.unit() * 15.0 * 100.0).round() / 100.0),
                ),
                (
                    "humidity",
                    Value::Float((30.0 + self.rng.unit() * 40.0 * 10.0).round() / 10.0),
                ),
                ("battery", num(20 + self.rng.below(80) as u64)),
                ("rssi", Value::Integer(-(40 + self.rng.below(60) as i128))),
            ]),
            "docs" => {
                let (owner, hash) = (
                    self.id(),
                    format!("{:016x}{:016x}", self.rng.next(), self.rng.next()),
                );
                let body = self.sentence(2_000, 2_600);
                map(vec![
                    ("id", text(&id)),
                    ("owner", text(owner)),
                    (
                        "filename",
                        text(format!("scan-{:05}.pdf", self.rng.below(100_000))),
                    ),
                    ("mime", text(self.rng.pick(&MIMES))),
                    ("sha256", text(hash)),
                    ("pages", num(1 + self.rng.below(30) as u64)),
                    ("status", text("processed")),
                    ("uploadedAt", num(at)),
                    ("text", text(body)),
                ])
            }
            _ => {
                let agent = self.id();
                let memory = self.sentence(1_800, 3_600);
                let embedding = (0..EMBEDDING_DIMS)
                    .map(|_| Value::Float(f64::from(((self.rng.unit() - 0.5) * 0.2) as f32)))
                    .collect();
                map(vec![
                    ("id", text(&id)),
                    ("agent", text(agent)),
                    ("kind", text(self.rng.pick(&KINDS))),
                    ("createdAt", num(at)),
                    (
                        "importance",
                        Value::Float(f64::from(self.rng.unit() as f32)),
                    ),
                    ("text", text(memory)),
                    ("embedding", Value::Array(embedding)),
                ])
            }
        };
        (id, value)
    }

    /// Record `i` as the node stores it: the table's name then the row's id, and CBOR.
    ///
    /// # Panics
    /// Never in practice: the values hold no NaN.
    #[must_use]
    pub fn record(&mut self, i: u64) -> (Vec<u8>, Vec<u8>) {
        let (id, value) = self.value(i);
        let mut key = format!("{}\u{0}", self.app).into_bytes();
        key.extend_from_slice(id.as_bytes());
        (key, calimero_cbor::to_vec(&value).expect("no NaN"))
    }

    /// Record `i` as JSON text, for an app that takes its row as a string argument.
    #[must_use]
    pub fn json(&mut self, i: u64) -> String {
        serde_json::to_string(&to_json(&self.value(i).1)).expect("JSON")
    }
}

/// `value` as JSON, a float in the shortest decimal of its `f32`, as an embedding is written.
fn to_json(value: &Value) -> serde_json::Value {
    use serde_json::Value as J;
    match value {
        Value::Integer(n) => J::from(i64::try_from(*n).expect("fits")),
        Value::Float(f) => J::from((*f as f32).to_string().parse::<f64>().expect("a float")),
        Value::Text(t) => J::from(t.as_str()),
        Value::Bool(b) => J::from(*b),
        Value::Array(a) => J::Array(a.iter().map(to_json).collect()),
        Value::Map(m) => J::Object(
            m.iter()
                .map(|(k, v)| (k.as_text().expect("text key").to_owned(), to_json(v)))
                .collect(),
        ),
        _ => J::Null,
    }
}
