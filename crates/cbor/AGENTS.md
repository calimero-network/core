# calimero-cbor - the one CBOR codec

What apps store their values in: the SDK writes it inside every app (`calimero-sdk`'s
`encoding::value`), and the host (`calimero-app-host`: `storage.add`, blob references) and the
search index (`calimero-search`) read it. No other CBOR library takes part (WebAuthn's
attestation objects, an outside format, are `calimero-identity`'s own).

## Rules that must hold

- **The bytes never change.** `to_vec` writes RFC 8949 core deterministic CBOR: shortest
  integers, lengths and floats (half, single, double: the shortest that holds the value
  exactly), definite lengths, map entries sorted by their encoded keys, NaN refused. These are
  the bytes the SDK wrote through ciborium before this crate. A content hash is an address
  (`Frozen`), replicas compare state digests over the rows, and the TypeScript SDK produces the
  same bytes, so any change to them is a change to stored data.
  `tests/identity.rs` holds the encoder to that earlier encoder, rebuilt from ciborium, on
  50,000 random items, 5,000 typed values and a `HashMap` in two orders.
- **It reads what was stored as ciborium read it.** `from_slice` reads the first item and not
  the bytes after it; a typed field skips the tags before its item; a byte string reads as a
  sequence of `u8` and an array as bytes; `null` and `undefined` are `None`; integers past 64
  bits are tag 2 or 3 over at most 16 bytes (`what_ciborium_read_reads_the_same`, and
  `corrupted_input_reads_as_ciborium_reads_it_or_not_at_all` on 20,000 damaged items).
- **Input is untrusted.** A guest writes every stored value, so the decoder checks each length
  against what is left before it takes or allocates anything (a sequence's size hint is capped
  at the input), and nesting stops at `MAX_DEPTH` (256) with `Error::TooDeep`.

## Layout

- `src/lib.rs`: `to_vec`, `from_slice`, `fits_integer` (the range `storage.add` keeps:
  -2^64 to 2^64 - 1), `Error`, `MAX_DEPTH`.
- `src/ser.rs`: the encoder, a serde `Serializer` writing straight into the output; maps and
  structs hold their entries encoded and write them sorted.
- `src/de.rs`: the decoder, a serde `Deserializer` over the slice (borrowing strings and bytes).
- `src/value.rs`: `Value`, any item (the host's blob scan, the search index's records).
- `src/tag.rs`: `Tagged<T, TAG>`, a value under a required tag (the SDK's `BlobRef`). A tag
  travels between a value and the codec as the serde enum `@@TAG@@` (variant `@@TAGGED@@`,
  the tuple `(tag, item)`), ciborium's convention.
- `src/float.rs`: half precision, by hand (no crate in every app for it); every half value
  round-trips (`every_half_round_trips`).

## Commands

```bash
cargo test -p calimero-cbor
cargo bench -p calimero-cbor --bench codec   # against the ciborium path it replaced
```
