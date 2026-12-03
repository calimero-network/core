//! The recovery disk's files as their holder reads them: a node writes them
//! (`calimero_node::recovery_disk`, `merod --recovery-dir`), sealed to the
//! public key of whoever upgrades the app, and only that key's private half
//! opens them. This is the half a holder's device needs: making a key pair,
//! checking a file's header (the node's signature, its attestation) and
//! opening the file's data key with HPKE (RFC 9180, base mode, HKDF-SHA256,
//! AES-256-GCM). Format 1 seals to an X25519 key (DHKEM(X25519, HKDF-SHA256)),
//! format 2 to an X-Wing key (X25519 + ML-KEM-768, `kem_id` 0x647a); the
//! format is the recipient's. Format 3 seals as format 2 and is signed by the
//! receipt key's hybrid `ed25519+ml-dsa-65` form, named in the header
//! (`signingKeyHybrid`) and bound by its attestation (`receipt-key.v4`); a
//! node writes it once the cluster signs hybrid. All three are read
//! ([Recovery files](https://calimero-network.github.io/core/protocol/storage/#recovery-files)).
//!
//! mero-js and calimero-client-py hold the same check; change all or none.

use calimero_identity::hybrid::{self, HybridPublicKey};
use eyre::Result as EyreResult;
use hpke::aead::AesGcm256;
use hpke::kdf::HkdfSha256;
use hpke::kem::X25519HkdfSha256;
use hpke::{Deserializable, Kem as _, OpModeR, OpModeS, Serializable};
use ring::digest::{Context, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use x_wing::{
    DecapsulationKeyRejectNonContrib, Decapsulator as _, EncapsulationKey, KeyExport as _,
    TryDecapsulate as _, TryKeyInit as _,
};
use zeroize::Zeroizing;

mod hpke_base;
#[cfg(test)]
mod tests;

/// Who holds the key that opens an app's recovery-disk backups: the party
/// that upgrades it (the node's `SystemState::backup_holder`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "camelCase")]
pub enum BackupHolder {
    /// The operator, where governance gives it app upgrades: every app and
    /// the whole system group.
    Operator,
    /// An organization: its apps and its slice of the system state, the key
    /// set by its org-wide `MANAGE_APPLICATION` holders.
    Org(String),
    /// An account: its personal apps.
    Account(String),
}

impl BackupHolder {
    /// Its key in the node's `backup_keys`, and the subject its consent
    /// names: `operator`, `org:<id>`, `account:<id>`.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Operator => "operator".to_owned(),
            Self::Org(org) => format!("org:{org}"),
            Self::Account(account) => format!("account:{account}"),
        }
    }
}

/// The first line of a format-1 recovery file (sealed to an X25519 key).
pub const MAGIC: &[u8] = b"calimero.recovery-backup.v1\n";
/// The first line of a format-2 recovery file (sealed to an X-Wing key).
pub const MAGIC_V2: &[u8] = b"calimero.recovery-backup.v2\n";
/// The first line of a format-3 recovery file (sealed as format 2, signed
/// by the hybrid receipt key).
pub const MAGIC_V3: &[u8] = b"calimero.recovery-backup.v3\n";
/// The newest format this release reads (and writes, to an X-Wing key once
/// the cluster signs hybrid; format 2 before).
/// Spec: [Recovery files](https://calimero-network.github.io/core/protocol/storage/#recovery-files).
pub const FORMAT: u32 = 3;
/// The format of a file sealed to an X25519 key.
pub const FORMAT_X25519: u32 = 1;
/// The format of a file sealed to an X-Wing key.
pub const FORMAT_X_WING: u32 = 2;
/// Format 3: sealed as [`FORMAT_X_WING`], signed by the hybrid receipt key.
pub const FORMAT_HYBRID: u32 = 3;
/// What a recovery file's name ends with.
pub const SUFFIX: &str = ".rbak";
/// What the node's signature covers before the header bytes, in format 1.
pub const SIGNING_LABEL: &[u8] = b"calimero.recovery-backup.v1\0";
/// What the node's signature covers before the header bytes, in format 2.
pub const SIGNING_LABEL_V2: &[u8] = b"calimero.recovery-backup.v2\0";
/// What the node's signatures cover before the header bytes, in format 3.
pub const SIGNING_LABEL_V3: &[u8] = b"calimero.recovery-backup.v3\0";
/// HPKE's `info` for the data key, in format 1.
pub const HPKE_INFO: &[u8] = b"calimero.recovery-backup.v1";
/// HPKE's associated data for the data key, in format 1.
pub const HPKE_AAD: &[u8] = b"calimero.recovery-backup.key.v1";
/// HPKE's `info` for the data key, in formats 2 and 3.
pub const HPKE_INFO_V2: &[u8] = b"calimero.recovery-backup.v2";
/// HPKE's associated data for the data key, in formats 2 and 3.
pub const HPKE_AAD_V2: &[u8] = b"calimero.recovery-backup.key.v2";
/// A format-2 or format-3 header's `kem`.
pub const KEM_X_WING: &str = "x-wing";
/// X-Wing's HPKE `kem_id` (draft-connolly-cfrg-xwing-kem, "Use in HPKE").
pub const X_WING_KEM_ID: u16 = 0x647a;
/// An X25519 public key's bytes.
pub const X25519_PUBLIC_KEY_BYTES: usize = 32;
/// An X-Wing public key's bytes: ML-KEM-768's encapsulation key, then X25519's.
pub const X_WING_PUBLIC_KEY_BYTES: usize = x_wing::ENCAPSULATION_KEY_SIZE;
/// An X-Wing ciphertext's bytes: format 2's `enc`.
pub const X_WING_CIPHERTEXT_BYTES: usize = x_wing::CIPHERTEXT_SIZE;
/// The largest header read: an attestation (quote and collateral) included.
pub const MAX_HEADER_BYTES: usize = 1024 * 1024;
type Kem = X25519HkdfSha256;

