//! Known answers for the recovery disk's formats, and the files mero-js and
//! calimero-client-py test their readers against.
//!
//! `tests/fixtures/recovery-v2.json` is a format-2 header sealed and signed
//! from fixed inputs (the X-Wing seed, the encapsulation randomness, the data
//! key, the node's key); `recovery-v3.json` is the same file in format 3,
//! signed by the node key's hybrid form; `recovery-v1.json` is a format-1
//! header written before format 2, kept only as an input every reader refuses;
//! `x-wing-draft-06.json` holds the X-Wing draft's own vectors. Each SDK keeps
//! a copy of the format-2, format-3 and X-Wing files.
//! `UPDATE_RECOVERY_VECTORS=1 cargo test -p calimero-client --lib recovery::tests`
//! rewrites the format-2 and format-3 files and every copy; without it a test
//! fails while any copy differs from what is built here. ML-DSA signs hedged,
//! so a rewritten format-3 file holds a new signature over the same header.

use std::path::{Path, PathBuf};

use ed25519_dalek::{Signer as _, SigningKey};
use serde_json::{json, Value};
use x_wing::{Decapsulate as _, DecapsulationKey};

use super::*;

const UPDATE_VAR: &str = "UPDATE_RECOVERY_VECTORS";
const SEED: [u8; 32] = [0x11; 32]; // the holder's X-Wing seed
const ESEED: [u8; 64] = [0x33; 64]; // X-Wing's encapsulation randomness
const DATA_KEY: [u8; 32] = [0x22; 32];
const NODE_KEY: [u8; 32] = [0x44; 32]; // the node's receipt key

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// `(canonical, [mero-js copy, mero-py copy])` of a fixture.
fn copies(name: &str, js: &str, py: &str) -> (PathBuf, [PathBuf; 2]) {
    let r = root();
    (
        r.join("crates/client/tests/fixtures").join(name),
        [
            r.join("sdks/clients/mero-js/src/recovery").join(js),
            r.join("sdks/clients/mero-py/tests/fixtures").join(py),
        ],
    )
}

/// Check (or, with [`UPDATE_VAR`], write) `text` at `canonical` and its copies.
fn same_everywhere(canonical: &Path, copies: &[PathBuf], text: Option<&str>) {
    let text = match text {
        Some(t) => t.to_owned(),
        None => std::fs::read_to_string(canonical).unwrap(),
    };
    let update = std::env::var_os(UPDATE_VAR).is_some();
    for path in std::iter::once(&canonical.to_path_buf()).chain(copies) {
        if update {
            std::fs::write(path, &text).unwrap();
        } else {
            let held = std::fs::read_to_string(path).unwrap_or_default();
            assert!(
                held == text,
                "{} differs from what core builds; rerun with {UPDATE_VAR}=1",
                path.display()
            );
        }
    }
}

fn h(v: &Value, field: &str) -> Vec<u8> {
    hex::decode(v[field].as_str().unwrap()).unwrap()
}

/// The X-Wing implementation agrees with the draft's vectors: the public key
/// of each seed, the ciphertext and secret of each encapsulation randomness,
/// and the secret decapsulation finds; the SDKs check the same file.
#[test]
fn x_wing_matches_the_drafts_vectors() {
    let (canonical, sdk) = copies(
        "x-wing-draft-06.json",
        "x-wing-vectors.json",
        "x-wing-vectors.json",
    );
    same_everywhere(&canonical, &sdk, None);
    let vectors: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(&canonical).unwrap()).unwrap();
    assert!(!vectors.is_empty());
    for v in &vectors {
        let seed: [u8; 32] = h(v, "seed").try_into().unwrap();
        let pk = public_of(&seed);
        assert_eq!(pk.as_bytes(), h(v, "pk").as_slice());
        let ek = EncapsulationKey::new_from_slice(pk.as_bytes()).unwrap();
        let eseed: [u8; 64] = h(v, "eseed").try_into().unwrap();
        let (ct, ss) = ek.encapsulate_deterministic(&eseed.into());
        assert_eq!(ct.to_vec(), h(v, "ct"));
        assert_eq!(ss.to_vec(), h(v, "ss"));
        let back = DecapsulationKey::from(seed).decapsulate(&ct);
        assert_eq!(back.to_vec(), h(v, "ss"));
        assert_eq!(DecapsulationKey::from(seed).to_bytes().to_vec(), h(v, "sk"));
    }
}

