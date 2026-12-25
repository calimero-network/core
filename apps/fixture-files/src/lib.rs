//! The cluster tests' files fixture: writes deterministic files, keeps them by `BlobRef` and
//! reads them back and answers views with streams of them. Method names and arguments are the ABI's camelCase ones; the content of
//! `putFile(len, seed)` is [`stream`], which the tests recompute.

use std::io::{Read, Write};

use calimero_sdk::blob::BlobRef;
use calimero_sdk::prelude::*;
use sha2::{Digest, Sha256};

/// One write call's size: the file reaches the host in pieces, as a real app's would.
const WRITE_PIECE: usize = 64 * 1024;

#[derive(serde::Serialize, AbiType)]
pub struct PutOut {
    pub id: String,
    pub sha256: String,
}

#[derive(serde::Serialize, AbiType)]
pub struct BodyOwner {
    pub caller: String,
}

#[derive(serde::Serialize, serde::Deserialize, AbiType)]
pub struct ReadOut {
    /// The size in bytes, as a decimal string.
    pub size: String,
    pub sha256: String,
}

#[derive(serde::Serialize, AbiType)]
pub struct CountedRead {
    pub puts: String,
    pub size: String,
}

#[derive(serde::Serialize, AbiType)]
pub struct InfoOut {
    pub size: String,
    pub sha256: String,
    pub mime: String,
}

/// One part of `streamParts`: a kept file and, with both ends, the byte range `start..end` of it.
#[derive(serde::Deserialize, AbiType)]
pub struct PartArg {
    pub id: BlobRef,
    #[serde(default, with = "calimero_sdk::json::opt_u64_str")]
    pub start: Option<u64>,
    #[serde(default, with = "calimero_sdk::json::opt_u64_str")]
    pub end: Option<u64>,
}

#[app::state(version = 1)]
pub struct Files {
    puts: Counter,
    /// The files kept, by id: a reference in state is what retains one.
    kept: UnorderedMap<String, BlobRef>,
    /// Padding that pushes an entry past the log's size cap.
    pad: UnorderedMap<String, String>,
    /// What the `readNoted` action read, under `last`: the digest of the file.
    noted: UnorderedMap<String, String>,
}

/// `{ id }`, as an action passes it on.
#[derive(serde::Serialize)]
struct IdArg<'a> {
    id: &'a BlobRef,
}

/// `{ id, method }`, as `startReadNoted` starts the action.
#[derive(serde::Serialize)]
struct ReadNotedArgs<'a> {
    id: &'a BlobRef,
    method: &'a str,
}

/// `{ sha256 }`, as an action passes it on.
#[derive(serde::Serialize)]
struct NoteArg<'a> {
    sha256: &'a str,
}

#[app::error]
pub enum Error {
    Failed,
    Leaked { sha256: String },
}

