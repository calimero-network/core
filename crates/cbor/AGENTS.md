# calimero-cbor - the one CBOR codec

What apps store their values in. The SDK writes it inside every app (`calimero-sdk`'s
`encoding::value`); the host (`calimero-app-host`: `storage.add`, blob references) and the node's log (`to_vec_in_order`) read or write it. No other
CBOR library takes part (WebAuthn's attestation objects, an outside format, are
`calimero-identity`'s own).

```text
   app guest (WASM)                      node (host)
 ┌────────────────────┐          ┌──────────────────────────────┐
 │ calimero-sdk       │  bytes   │ calimero-app-host            │
 │   to_vec(&value) ──┼────────▶ │   storage.add, blob refs     │──▶ Value, tagged_bytes
 │   from_slice(..)  ◀┼──────────│                              │
 └────────────────────┘  stored  │ calimero-log, node (entries) │──▶ to_vec_in_order
                         rows    └──────────────────────────────┘
```

Spec: [Costs and limits](https://calimero-network.github.io/core/build/collections/#costs-and-limits).

## The API

| Item | What it does |
|---|---|
| `to_vec(&v)` | Deterministic CBOR: one value, one encoding. For anything stored or hashed. |
| `to_vec_in_order(&v)` | The same CBOR with maps in the value's own order. Faster; only for bytes written once and kept as written (log entries), never for a row or a hash. |
| `from_slice::<T>(&b)` | The first item of `b` as a `T`. |
| `tagged_bytes::<N>(&b, tag)` | The `N`-byte strings directly under `tag` in the first item of `b`, read without keeping the item (the blob scan). It refuses exactly what `from_slice::<Value>` refuses. |
| `Value` | Any item, for code that does not know the type (`storage.add`). |
| `Tagged<T, TAG>` | `T` under a required tag (the SDK's `BlobRef` is tag `0xCA1B`). |
| `fits_integer(n)` | Whether `n` needs no big-number tag: -2^64 to 2^64 - 1, what `storage.add` keeps. |
| `MAX_DEPTH`, `Error` | Nesting limit (256) and why a value was not encoded or decoded. |

## Rules that must hold

- **The bytes never change.** `to_vec` writes RFC 8949 core deterministic CBOR: shortest
  integers, lengths and floats (half, single, double: the shortest that holds the value
  exactly), definite lengths, map entries sorted by their encoded keys, NaN refused. These are
  the bytes the SDK wrote through ciborium before this crate. A content hash is an address
  (`Frozen`), replicas compare state digests over the rows, and the TypeScript SDK produces the
  same bytes, so any change to them is a change to stored data.
  `tests/identity/encode.rs` holds the encoder to that earlier encoder, rebuilt from ciborium
  (`tests/harness/reference.rs`), on 50,000 random items, 5,000 typed values and a `HashMap`
  in two orders.
- **It reads what was stored as ciborium read it.** `from_slice` reads the first item and not
  the bytes after it; a typed field skips the tags before its item; a byte string reads as a
  sequence of `u8` and an array as bytes; `null` and `undefined` are `None`; integers past 64
  bits are tag 2 or 3 over at most 16 bytes (`tests/identity/decode.rs`:
  `what_ciborium_read_reads_the_same`, and
  `corrupted_input_reads_as_ciborium_reads_it_or_not_at_all` on 20,000 damaged items).
- **Input is untrusted.** A guest writes every stored value, so the decoder checks each length
  against what is left before it takes or allocates anything (a sequence's size hint is capped
  at the input), and nesting stops at `MAX_DEPTH` (256) with `Error::TooDeep`
  (`malformed_input_is_refused_not_trusted`).

## How a value becomes bytes

Every item is a head byte (3-bit major type, 5-bit additional value) and, when the argument
does not fit in 5 bits, 1, 2, 4 or 8 bytes of it (`src/wire.rs`). Serde drives the encoder;
each `serialize_*` call writes its head straight into one output buffer.

```text
#[derive(Serialize)] struct S { ok: bool, id: u64 }      S { ok: true, id: 7 }

serialize_struct(len 2) ──▶ Map (Order::Sorted: hold each entry encoded)
  field "ok" = true     ──▶ key 62 6f 6b      value f5
  field "id" = 7        ──▶ key 62 69 64      value 07
end                     ──▶ sort by key bytes, then write the map head and the entries

  a2  62 69 64 07  62 6f 6b f5
  │   └─ "id": 7 ┘ └─"ok": true┘
  └─ map of 2
```

Keys sort by their encoded bytes, so a shorter key comes first whatever its letters
(`"z"` = `61 7a` before `"aa"` = `62 61 61`). With `Order::AsGiven` and a known length the
map head and entries are written in place, unsorted, which is why `to_vec_in_order` is faster.

How serde's data model lands in CBOR:

| serde | CBOR |
|---|---|
| integers | major 0 or 1 in the shortest head; past 64 bits, tag 2 or 3 over the big-endian bytes |
| `f32`, `f64` | the shortest of half, single, double that holds it exactly; NaN is `Error::Nan` |
| `str`, `char` / bytes | text string / byte string |
| `None`, `()`, unit struct | `null` |
| seq, tuple, tuple struct | array (an unknown length is held until it ends, then counted) |
| map, struct | map, a struct's keys being its field names |
| unit variant | its name, as text |
| newtype, tuple, struct variant | `{ name: content }`, a one-entry map |

## How bytes become a value

```text
bytes ──Decoder::head()──▶ Head ──deserialize_*──▶ visitor
                            │
                            ├─ Array, Map   ─▶ Items          (SeqAccess, MapAccess)
                            ├─ Rust enum    ─▶ VariantAccess  ("name" or { "name": content })
                            └─ Tag          ─▶ TagAccess ─▶ TagItems (number, then item)
```

A typed `deserialize_*` (a `u64`, a `String`, a struct) skips any tags before its item, as
ciborium did; `deserialize_any` (what `Value` reads by) keeps them. Strings and bytes borrow
from the input unless they arrive in indefinite chunks.

## Tags across serde

Serde has no tags, so a tag travels as a serde enum, ciborium's convention (`src/tag.rs`):

```text
enum "@@TAG@@" {
    "@@TAGGED@@"(tag_number, item)   // the encoder writes a tag head, then the item
    "@@UNTAGGED@@"(item)             // the decoder's answer when no tag came
}
```

`Value::Tag` and `Tagged<T, TAG>` both go through `tag::serialize_tag` and `tag::read_tag`;
`Tagged` refuses another tag number, or none.

## Layout

```text
src/
  lib.rs           the API: to_vec, to_vec_in_order, from_slice, fits_integer, MAX_DEPTH
  error.rs         Error
  wire.rs          the CBOR vocabulary both halves share: major types, simple bytes, big numbers
  ser.rs           the encoder: Serializer, heads, integers, floats, strings
  ser/compound.rs    arrays, maps and structs (held and sorted), tuple variants, tags
  de.rs            the decoder: heads, strings, integers, the Deserializer
  de/access.rs       serde access types: Items, VariantAccess, TagAccess, TagItems
  scan.rs          tagged_bytes
  value.rs         Value
  tag.rs           Tagged, and the tag enum Value and Tagged share
  float.rs         half precision by hand (no crate in every app for it)
  float/tests.rs     every one of the 65,536 halves round-trips
tests/
  harness/reference.rs   ciborium's canonical encoder: what the bytes are held to
  identity/main.rs       the identity suite's root
  identity/fixtures.rs   seeded random items and an app-shaped `Post`
  identity/encode.rs     same bytes as the reference; map order; NaN; in-order bytes
  identity/decode.rs     reads as ciborium read; malformed and corrupted input
  identity/tagged.rs     a required tag
benches/codec.rs   encode and decode time against the ciborium path it replaced
```

## Changing this crate

- A change to `to_vec`'s bytes is a change to every stored row and content address. The
  identity suite must stay green as it is; a test edited to pass is a format change, and needs
  the migration path in [Compatibility](https://calimero-network.github.io/core/operate/compatibility/).
- A new way to read old bytes gets a case in `tests/identity/decode.rs` that ciborium reads the
  same way.
- Keep the decoder's checks ahead of its allocations: a length is checked against
  `Decoder::left` before it is taken, a size hint is capped by `Items::capped`.
- Run the bench before and after a change to a hot path; its first two columns (ciborium)
  give the run's noise.

## Commands

```bash
cargo test -p calimero-cbor
cargo clippy -p calimero-cbor --all-targets -- -D warnings
cargo bench -p calimero-cbor --bench codec   # against the ciborium path it replaced
```