/// What a recovery file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    /// One app's state.
    App,
    /// The holder's slice of the system state (`system::HolderSlice`).
    Holder,
    /// The whole system state (the operator's).
    System,
    /// One bundle or release `.mpk`.
    Code,
}

impl Kind {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Holder => "holder",
            Self::System => "system",
            Self::Code => "code",
        }
    }
}

/// A recovery file's header: what it holds, for whom, and who wrote it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Header {
    pub format: u32,
    pub kind: Kind,
    pub holder: BackupHolder,
    /// The cluster's name (`--cluster`).
    pub cluster: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org: Option<String>,
    /// For `code`, the bundle's hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// The group the state came from (0 for `holder` and `code`).
    pub group: u64,
    /// The log index the state stands at (0 for `code`).
    pub index: u64,
    /// Unix seconds.
    pub written_at: u64,
    /// The `merod` and mero-tee release that wrote it, and the node.
    pub merod: String,
    pub release: String,
    pub node: u64,
    /// The holder's public key the data key is sealed to (hex): X25519 in
    /// format 1, X-Wing in format 2.
    pub recipient: String,
    /// HPKE's encapsulated key (hex): X25519's 32 bytes in format 1, the
    /// X-Wing ciphertext in format 2.
    pub enc: String,
    /// The body's data key, HPKE-sealed (hex).
    pub wrapped_key: String,
    /// The KEM the data key is sealed with: [`KEM_X_WING`] in format 2,
    /// absent in format 1 (whose bytes it leaves as they were).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kem: Option<String>,
    /// Plaintext bytes and SHA-256 (hex).
    pub size: u64,
    pub sha256: String,
    /// Ciphertext bytes and SHA-256 (hex): what follows the signature.
    pub body_bytes: u64,
    pub body_sha256: String,
    /// The node's receipt key (Ed25519, hex), which signs the header.
    pub signing_key: String,
    /// In format 3, the receipt key's hybrid form (`ed25519 (32) || ml-dsa-65
    /// (1952)`, hex), whose Ed25519 half is `signing_key`: both halves sign
    /// the header. Absent before format 3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_key_hybrid: Option<String>,
    /// That key's attestation (`GET /attestation?purpose=receipts`; in format
    /// 3 with `hybrid=true`, binding `signing_key_hybrid`).
    pub attestation: Value,
}

/// The nonce a node's recovery attestation binds: fixed per cluster and
/// node, so a reader recomputes it; the quote proves the key is held by
/// attested hardware, and the file's own signature what it wrote.
#[must_use]
pub fn attestation_nonce(cluster: &str, node: u64) -> [u8; 32] {
    let mut h = Context::new(&SHA256);
    h.update(b"calimero.recovery-backup.attest.v1\0");
    h.update(
        &u32::try_from(cluster.len())
            .unwrap_or(u32::MAX)
            .to_be_bytes(),
    );
    h.update(cluster.as_bytes());
    h.update(&node.to_be_bytes());
    let mut out = [0; 32];
    out.copy_from_slice(h.finish().as_ref());
    out
}