/// The `len` bytes of `seed`'s stream: splitmix64 words, little endian.
fn stream(len: u64, seed: u64) -> impl Iterator<Item = Vec<u8>> {
    let mut state = seed;
    let mut left = len;
    std::iter::from_fn(move || {
        if left == 0 {
            return None;
        }
        let piece = left.min(WRITE_PIECE as u64) as usize;
        let mut bytes = Vec::with_capacity(piece + 8);
        while bytes.len() < piece {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            bytes.extend_from_slice(&(z ^ (z >> 31)).to_le_bytes());
        }
        bytes.truncate(piece);
        left -= piece as u64;
        Some(bytes)
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn read_all(id: &BlobRef) -> app::Result<ReadOut> {
    read_reader(calimero_sdk::files::open(id)?)
}

fn read_rounds(id: &BlobRef, max: u64, rounds: u64) -> app::Result<u64> {
    let mut reader = calimero_sdk::files::open(id)?;
    let mut buf = vec![0u8; usize::try_from(max).unwrap_or(usize::MAX)];
    let mut total = 0u64;
    for _ in 0..rounds {
        total += reader.read(&mut buf)? as u64;
    }
    Ok(total)
}

fn read_reader(mut reader: calimero_sdk::files::Reader) -> app::Result<ReadOut> {
    let mut hash = Sha256::new();
    let mut size = 0u64;
    let mut buf = vec![0u8; WRITE_PIECE];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        size += n as u64;
    }
    Ok(ReadOut {
        size: size.to_string(),
        sha256: hex(&hash.finalize()),
    })
}

fn write_file(len: u64, seed: u64) -> app::Result<(PutOut, BlobRef)> {
    let mut hash = Sha256::new();
    let mut writer = calimero_sdk::files::create()?;
    for piece in stream(len, seed) {
        hash.update(&piece);
        writer.write_all(&piece)?;
    }
    let id = writer.finish()?;
    let out = PutOut {
        id: id.to_string(),
        sha256: hex(&hash.finalize()),
    };
    Ok((out, id))
}

#[app::logic]
impl Files {
    #[app::init]
    pub fn init() -> app::Result<Self> {
        Ok(Self::load())
    }

    /// Writes `len` bytes of `seed`'s stream as a file, in 64 KiB writes, and keeps it.
    pub fn put_file(&mut self, len: u64, seed: u64) -> app::Result<PutOut> {
        self.puts.add(1)?;
        let (out, id) = write_file(len, seed)?;
        self.kept.insert(&out.id, &id)?;
        Ok(out)
    }

    /// [`Self::put_file`] without the SHA-256, which a file past one body's size costs too much
    /// fuel to hash in the guest: the caller hashes the stream itself.
    pub fn put_big(&mut self, len: u64, seed: u64) -> app::Result<PutOut> {
        self.puts.add(1)?;
        let mut writer = calimero_sdk::files::create()?;
        for piece in stream(len, seed) {
            writer.write_all(&piece)?;
        }
        let id = writer.finish()?;
        self.kept.insert(&id.to_string(), &id)?;
        Ok(PutOut {
            id: id.to_string(),
            sha256: String::new(),
        })
    }

    /// Makes one file of the kept files `ids`, in this order, forgets them and keeps it.
    pub fn join_files(&mut self, ids: Vec<String>) -> app::Result<String> {
        let parts: Vec<BlobRef> = (ids.iter())
            .map(|id| BlobRef::parse(id).ok_or(Error::Failed))
            .collect::<Result<_, _>>()?;
        let joined = calimero_sdk::files::join(&parts)?;
        for id in &ids {
            let _gone = self.kept.remove(id)?;
        }
        self.kept.insert(&joined.to_string(), &joined)?;
        Ok(joined.to_string())
    }

    /// Writes `len` bytes of `seed`'s stream as a file of `content_type` and keeps it.
    pub fn put_typed(&mut self, content_type: String, len: u64, seed: u64) -> app::Result<PutOut> {
        self.puts.add(1)?;
        let mut hash = Sha256::new();
        let mut writer = calimero_sdk::files::create_typed(&content_type)?;
        for piece in stream(len, seed) {
            hash.update(&piece);
            writer.write_all(&piece)?;
        }
        let id = writer.finish()?;
        self.kept.insert(&id.to_string(), &id)?;
        Ok(PutOut {
            id: id.to_string(),
            sha256: hex(&hash.finalize()),
        })
    }

    /// Keeps the byte body of the call and answers its id; none when the call carried no body.
    #[app::accepts_body]
    pub fn put_body(&mut self) -> app::Result<Option<String>> {
        self.puts.add(1)?;
        let Some(id) = calimero_sdk::files::body() else {
            return Ok(None);
        };
        self.kept.insert(&id.to_string(), &id)?;
        Ok(Some(id.to_string()))
    }

    /// Answers the id of the byte body and keeps nothing: nothing retains it.
    #[app::accepts_body]
    pub fn drop_body(&mut self) -> app::Result<Option<String>> {
        self.puts.add(1)?;
        Ok(calimero_sdk::files::body().map(|id| id.to_string()))
    }

    /// A body of at most 1 KiB a public link's visitor may send, kept; answers its id and the
    /// visitor's key.
    #[app::public]
    #[app::accepts_body(visitors, max = "1KiB")]
    pub fn visitor_body(&mut self) -> app::Result<Option<String>> {
        self.puts.add(1)?;
        let Some(id) = calimero_sdk::files::body() else {
            return Ok(None);
        };
        self.kept.insert(&id.to_string(), &id)?;
        let key = match calimero_sdk::env::caller() {
            calimero_sdk::env::Caller::Visitor { key, .. } => key,
            _ => String::new(),
        };
        Ok(Some(format!("{id} {key}")))
    }

    /// A public body method that takes no visitor's body: only an account's or an API key's.
    #[app::public]
    #[app::accepts_body]
    pub fn public_body(&mut self) -> app::Result<Option<String>> {
        self.puts.add(1)?;
        Ok(calimero_sdk::files::body().map(|id| id.to_string()))
    }

    /// Reads the byte body, then fails: the body must not outlive the call.
    #[app::accepts_body]
    pub fn fail_body(&mut self) -> app::Result<()> {
        self.puts.add(1)?;
        let _body = calimero_sdk::files::body();
        app::bail!(Error::Failed)
    }

    /// Keeps the body and answers the call's caller.
    #[app::accepts_body]
    pub fn body_owner(&mut self) -> app::Result<BodyOwner> {
        self.puts.add(1)?;
        let id = calimero_sdk::files::body().ok_or(Error::Failed)?;
        self.kept.insert(&id.to_string(), &id)?;
        let caller = match calimero_sdk::env::caller() {
            calimero_sdk::env::Caller::Account(account) => account,
            _ => String::new(),
        };
        Ok(BodyOwner { caller })
    }

    /// Sends the kept refs `ids` to `method` of app `app` with an xcall.
    pub fn send_bytes(
        &mut self,
        app: String,
        method: String,
        ids: Vec<BlobRef>,
    ) -> app::Result<()> {
        self.puts.add(1)?;
        let none = std::collections::BTreeMap::<String, String>::new();
        calimero_sdk::env::xcall_with_bytes(&app, &method, &none, &ids)?;
        Ok(())
    }

    /// Keeps the refs another app sent and answers how many.
    #[app::allow(app = "*")]
    #[app::accepts_body]
    pub fn take_bytes(&mut self) -> app::Result<u64> {
        self.puts.add(1)?;
        let refs = calimero_sdk::files::received();
        for id in &refs {
            self.kept.insert(&id.to_string(), id)?;
        }
        Ok(refs.len() as u64)
    }

    /// Reads the refs another app sent and keeps none: they stay unreferenced.
    #[app::allow(app = "*")]
    #[app::accepts_body]
    pub fn drop_bytes(&mut self) -> app::Result<u64> {
        self.puts.add(1)?;
        Ok(calimero_sdk::files::received().len() as u64)
    }

    /// Keeps a file the app holds, so state refers to it.
    pub fn keep_file(&mut self, id: BlobRef) -> app::Result<()> {
        self.puts.add(1)?;
        self.kept.insert(&id.to_string(), &id)?;
        Ok(())
    }

    /// Reads the refs another app sent, then fails: the receiver must hold nothing.
    #[app::allow(app = "*")]
    #[app::accepts_body]
    pub fn take_and_fail(&mut self) -> app::Result<()> {
        self.puts.add(1)?;
        let _refs = calimero_sdk::files::received();
        app::bail!(Error::Failed)
    }

    /// A method that does not take refs: a send of bytes to it is refused.
    #[app::allow(app = "*")]
    pub fn take_plain(&mut self) -> app::Result<()> {
        self.puts.add(1)?;
        Ok(())
    }

    /// Writes a file and keeps no reference to it: nothing retains it.
    pub fn put_unkept(&mut self, len: u64, seed: u64) -> app::Result<PutOut> {
        self.puts.add(1)?;
        Ok(write_file(len, seed)?.0)
    }

    /// Drops the reference to a file; it goes once nothing else refers to it.
    pub fn forget_file(&mut self, id: String) -> app::Result<bool> {
        Ok(self.kept.remove(&id)?.is_some())
    }

    /// Writes the same file twice, then fails: the file must not outlive the call.
    pub fn put_and_fail(&mut self, len: u64) -> app::Result<()> {
        let _put = write_file(len, 1)?;
        let _again = write_file(len, 1)?;
        app::bail!(Error::Failed)
    }

    /// Reads the file back in a view, in 64 KiB reads.
    #[app::view]
    pub fn read_file(&self, id: BlobRef) -> app::Result<ReadOut> {
        read_all(&id)
    }

    /// `readFile`, which a client may watch.
    #[app::view(subscribable)]
    pub fn watch_file(&self, id: BlobRef) -> app::Result<ReadOut> {
        let _clock = env::time_now(); // every entry re-runs a view that reads the clock
        read_all(&id)
    }

    /// `readFile` with the count of puts, which a client may watch: it refreshes with each put,
    /// not with every entry.
    #[app::view(subscribable)]
    pub fn watch_counted(&self, id: BlobRef) -> app::Result<CountedRead> {
        let puts = self.puts.get()?.to_string();
        let read = read_all(&id)?;
        Ok(CountedRead {
            puts,
            size: read.size,
        })
    }

    /// Answers the view with these parts as a stream; what it would return is dropped.
    #[app::view]
    pub fn stream_parts(&self, parts: Vec<PartArg>) -> app::Result<()> {
        let parts: Vec<_> = (parts.into_iter())
            .map(|p| calimero_sdk::files::StreamPart {
                file: p.id,
                range: p.start.zip(p.end).map(|(start, end)| start..end),
            })
            .collect();
        app::stream(&parts)
    }

    /// `readFile`, open to any app: an xcall view of it asks for the bytes.
    #[app::view]
    #[app::allow(app = "*")]
    pub fn app_read_file(&self, id: BlobRef) -> app::Result<ReadOut> {
        read_all(&id)
    }

    /// `streamParts`, open to any app: an xcall view of it asks for a stream.
    #[app::view]
    #[app::allow(app = "*")]
    pub fn app_stream_parts(&self, parts: Vec<PartArg>) -> app::Result<()> {
        self.stream_parts(parts)
    }

    /// `streamParts` for a public link's visitor, who has no account.
    #[app::public]
    #[app::view]
    pub fn public_stream_parts(&self, parts: Vec<PartArg>) -> app::Result<()> {
        self.stream_parts(parts)
    }

    /// `streamParts`, served to anyone at `/apps/{app}/public/publicParts`.
    #[app::view]
    #[app::public_view]
    pub fn public_parts(&self, parts: Vec<PartArg>) -> app::Result<()> {
        self.stream_parts(parts)
    }

    /// `streamParts`, for a visitor through a public link.
    #[app::view]
    #[app::public]
    pub fn link_parts(&self, parts: Vec<PartArg>) -> app::Result<()> {
        self.stream_parts(parts)
    }

    /// A call that needs the caller's step-up confirmation.
    #[app::confirm]
    pub fn confirmed_noop(&mut self) -> app::Result<()> {
        Ok(())
    }

    /// `readFile`, served to anyone: a public view reads bytes as any view does.
    #[app::view]
    #[app::public_view]
    pub fn public_read(&self, id: BlobRef) -> app::Result<ReadOut> {
        read_all(&id)
    }

    /// A plain value, served to anyone.
    #[app::view]
    #[app::public_view]
    pub fn public_echo(&self, text: String) -> app::Result<String> {
        Ok(text)
    }

    /// Never returns: the node's fuel or wall-clock budget stops it, as for any view.
    #[app::view]
    #[app::public_view]
    pub fn public_spin(&self) -> app::Result<()> {
        let mut n: u64 = 0;
        loop {
            n = std::hint::black_box(n.wrapping_add(1));
        }
    }

    /// A view a public link's visitor may call, which is not a public view.
    #[app::view]
    #[app::public]
    pub fn link_only(&self) -> app::Result<String> {
        Ok("link".to_owned())
    }

    /// Reads `rounds` times `max` bytes of the file in a view, answering how many came back.
    #[app::view]
    pub fn read_sum(&self, id: BlobRef, max: u64, rounds: u64) -> app::Result<u64> {
        read_rounds(&id, max, rounds)
    }

    /// Opens the file, reads one byte and closes it, `times` times.
    #[app::view]
    pub fn reopen_sum(&self, id: BlobRef, times: u64) -> app::Result<u64> {
        let mut total = 0;
        for _ in 0..times {
            total += read_rounds(&id, 1, 1)?;
        }
        Ok(total)
    }

    /// `readSum` as a call.
    pub fn touch_sum(&mut self, id: BlobRef, max: u64, rounds: u64) -> app::Result<u64> {
        self.puts.add(1)?;
        read_rounds(&id, max, rounds)
    }

    /// Starts the `readNoted` action for the file `id`, reading it as `method` (`view` or `call`).
    pub fn start_read_noted(&mut self, id: BlobRef, method: String) -> app::Result<String> {
        env::start_action(
            "readNoted",
            &ReadNotedArgs {
                id: &id,
                method: &method,
            },
        )
    }

    /// An action: reads the file through a nested view (`readFile`) or call (`touchFile`) and
    /// writes its digest under `last` through `noteRead`.
    #[app::action]
    pub fn read_noted(ctx: &mut ActionCtx, id: BlobRef, method: String) -> app::Result<()> {
        let read: ReadOut = if method == "call" {
            ctx.call("touchFile", &IdArg { id: &id })?
        } else {
            ctx.view("readFile", &IdArg { id: &id })?
        };
        ctx.call::<(), _>(
            "noteRead",
            &NoteArg {
                sha256: &read.sha256,
            },
        )?;
        Ok(())
    }

    /// Only the app's own actions write here (`allow(action)`).
    #[app::allow(action)]
    pub fn note_read(&mut self, sha256: String) -> app::Result<()> {
        self.noted.insert(&"last".to_owned(), &sha256)?;
        Ok(())
    }

    /// The digest `readNoted` wrote.
    #[app::view]
    pub fn last_noted(&self) -> app::Result<Option<String>> {
        Ok(self.noted.get(&"last".to_owned())?)
    }

    /// `readFile` as a call, which is logged.
    pub fn touch_file(&mut self, id: BlobRef) -> app::Result<ReadOut> {
        self.puts.add(1)?;
        read_all(&id)
    }

    /// Reads the file and fails with the digest of what it read in the error's fields.
    pub fn leak_file(&mut self, id: BlobRef) -> app::Result<()> {
        let read = read_all(&id)?;
        app::bail!(Error::Leaked { sha256: read.sha256 })
    }

    /// `touchFile` for a call that comes with a byte body, which it ignores.
    #[app::accepts_body]
    pub fn touch_file_with_body(&mut self, id: BlobRef) -> app::Result<ReadOut> {
        self.puts.add(1)?;
        read_all(&id)
    }

    /// What `files.info` answers for the id.
    #[app::view]
    pub fn file_info(&self, id: BlobRef) -> app::Result<Option<InfoOut>> {
        Ok(calimero_sdk::files::info(&id).map(|i| InfoOut {
            size: i.size.to_string(),
            sha256: hex(&i.sha256),
            mime: i.content_type,
        }))
    }

    /// The content type the file `id` was made or sent with; empty when it has none.
    #[app::view]
    pub fn type_of(&self, id: BlobRef) -> app::Result<Option<String>> {
        Ok(calimero_sdk::files::info(&id).map(|i| i.content_type))
    }

    /// Writes a file and `pad` bytes of state: past the log's entry cap the entry is replaced.
    pub fn put_padded(&mut self, len: u64, seed: u64, pad: u32) -> app::Result<PutOut> {
        self.pad
            .insert(&"pad".to_owned(), &"x".repeat(pad as usize))?;
        Ok(write_file(len, seed)?.0)
    }

    /// Drops a file's reference and writes `pad` bytes of state.
    pub fn forget_padded(&mut self, id: String, pad: u32) -> app::Result<bool> {
        self.pad
            .insert(&"pad".to_owned(), &"x".repeat(pad as usize))?;
        Ok(self.kept.remove(&id)?.is_some())
    }
}