/// The format-2 vector: a header sealed to [`SEED`]'s X-Wing key with
/// [`ESEED`] and signed as a node signs one, every byte fixed. It reads
/// back, verifies and opens to [`DATA_KEY`] here; mero-js and mero-py open
/// the same file.
#[test]
fn a_format_2_vector_is_what_core_seals() {
    let public = public_of(&SEED);
    let (enc, wrapped) = seal_key_x_wing(&public.0, &DATA_KEY, &ESEED).unwrap();
    assert_eq!(enc.len(), X_WING_CIPHERTEXT_BYTES);
    let node = SigningKey::from_bytes(&NODE_KEY);
    let header = Header {
        format: FORMAT_X_WING,
        kind: Kind::App,
        holder: BackupHolder::Org("org-1".into()),
        cluster: "c".into(),
        app: Some("app-1".into()),
        org: Some("org-1".into()),
        hash: None,
        group: 7,
        index: 42,
        written_at: 1_700_000_000,
        merod: "1.0.0".into(),
        release: "2.0.0".into(),
        node: 1,
        recipient: public.to_hex(),
        enc: hex::encode(&enc),
        wrapped_key: hex::encode(&wrapped),
        kem: Some(KEM_X_WING.into()),
        size: 5,
        sha256: "00".repeat(32),
        body_bytes: 21,
        body_sha256: "00".repeat(32),
        signing_key: hex::encode(node.verifying_key().to_bytes()),
        signing_key_hybrid: None,
        attestation: Value::Null,
    };
    let header_bytes = serde_json::to_vec(&header).unwrap();
    let signature = node.sign(&signing_message(FORMAT_X_WING, &header_bytes));
    let header_text = String::from_utf8(header_bytes.clone()).unwrap();
    assert!(header_text.contains(r#""kem":"x-wing""#), "{header_text}");
    let vector = json!({
        "secret": hex::encode(SEED),
        "public": public.to_hex(),
        "dataKey": hex::encode(DATA_KEY),
        "eseed": hex::encode(ESEED),
        "header": header_text,
        "signature": hex::encode(signature.to_bytes()),
    });
    let (canonical, sdk) = copies(
        "recovery-v2.json",
        "rust-fixture-v2.json",
        "recovery-v2-rust.json",
    );
    same_everywhere(&canonical, &sdk, Some(&format!("{vector}\n")));

    let read = verify_header(&header_bytes, &signature.to_bytes()).unwrap();
    assert_eq!(read, header);
    assert_eq!(*open_key(&read, &SEED).unwrap(), DATA_KEY);
    // Under format 3's label the signature does not hold: the label is the format's.
    let v3 = node.sign(&signing_message(FORMAT_HYBRID, &header_bytes));
    assert!(verify_header(&header_bytes, &v3.to_bytes()).is_err());
    // Another seed opens nothing.
    assert!(open_key(&read, &[0x12; 32]).is_err());
    // A format-2 header without its KEM is not one this release reads.
    let mut no_kem = header.clone();
    no_kem.kem = None;
    assert!(open_key(&no_kem, &SEED).is_err());
}

/// The format-3 vector: the format-2 vector's header with the node key's
/// hybrid form beside it (`signingKeyHybrid`), signed by both halves under
/// format 3's label. The header is every byte fixed; the signature, hedged,
/// is the one the file holds, and must verify. mero-js and mero-py open the
/// same file.
#[test]
fn a_format_3_vector_is_what_core_seals() {
    use calimero_identity::hybrid::HybridKeyPair;
    let public = public_of(&SEED);
    let (enc, wrapped) = seal_key_x_wing(&public.0, &DATA_KEY, &ESEED).unwrap();
    let node = HybridKeyPair::from_seed(&NODE_KEY);
    let ed25519 = SigningKey::from_bytes(&NODE_KEY).verifying_key().to_bytes();
    assert_eq!(node.public_key().ed25519(), ed25519);
    let header = Header {
        format: FORMAT_HYBRID,
        kind: Kind::App,
        holder: BackupHolder::Org("org-1".into()),
        cluster: "c".into(),
        app: Some("app-1".into()),
        org: Some("org-1".into()),
        hash: None,
        group: 7,
        index: 42,
        written_at: 1_700_000_000,
        merod: "1.0.0".into(),
        release: "2.0.0".into(),
        node: 1,
        recipient: public.to_hex(),
        enc: hex::encode(&enc),
        wrapped_key: hex::encode(&wrapped),
        kem: Some(KEM_X_WING.into()),
        size: 5,
        sha256: "00".repeat(32),
        body_bytes: 21,
        body_sha256: "00".repeat(32),
        signing_key: hex::encode(ed25519),
        signing_key_hybrid: Some(hex::encode(node.public_key().as_bytes())),
        attestation: Value::Null,
    };
    let header_bytes = serde_json::to_vec(&header).unwrap();
    let header_text = String::from_utf8(header_bytes.clone()).unwrap();
    let (canonical, sdk) = copies(
        "recovery-v3.json",
        "rust-fixture-v3.json",
        "recovery-v3-rust.json",
    );
    let update = std::env::var_os(UPDATE_VAR).is_some();
    let signature = if update {
        node.sign(&signing_message(FORMAT_HYBRID, &header_bytes))
    } else {
        let held: Value =
            serde_json::from_str(&std::fs::read_to_string(&canonical).unwrap()).unwrap();
        h(&held, "signature")
    };
    let vector = json!({
        "secret": hex::encode(SEED),
        "public": public.to_hex(),
        "dataKey": hex::encode(DATA_KEY),
        "eseed": hex::encode(ESEED),
        "nodeSeed": hex::encode(NODE_KEY),
        "header": header_text,
        "signature": hex::encode(&signature),
    });
    same_everywhere(&canonical, &sdk, Some(&format!("{vector}\n")));

    assert_eq!(signature.len(), signature_bytes(FORMAT_HYBRID));
    let read = verify_header(&header_bytes, &signature).unwrap();
    assert_eq!(read, header);
    assert_eq!(*open_key(&read, &SEED).unwrap(), DATA_KEY);
    // The Ed25519 half alone is format 2's length, which format 3 refuses.
    assert!(verify_header(&header_bytes, &signature[..64]).is_err());
    // Either half spoiled, the signature does not hold.
    for at in [0, 64, signature.len() - 1] {
        let mut bad = signature.clone();
        bad[at] ^= 1;
        assert!(verify_header(&header_bytes, &bad).is_err(), "{at}");
    }
    // Under format 2's label the signature does not hold.
    let v2 = node.sign(&signing_message(FORMAT_X_WING, &header_bytes));
    assert!(verify_header(&header_bytes, &v2).is_err());
    // A format-3 header without its hybrid key, or with another node's.
    for other in [None, Some(HybridKeyPair::from_seed(&[0x55; 32]))] {
        let mut h3 = header.clone();
        h3.signing_key_hybrid = other.map(|k| hex::encode(k.public_key().as_bytes()));
        let b = serde_json::to_vec(&h3).unwrap();
        let s = node.sign(&signing_message(FORMAT_HYBRID, &b));
        assert!(verify_header(&b, &s).is_err());
    }
    // A format-2 header naming a hybrid key is not one any release wrote.
    let mut h2 = header.clone();
    h2.format = FORMAT_X_WING;
    let b = serde_json::to_vec(&h2).unwrap();
    let s = node.sign_ed25519(&signing_message(FORMAT_X_WING, &b));
    assert!(verify_header(&b, &s).is_err());
    h2.signing_key_hybrid = None;
    let b = serde_json::to_vec(&h2).unwrap();
    let s = node.sign_ed25519(&signing_message(FORMAT_X_WING, &b));
    assert!(verify_header(&b, &s).is_ok());
}

/// Each format's first line names it, and nothing else does.
#[test]
fn a_files_first_line_names_its_format() {
    for format in [FORMAT_X25519, FORMAT_X_WING, FORMAT_HYBRID] {
        assert_eq!(format_of(magic(format)), Some(format));
    }
    assert_eq!(format_of(b"calimero.recovery-backup.v4\n"), None);
    assert_eq!(signature_bytes(FORMAT_X_WING), 64);
    assert_eq!(signature_bytes(FORMAT_HYBRID), 3373);
}

/// A format-1 file (sealed to an X25519 key, written before format 2) is
/// refused with an error that names it, however well its signature holds.
#[test]
fn a_format_1_file_is_refused() {
    let canonical = root().join("crates/client/tests/fixtures/recovery-v1.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&canonical).unwrap()).unwrap();
    let signature = h(&v, "signature");
    let e = verify_header(v["header"].as_str().unwrap().as_bytes(), &signature).unwrap_err();
    assert!(e.to_string().contains("format 1"), "{e}");
}

/// What the API takes: an X-Wing key's length in lowercase hex that decodes;
/// an X25519 key's length is refused [`X25519BackupKey`].
#[test]
fn a_recipient_is_an_x_wing_key() {
    let (_, xw) = new_keypair();
    assert_eq!(Recipient::from_hex(&xw.to_hex()).unwrap(), xw);
    assert_eq!(xw.to_hex().len(), 2 * X_WING_PUBLIC_KEY_BYTES);
    let e = Recipient::from_hex(&"ab".repeat(32)).unwrap_err();
    assert!(e.is::<X25519BackupKey>(), "{e}");
    for bad in [
        "ab".repeat(33),
        xw.to_hex().to_uppercase(),
        format!("{}0", xw.to_hex()),
        // ML-KEM coefficients past the modulus: not an encapsulation key.
        "ff".repeat(X_WING_PUBLIC_KEY_BYTES),
    ] {
        assert!(Recipient::from_hex(&bad).is_err(), "{bad}");
    }
}