/// Ring's random source, for HPKE's encapsulation.
struct RingRng(SystemRandom);

impl hpke::rand_core::RngCore for RingRng {
    fn next_u32(&mut self) -> u32 {
        let mut b = [0; 4];
        self.fill_bytes(&mut b);
        u32::from_le_bytes(b)
    }

    fn next_u64(&mut self) -> u64 {
        let mut b = [0; 8];
        self.fill_bytes(&mut b);
        u64::from_le_bytes(b)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        // SAFETY: the OS random source failing is not something to go on from.
        self.0.fill(dest).expect("the system random source failed");
    }
}

impl hpke::rand_core::CryptoRng for RingRng {}

/// Fill `dest` from the system's random source.
fn random(dest: &mut [u8]) {
    // SAFETY: the OS random source failing is not something to go on from.
    SystemRandom::new()
        .fill(dest)
        .expect("the system random source failed");
}

/// Which kind of backup key a holder makes: X-Wing unless asked otherwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyKind {
    /// X25519: files sealed to it are format 1.
    X25519,
    /// X-Wing (X25519 + ML-KEM-768): files sealed to it are format 2, and
    /// stay closed to whoever later breaks X25519 while ML-KEM holds.
    #[default]
    XWing,
}

/// A holder's backup key as a node seals to it: its public half.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recipient {
    /// 32 bytes; a file sealed to it is format 1.
    X25519([u8; X25519_PUBLIC_KEY_BYTES]),
    /// 1216 bytes, ML-KEM-768's encapsulation key then X25519's; a file
    /// sealed to it is format 2.
    XWing(Box<[u8; X_WING_PUBLIC_KEY_BYTES]>),
}

impl Recipient {
    /// A key as the API takes it: lowercase hex of 32 bytes (X25519, not all
    /// zeros) or 1216 bytes (X-Wing, a valid ML-KEM-768 encapsulation key).
    /// The length is checked before anything is decoded.
    pub fn from_hex(public_key: &str) -> EyreResult<Self> {
        const X25519_HEX: usize = 2 * X25519_PUBLIC_KEY_BYTES;
        const X_WING_HEX: usize = 2 * X_WING_PUBLIC_KEY_BYTES;
        let lower = public_key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !lower {
            eyre::bail!("a backup key is lowercase hex");
        }
        match public_key.len() {
            X25519_HEX => {
                let mut key = [0; X25519_PUBLIC_KEY_BYTES];
                hex::decode_to_slice(public_key, &mut key)?;
                if key == [0; X25519_PUBLIC_KEY_BYTES] {
                    eyre::bail!("an all-zero X25519 key agrees on nothing");
                }
                Ok(Self::X25519(key))
            }
            X_WING_HEX => {
                let mut key = Box::new([0; X_WING_PUBLIC_KEY_BYTES]);
                hex::decode_to_slice(public_key, key.as_mut_slice())?;
                let _valid = EncapsulationKey::new_from_slice(key.as_slice())
                    .map_err(|_| eyre::eyre!("not an X-Wing public key"))?;
                Ok(Self::XWing(key))
            }
            _ => eyre::bail!(
                "a backup key is {} (X25519) or {} (X-Wing) hex characters",
                X25519_PUBLIC_KEY_BYTES * 2,
                X_WING_PUBLIC_KEY_BYTES * 2
            ),
        }
    }

    /// The key's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::X25519(k) => k,
            Self::XWing(k) => k.as_slice(),
        }
    }

    /// The key as the API and a header write it: lowercase hex.
    #[must_use]
    pub fn to_hex(&self) -> String {
        hex::encode(self.as_bytes())
    }

    /// The format of a file sealed to it.
    #[must_use]
    pub const fn format(&self) -> u32 {
        match self {
            Self::X25519(_) => FORMAT_X25519,
            Self::XWing(_) => FORMAT_X_WING,
        }
    }

    /// What kind of key it is.
    #[must_use]
    pub const fn kind(&self) -> KeyKind {
        match self {
            Self::X25519(_) => KeyKind::X25519,
            Self::XWing(_) => KeyKind::XWing,
        }
    }
}

/// Seal `data_key` to `recipient`: `(enc, wrapped)`, in the format
/// [`Recipient::format`] names; what a node does.
pub fn seal_key(recipient: &Recipient, data_key: &[u8; 32]) -> EyreResult<(Vec<u8>, Vec<u8>)> {
    match recipient {
        Recipient::X25519(key) => seal_key_x25519(key, data_key),
        Recipient::XWing(key) => {
            let mut randomness = Zeroizing::new([0; x_wing::ENCAPSULATION_RANDOMNESS_SIZE]);
            random(randomness.as_mut_slice());
            seal_key_x_wing(key, data_key, &randomness)
        }
    }
}

fn seal_key_x25519(recipient: &[u8; 32], data_key: &[u8; 32]) -> EyreResult<(Vec<u8>, Vec<u8>)> {
    let pk = <Kem as hpke::Kem>::PublicKey::from_bytes(recipient)
        .map_err(|e| eyre::eyre!("not an X25519 public key: {e:?}"))?;
    let (enc, wrapped) = hpke::single_shot_seal::<AesGcm256, HkdfSha256, Kem, _>(
        &OpModeS::Base,
        &pk,
        HPKE_INFO,
        data_key,
        HPKE_AAD,
        &mut RingRng(SystemRandom::new()),
    )
    .map_err(|e| eyre::eyre!("HPKE seal: {e:?}"))?;
    Ok((enc.to_bytes().to_vec(), wrapped))
}

/// Format 2's seal with X-Wing's encapsulation `randomness` (64 uniform
/// bytes, never used twice): `Encap`, then HPKE base mode's key schedule
/// under `kem_id` 0x647a.
fn seal_key_x_wing(
    recipient: &[u8; X_WING_PUBLIC_KEY_BYTES],
    data_key: &[u8; 32],
    randomness: &[u8; x_wing::ENCAPSULATION_RANDOMNESS_SIZE],
) -> EyreResult<(Vec<u8>, Vec<u8>)> {
    let pk = EncapsulationKey::new_from_slice(recipient)
        .map_err(|_| eyre::eyre!("not an X-Wing public key"))?;
    let (ct, shared) = pk.encapsulate_deterministic(&(*randomness).into());
    let shared = Zeroizing::new(<[u8; 32]>::from(shared));
    let wrapped = hpke_base::seal(
        X_WING_KEM_ID,
        shared.as_ref(),
        HPKE_INFO_V2,
        HPKE_AAD_V2,
        data_key,
    );
    Ok((ct.to_vec(), wrapped))
}

/// Open a file's data key with the holder's private key (the X25519 key in
/// format 1, the 32-byte X-Wing seed in formats 2 and 3): what the holder's own
/// device does, never a node.
pub fn open_key(header: &Header, secret: &[u8; 32]) -> EyreResult<Zeroizing<[u8; 32]>> {
    let plain = match (header.format, header.kem.as_deref()) {
        (FORMAT_X25519, None) => open_key_x25519(header, secret)?,
        (FORMAT_X_WING | FORMAT_HYBRID, Some(KEM_X_WING)) => open_key_x_wing(header, secret)?,
        (format, kem) => eyre::bail!(
            "recovery file format {format} with KEM {kem:?} is not one this release reads"
        ),
    };
    let key: [u8; 32] = plain
        .as_slice()
        .try_into()
        .map_err(|_| eyre::eyre!("the data key is not 32 bytes"))?;
    Ok(Zeroizing::new(key))
}

fn open_key_x25519(header: &Header, secret: &[u8; 32]) -> EyreResult<Zeroizing<Vec<u8>>> {
    let sk = <Kem as hpke::Kem>::PrivateKey::from_bytes(secret)
        .map_err(|e| eyre::eyre!("not an X25519 private key: {e:?}"))?;
    let enc = <Kem as hpke::Kem>::EncappedKey::from_bytes(&hex::decode(&header.enc)?)
        .map_err(|e| eyre::eyre!("a malformed encapsulated key: {e:?}"))?;
    Ok(Zeroizing::new(
        hpke::single_shot_open::<AesGcm256, HkdfSha256, Kem>(
            &OpModeR::Base,
            &sk,
            &enc,
            HPKE_INFO,
            &hex::decode(&header.wrapped_key)?,
            HPKE_AAD,
        )
        .map_err(|_| eyre::eyre!("this key does not open the file"))?,
    ))
}

fn open_key_x_wing(header: &Header, secret: &[u8; 32]) -> EyreResult<Zeroizing<Vec<u8>>> {
    let enc = hex::decode(&header.enc)?;
    if enc.len() != X_WING_CIPHERTEXT_BYTES {
        eyre::bail!("an X-Wing ciphertext is {X_WING_CIPHERTEXT_BYTES} bytes");
    }
    let ct = x_wing::Ciphertext::try_from(enc.as_slice())
        .map_err(|_| eyre::eyre!("a malformed X-Wing ciphertext"))?;
    let sk = DecapsulationKeyRejectNonContrib::from(*secret);
    let shared = sk
        .try_decapsulate(&ct)
        .map_err(|_| eyre::eyre!("this key does not open the file"))?;
    let shared = Zeroizing::new(<[u8; 32]>::from(shared));
    hpke_base::open(
        X_WING_KEM_ID,
        shared.as_ref(),
        HPKE_INFO_V2,
        HPKE_AAD_V2,
        &hex::decode(&header.wrapped_key)?,
    )
    .ok_or_else(|| eyre::eyre!("this key does not open the file"))
}

/// A new key pair for a holder: `(secret, public)`, the secret 32 bytes in
/// either kind (an X-Wing key's is its seed). Made where the holder keeps it
/// (meroctl, the console), never on a node.
#[must_use]
pub fn new_keypair(kind: KeyKind) -> (Zeroizing<[u8; 32]>, Recipient) {
    let mut secret = Zeroizing::new([0; 32]);
    match kind {
        KeyKind::X25519 => {
            let (sk, _pk) = Kem::gen_keypair(&mut RingRng(SystemRandom::new()));
            secret.copy_from_slice(&sk.to_bytes());
        }
        KeyKind::XWing => random(secret.as_mut_slice()),
    }
    // SAFETY: every 32 bytes are a key of either kind.
    let public = public_of(&secret, kind).expect("a fresh secret has a public key");
    (secret, public)
}

/// The public key of a holder's secret of `kind`.
pub fn public_of(secret: &[u8; 32], kind: KeyKind) -> EyreResult<Recipient> {
    match kind {
        KeyKind::X25519 => {
            let sk = <Kem as hpke::Kem>::PrivateKey::from_bytes(secret)
                .map_err(|e| eyre::eyre!("not an X25519 private key: {e:?}"))?;
            let mut public = [0; 32];
            public.copy_from_slice(&Kem::sk_to_pk(&sk).to_bytes());
            Ok(Recipient::X25519(public))
        }
        KeyKind::XWing => {
            let sk = DecapsulationKeyRejectNonContrib::from(*secret);
            let mut public = Box::new([0; X_WING_PUBLIC_KEY_BYTES]);
            public.copy_from_slice(&sk.encapsulation_key().to_bytes());
            Ok(Recipient::XWing(public))
        }
    }
}

/// The signing label of `format`.
#[must_use]
pub const fn signing_label(format: u32) -> &'static [u8] {
    match format {
        FORMAT_HYBRID => SIGNING_LABEL_V3,
        FORMAT_X_WING => SIGNING_LABEL_V2,
        _ => SIGNING_LABEL,
    }
}

/// The first line of a file of `format`.
#[must_use]
pub const fn magic(format: u32) -> &'static [u8] {
    match format {
        FORMAT_HYBRID => MAGIC_V3,
        FORMAT_X_WING => MAGIC_V2,
        _ => MAGIC,
    }
}

/// The format a file's first line names, if it is a recovery file's. Every
/// format's first line is as long as format 1's.
#[must_use]
pub fn format_of(first_line: &[u8]) -> Option<u32> {
    const _: () = assert!(MAGIC.len() == MAGIC_V2.len() && MAGIC.len() == MAGIC_V3.len());
    [FORMAT_X25519, FORMAT_X_WING, FORMAT_HYBRID]
        .into_iter()
        .find(|f| magic(*f) == first_line)
}

/// The length of the signature after a header of `format`: Ed25519's 64
/// bytes, or in format 3 the hybrid signature's 3373 (Ed25519's, then
/// ML-DSA-65's).
#[must_use]
pub const fn signature_bytes(format: u32) -> usize {
    if format == FORMAT_HYBRID {
        hybrid::SIGNATURE_BYTES
    } else {
        hybrid::ED25519_SIGNATURE_BYTES
    }
}

/// What the node's signature covers: the [`signing_label`] of the header's
/// `format`, then the header bytes.
#[must_use]
pub fn signing_message(format: u32, header_bytes: &[u8]) -> Vec<u8> {
    let mut m = signing_label(format).to_vec();
    m.extend_from_slice(header_bytes);
    m
}

/// A header read from its bytes and checked against the signature its own
/// key made ([`signature_bytes`] of its format; in format 3 both halves of
/// the hybrid key it names). Whether that key belongs to attested hardware
/// is [`verify_attestation`]'s to say.
pub fn verify_header(header_bytes: &[u8], signature: &[u8]) -> EyreResult<Header> {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    // The format before the rest: a newer one may hold fields this one refuses.
    let format = serde_json::from_slice::<Value>(header_bytes)?
        .get("format")
        .and_then(Value::as_u64)
        .ok_or_else(|| eyre::eyre!("a recovery file's header names no format"))?;
    if format > u64::from(FORMAT) {
        eyre::bail!("recovery file format {format} is newer than this release reads ({FORMAT})");
    }
    let header: Header = serde_json::from_slice(header_bytes)?;
    let kem_fits = match header.format {
        FORMAT_X25519 => header.kem.is_none(),
        FORMAT_X_WING | FORMAT_HYBRID => header.kem.as_deref() == Some(KEM_X_WING),
        _ => false,
    };
    if !kem_fits {
        eyre::bail!(
            "recovery file format {} does not seal with KEM {:?}",
            header.format,
            header.kem
        );
    }
    if signature.len() != signature_bytes(header.format) {
        eyre::bail!(
            "a format-{} signature is {} bytes, not {}",
            header.format,
            signature_bytes(header.format),
            signature.len()
        );
    }
    let key: [u8; 32] = hex::decode(&header.signing_key)?
        .try_into()
        .map_err(|_| eyre::eyre!("the signing key is not 32 bytes"))?;
    let message = signing_message(header.format, header_bytes);
    let held = match (header.format, header.signing_key_hybrid.as_deref()) {
        (FORMAT_HYBRID, Some(text)) => {
            let hybrid_key = hybrid_signing_key(text)?;
            if hybrid_key.ed25519() != key {
                eyre::bail!("the hybrid signing key's Ed25519 half is not the signing key");
            }
            hybrid_key.verify(&message, signature).is_ok()
        }
        (FORMAT_HYBRID, None) => eyre::bail!("a format-3 header names no hybrid signing key"),
        (_, Some(_)) => eyre::bail!(
            "a format-{} header names a hybrid signing key, which only format 3 has",
            header.format
        ),
        (_, None) => {
            let signature: &[u8; 64] = signature
                .try_into()
                .map_err(|_| eyre::eyre!("the signature is not 64 bytes"))?;
            VerifyingKey::from_bytes(&key)?
                .verify(&message, &Signature::from_bytes(signature))
                .is_ok()
        }
    };
    if !held {
        eyre::bail!("the node's signature over the header does not hold");
    }
    Ok(header)
}

/// A format-3 header's `signingKeyHybrid`.
fn hybrid_signing_key(text: &str) -> EyreResult<HybridPublicKey> {
    let bytes = hex::decode(text).map_err(|_| eyre::eyre!("the hybrid signing key is not hex"))?;
    HybridPublicKey::from_bytes(&bytes).map_err(|_| {
        eyre::eyre!(
            "the hybrid signing key is not {} bytes",
            hybrid::PUBLIC_KEY_BYTES
        )
    })
}

/// Check that the key that signed `header` is a node's receipt key, attested
/// under `policy` (`purpose=receipts`, nonce [`attestation_nonce`] of the
/// header's cluster and node): attested hardware wrote the file. Answers the
/// governance that attestation binds.
pub async fn verify_attestation(
    header: &Header,
    policy: &crate::attest::Policy,
) -> EyreResult<crate::attest::Governance> {
    let doc: crate::attest::AttestationDoc = serde_json::from_value(header.attestation.clone())
        .map_err(|e| eyre::eyre!("the file carries no attestation: {e}"))?;
    if doc.cluster != header.cluster || doc.node != header.node {
        eyre::bail!("the attestation is another node's");
    }
    let nonce = attestation_nonce(&header.cluster, header.node);
    let keys =
        crate::attest::verify_receipt_keys(&doc, &nonce, &header.cluster, header.node, policy)
            .await?;
    if hex::encode(keys.ed25519) != header.signing_key {
        eyre::bail!("the attested key is not the one that signed the file");
    }
    // Format 3's ML-DSA half counts only when attested hardware holds it.
    if header.format == FORMAT_HYBRID
        && keys.hybrid.map(|k| hex::encode(k.as_bytes())) != header.signing_key_hybrid
    {
        eyre::bail!("the attestation does not bind the hybrid key that signed the file");
    }
    Ok(keys.governance)
}
