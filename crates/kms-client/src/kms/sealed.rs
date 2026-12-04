//! Sealed key release: the key the KMS releases is encrypted to this TD.
//!
//! The key used to cross the wire as plain hex inside the TLS session, and TLS
//! ended wherever `kms-url` pointed. That URL comes from instance metadata,
//! which the operator writes. So an operator could stand an HTTPS proxy with any
//! public-CA certificate in front of the genuine KMS and forward every request
//! untouched. The node's quote was genuine, the KMS's quote was genuine, and every
//! check passed — while the proxy read the storage key as it went by.
//!
//! Sealing closes that without trusting the transport at all:
//!
//! * The KMS holds a long-lived X25519 **transport key**, derived inside its TD
//!   (so every replica of one KMS cluster holds the same one). `/attest` returns its
//!   public half and commits to it in the quote's report data
//!   ([`attest_binding_v2`]), so a key the node accepts is one only a genuine KMS
//!   holds.
//! * For each release the node makes a one-time X25519 key and commits to its
//!   public half in ITS quote ([`request_binding_v3`]). The KMS encrypts the storage
//!   key to that key ([`EphemeralSealKey::open_v3`] is the node's side). Nobody but
//!   this TD can open the result, and nobody but the attested KMS can have made
//!   it: a proxy that swaps in its own one-time key would need a fresh quote, and
//!   one that answers with a key of its own choosing cannot produce a ciphertext
//!   that authenticates under the attested transport key.
//!
//! Every release is a v3 one (`pq/v1`, `docs/design/post-quantum.md` section 3), so
//! whoever records the exchange and later breaks X25519 (a quantum computer)
//! opens nothing: the node also makes a one-time ML-KEM-1024 key pair
//! ([`MlKemSealKey`]), commits to its encapsulation key beside `seal_to`
//! ([`request_binding_v3`]), and the KMS mixes the secret it encapsulates into
//! the AEAD key, so the release stays closed while either X25519 or ML-KEM holds.
//! The X25519-only releases (`sealed-key/v1` and `v2`) are neither asked for nor
//! opened ([1.0.0-rc.41: post-quantum only](https://calimero-network.github.io/core/operate/compatibility/#100-rc41-post-quantum-only)).
//!
//! Wire format, which mero-kms implements identically:
//!
//! ```text
//! attest report_data  = nonce || SHA256(ATTEST_DOMAIN_V2 || binding || kms_pk || "rollback/v1,pq/v1")
//! get-key report_data = challenge_nonce || SHA256(REQUEST_DOMAIN_V3 || seal_to || ml_kem_ek || peer_id [|| node id BE])
//! KMS                   (ct, ss) = ML-KEM-1024.Encaps(ml_kem_ek)
//! aead key            = HKDF-SHA256(salt = challenge_nonce,
//!                                   ikm  = X25519(kms_sk, seal_to) || ss,
//!                                   info = SEAL_DOMAIN_V3 || kms_pk || seal_to || SHA256(ml_kem_ek) || SHA256(ct) || peer_id)
//! sealed              = AES-256-GCM(aead key, 12-byte nonce, aad = peer_id, key hex or counters record)
//! ```
//!
//! Spec: [At rest](https://calimero-network.github.io/core/protocol/encryption/#at-rest-the-storage-key-k_r-and-the-cluster-key-k_c).

use aws_lc_rs::kem::{AlgorithmId, Ciphertext, DecapsulationKey, ML_KEM_1024};
use curve25519_dalek::montgomery::MontgomeryPoint;
use eyre::{bail, Result};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rand::Rng;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::hkdf::{KeyType, Salt, HKDF_SHA256};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// Domain for the KMS's commitment to its transport key and capabilities in
/// `/attest` (the counters it keeps:
/// [Rollback protection](https://calimero-network.github.io/core/protocol/encryption/#rollback-protection)).
const ATTEST_DOMAIN_V2: &[u8] = b"mero-kms/attest-transport-key/v2";

// Version 3: a release sealed under X25519 and ML-KEM-1024 together.
const REQUEST_DOMAIN_V3: &[u8] = b"mero-kms/sealed-get-key/v3";
const SEAL_DOMAIN_V3: &[u8] = b"mero-kms/sealed-key/v3";

/// The capability of a mero-kms that keeps rollback counters (a v2 release).
pub(super) const ROLLBACK_V1: &str = "rollback/v1";
/// The capability of a mero-kms that seals under ML-KEM-1024 too (a v3
/// release). mero-kms reports it only to a node that names it in
/// `acceptCapabilities`, so an older node is never shown it.
pub(super) const PQ_V1: &str = "pq/v1";

/// An ML-KEM-1024 encapsulation key (FIPS 203).
pub(super) const ML_KEM_ENCAPSULATION_KEY_LEN: usize = 1568;
/// An ML-KEM-1024 ciphertext.
pub(super) const ML_KEM_CIPHERTEXT_LEN: usize = 1568;

/// The 32 bytes `/attest` puts after the nonce: the transport key and the
/// `capabilities` the KMS reports, joined by commas, so a relay cannot strip
/// them from the answer without the quote failing.
pub(super) fn attest_binding_v2(
    binding: &[u8; 32],
    kms_public: &[u8; 32],
    capabilities: &[&str],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(ATTEST_DOMAIN_V2);
    hasher.update(binding);
    hasher.update(kms_public);
    hasher.update(capabilities.join(",").as_bytes());
    hasher.finalize().into()
}

/// The 32 bytes a v3 get-key quote puts after the challenge nonce: both
/// one-time keys, the peer id and, when it asks for its counters, the node.
pub(super) fn request_binding_v3(
    seal_to: &[u8; 32],
    ml_kem_encapsulation_key: &[u8],
    peer_id: &str,
    node_id: Option<u64>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(REQUEST_DOMAIN_V3);
    hasher.update(seal_to);
    hasher.update(ml_kem_encapsulation_key);
    hasher.update(peer_id.as_bytes());
    if let Some(node) = node_id {
        hasher.update(node.to_be_bytes());
    }
    hasher.finalize().into()
}

/// The one-time ML-KEM-1024 key pair a v3 release is sealed to, beside the
/// X25519 [`EphemeralSealKey`]. aws-lc frees (and cleanses) the private half.
pub(super) struct MlKemSealKey {
    key: DecapsulationKey<AlgorithmId>,
    encapsulation_key: Vec<u8>,
}

impl MlKemSealKey {
    pub(super) fn generate() -> Result<Self> {
        let key = DecapsulationKey::generate(&ML_KEM_1024)
            .map_err(|_| eyre::eyre!("generating an ML-KEM-1024 key pair failed"))?;
        let encapsulation_key = key
            .encapsulation_key()
            .and_then(|ek| ek.key_bytes())
            .map_err(|_| eyre::eyre!("encoding the ML-KEM-1024 encapsulation key failed"))?
            .as_ref()
            .to_vec();
        if encapsulation_key.len() != ML_KEM_ENCAPSULATION_KEY_LEN {
            bail!("an ML-KEM-1024 encapsulation key is {ML_KEM_ENCAPSULATION_KEY_LEN} bytes");
        }
        Ok(Self {
            key,
            encapsulation_key,
        })
    }

    /// The encapsulation key the request sends and the quote commits to.
    pub(super) fn encapsulation_key(&self) -> &[u8] {
        &self.encapsulation_key
    }

    fn decapsulate(&self, ciphertext: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
        if ciphertext.len() != ML_KEM_CIPHERTEXT_LEN {
            bail!("the KMS's ML-KEM ciphertext must be {ML_KEM_CIPHERTEXT_LEN} bytes");
        }
        let secret = self
            .key
            .decapsulate(Ciphertext::from(ciphertext))
            .map_err(|_| eyre::eyre!("ML-KEM-1024 decapsulation failed"))?;
        let mut out = Zeroizing::new([0u8; 32]);
        let Some(bytes) = secret.as_ref().get(..32).filter(|b| b.len() == 32) else {
            bail!("the ML-KEM secret is not 32 bytes");
        };
        out.copy_from_slice(bytes);
        Ok(out)
    }
}

/// The one-time key a single release is sealed to.
pub(super) struct EphemeralSealKey {
    secret: Zeroizing<[u8; 32]>,
    public: [u8; 32],
}

impl EphemeralSealKey {
    pub(super) fn generate() -> Self {
        let mut secret = Zeroizing::new([0u8; 32]);
        UnwrapErr(SysRng).fill_bytes(secret.as_mut());
        let public = MontgomeryPoint::mul_base_clamped(*secret).0;
        Self { secret, public }
    }

    pub(super) fn public(&self) -> &[u8; 32] {
        &self.public
    }

    /// Open a v3 release (the key hex, or a counters record), sealed under this key
    /// and `ml_kem`'s together; `ml_kem_ciphertext` is the KMS's encapsulation.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn open_v3(
        &self,
        ml_kem: &MlKemSealKey,
        kms_public: &[u8; 32],
        challenge_nonce: &[u8; 32],
        peer_id: &str,
        ml_kem_ciphertext: &[u8],
        seal_nonce: &[u8],
        ciphertext: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>> {
        let Ok(seal_nonce) = <[u8; NONCE_LEN]>::try_from(seal_nonce) else {
            bail!("sealed key nonce must be {NONCE_LEN} bytes");
        };
        let ml_kem_secret = ml_kem.decapsulate(ml_kem_ciphertext)?;
        let shared = Zeroizing::new(MontgomeryPoint(*kms_public).mul_clamped(*self.secret).0);
        let key = seal_key_v3(
            &shared,
            &ml_kem_secret,
            challenge_nonce,
            kms_public,
            &self.public,
            ml_kem.encapsulation_key(),
            ml_kem_ciphertext,
            peer_id,
        )?;
        open_with(&key, seal_nonce, peer_id, ciphertext)
    }
}

fn open_with(
    key: &LessSafeKey,
    seal_nonce: [u8; NONCE_LEN],
    peer_id: &str,
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    let mut buffer = Zeroizing::new(ciphertext.to_vec());
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(seal_nonce),
            Aad::from(peer_id.as_bytes()),
            buffer.as_mut(),
        )
        .map_err(|_| {
            eyre::eyre!(
                "the sealed key did not open: it was not sealed to this request by the \
                 attested KMS"
            )
        })?;
    Ok(Zeroizing::new(plaintext.to_vec()))
}

/// HKDF output of exactly one AES-256 key.
struct AeadKeyLen;

impl KeyType for AeadKeyLen {
    fn len(&self) -> usize {
        32
    }
}

/// The v3 AEAD key's bytes: both secrets, both of the node's keys and the
/// ML-KEM ciphertext.
#[allow(clippy::too_many_arguments)]
fn seal_key_v3_bytes(
    shared: &[u8; 32],
    ml_kem_secret: &[u8; 32],
    challenge_nonce: &[u8; 32],
    kms_public: &[u8; 32],
    seal_to: &[u8; 32],
    ml_kem_encapsulation_key: &[u8],
    ml_kem_ciphertext: &[u8],
    peer_id: &str,
) -> Result<Zeroizing<[u8; 32]>> {
    // A low-order point yields an all-zero secret that anybody can compute.
    if shared.iter().all(|byte| *byte == 0) {
        bail!("the KMS transport key is a low-order point");
    }
    let mut ikm = Zeroizing::new([0u8; 64]);
    ikm[..32].copy_from_slice(shared);
    ikm[32..].copy_from_slice(ml_kem_secret);
    let ek_hash = Sha256::digest(ml_kem_encapsulation_key);
    let ct_hash = Sha256::digest(ml_kem_ciphertext);
    let info: [&[u8]; 6] = [
        SEAL_DOMAIN_V3,
        kms_public,
        seal_to,
        &ek_hash,
        &ct_hash,
        peer_id.as_bytes(),
    ];
    let prk = Salt::new(HKDF_SHA256, challenge_nonce).extract(ikm.as_slice());
    let mut key = Zeroizing::new([0u8; 32]);
    prk.expand(&info, AeadKeyLen)
        .and_then(|okm| okm.fill(key.as_mut_slice()))
        .map_err(|_| eyre::eyre!("HKDF expansion failed"))?;
    Ok(key)
}

#[allow(clippy::too_many_arguments)]
fn seal_key_v3(
    shared: &[u8; 32],
    ml_kem_secret: &[u8; 32],
    challenge_nonce: &[u8; 32],
    kms_public: &[u8; 32],
    seal_to: &[u8; 32],
    ml_kem_encapsulation_key: &[u8],
    ml_kem_ciphertext: &[u8],
    peer_id: &str,
) -> Result<LessSafeKey> {
    let key = seal_key_v3_bytes(
        shared,
        ml_kem_secret,
        challenge_nonce,
        kms_public,
        seal_to,
        ml_kem_encapsulation_key,
        ml_kem_ciphertext,
        peer_id,
    )?;
    UnboundKey::new(&AES_256_GCM, key.as_slice())
        .map(LessSafeKey::new)
        .map_err(|_| eyre::eyre!("AES-256-GCM key"))
}

/// The KMS's side of a v3 seal with the ML-KEM exchange already made: the
/// published vectors fix its ciphertext and secret.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn seal_v3_with_secret_for_test(
    kms_secret: &[u8; 32],
    seal_to: &[u8; 32],
    ml_kem_encapsulation_key: &[u8],
    ml_kem_ciphertext: &[u8],
    ml_kem_secret: &[u8; 32],
    challenge_nonce: &[u8; 32],
    peer_id: &str,
    seal_nonce: [u8; NONCE_LEN],
    plaintext: &[u8],
) -> Vec<u8> {
    let kms_public = MontgomeryPoint::mul_base_clamped(*kms_secret).0;
    let shared = MontgomeryPoint(*seal_to).mul_clamped(*kms_secret).0;
    let key = seal_key_v3(
        &shared,
        ml_kem_secret,
        challenge_nonce,
        &kms_public,
        seal_to,
        ml_kem_encapsulation_key,
        ml_kem_ciphertext,
        peer_id,
    )
    .unwrap();
    let mut buffer = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(seal_nonce),
        Aad::from(peer_id.as_bytes()),
        &mut buffer,
    )
    .unwrap();
    buffer
}

/// The KMS's side of a v3 seal, for the tests' stand-in KMS: the ML-KEM
/// ciphertext and the sealed bytes.
#[cfg(test)]
pub(super) fn seal_v3_for_test(
    kms_secret: &[u8; 32],
    seal_to: &[u8; 32],
    ml_kem_encapsulation_key: &[u8],
    challenge_nonce: &[u8; 32],
    peer_id: &str,
    seal_nonce: [u8; NONCE_LEN],
    plaintext: &[u8],
) -> (Vec<u8>, Vec<u8>) {
    let ek = aws_lc_rs::kem::EncapsulationKey::new(&ML_KEM_1024, ml_kem_encapsulation_key).unwrap();
    let (ciphertext, secret) = ek.encapsulate().unwrap();
    let secret: [u8; 32] = secret.as_ref().try_into().unwrap();
    let sealed = seal_v3_with_secret_for_test(
        kms_secret,
        seal_to,
        ml_kem_encapsulation_key,
        ciphertext.as_ref(),
        &secret,
        challenge_nonce,
        peer_id,
        seal_nonce,
        plaintext,
    );
    (ciphertext.as_ref().to_vec(), sealed)
}

#[cfg(test)]
pub(super) fn public_for_test(secret: &[u8; 32]) -> [u8; 32] {
    MontgomeryPoint::mul_base_clamped(*secret).0
}

#[cfg(test)]
impl EphemeralSealKey {
    pub(super) fn from_secret_for_test(secret: [u8; 32]) -> Self {
        let public = MontgomeryPoint::mul_base_clamped(secret).0;
        Self {
            secret: Zeroizing::new(secret),
            public,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: &str = "12D3KooWPeer";
    const NONCE: [u8; 32] = [0x11; 32];
    const KMS_SECRET: [u8; 32] = [0x22; 32];
    const NODE_SECRET: [u8; 32] = [0x33; 32];
    const SEAL_NONCE: [u8; NONCE_LEN] = [0x44; NONCE_LEN];
    const KEY_HEX: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    /// The KMS's v3 release of `plaintext` to `node` and `ml_kem`, sealed
    /// with `kms_secret`: the ML-KEM ciphertext and the sealed bytes.
    fn release(
        kms_secret: &[u8; 32],
        node: &EphemeralSealKey,
        ml_kem: &MlKemSealKey,
        plaintext: &[u8],
    ) -> (Vec<u8>, Vec<u8>) {
        seal_v3_for_test(
            kms_secret,
            node.public(),
            ml_kem.encapsulation_key(),
            &NONCE,
            PEER,
            SEAL_NONCE,
            plaintext,
        )
    }

    /// A proxy that answers get-key itself knows the node's one-time keys
    /// (they are in the request) but not the attested KMS's secret, so whatever
    /// it seals does not open against the transport key the node attested.
    #[test]
    fn a_key_sealed_by_anyone_but_the_attested_kms_does_not_open() {
        let node = EphemeralSealKey::from_secret_for_test(NODE_SECRET);
        let ml_kem = MlKemSealKey::generate().unwrap();
        let attested_kms = public_for_test(&KMS_SECRET);
        let (ct, forged) = release(&[0x55; 32], &node, &ml_kem, KEY_HEX.as_bytes());
        assert!(node
            .open_v3(
                &ml_kem,
                &attested_kms,
                &NONCE,
                PEER,
                &ct,
                &SEAL_NONCE,
                &forged
            )
            .is_err());
    }

    #[test]
    fn a_seal_bound_to_another_request_does_not_open() {
        let node = EphemeralSealKey::from_secret_for_test(NODE_SECRET);
        let ml_kem = MlKemSealKey::generate().unwrap();
        let kms_public = public_for_test(&KMS_SECRET);
        let (ct, sealed) = release(&KMS_SECRET, &node, &ml_kem, KEY_HEX.as_bytes());
        let open = |node: &EphemeralSealKey, nonce: &[u8; 32], peer: &str| {
            node.open_v3(&ml_kem, &kms_public, nonce, peer, &ct, &SEAL_NONCE, &sealed)
        };
        assert_eq!(
            open(&node, &NONCE, PEER).unwrap().as_slice(),
            KEY_HEX.as_bytes()
        );
        assert!(open(&node, &[0x12; 32], PEER).is_err(), "another challenge");
        assert!(
            open(&node, &NONCE, "12D3KooWOther").is_err(),
            "another peer"
        );
        let other = EphemeralSealKey::from_secret_for_test([0x66; 32]);
        assert!(open(&other, &NONCE, PEER).is_err(), "another X25519 key");
    }

    #[test]
    fn a_low_order_transport_key_is_refused() {
        let node = EphemeralSealKey::from_secret_for_test(NODE_SECRET);
        let ml_kem = MlKemSealKey::generate().unwrap();
        let (ct, _) = release(&KMS_SECRET, &node, &ml_kem, KEY_HEX.as_bytes());
        let err = node
            .open_v3(
                &ml_kem,
                &[0u8; 32],
                &NONCE,
                PEER,
                &ct,
                &SEAL_NONCE,
                &[0u8; 80],
            )
            .unwrap_err();
        assert!(err.to_string().contains("low-order"), "{err}");
    }

    /// The v3 vectors, repeated verbatim in mero-kms's
    /// `the_v3_wire_format_matches_the_published_vectors` and reproduced with
    /// Python's `cryptography` (X25519, HKDF, AESGCM). Only SHA-256 of the
    /// ML-KEM key and ciphertext enters the key, so the vector fixes them
    /// (`[0x88; 1568]`, `[0x99; 1568]`) and the ML-KEM secret (`[0xaa; 32]`);
    /// FIPS 203's own vectors pin ML-KEM itself.
    #[test]
    fn the_v3_wire_format_matches_the_published_vectors() {
        let kms_public = public_for_test(&KMS_SECRET);
        let node = EphemeralSealKey::from_secret_for_test(NODE_SECRET);
        assert_eq!(
            hex::encode(attest_binding_v2(
                &[0x77; 32],
                &kms_public,
                &[ROLLBACK_V1, PQ_V1]
            )),
            "238e9e16563ae0d2b2eab124895bfdb7b1d362e048058b84058650ad1e0a3d4d"
        );
        assert_eq!(
            hex::encode(request_binding_v3(node.public(), &EK_V3, PEER, Some(3))),
            "32ffe50877e0a52880917bd186d13426199420139a1f66e736ed5d51cac992cf"
        );
        assert_eq!(
            hex::encode(request_binding_v3(node.public(), &EK_V3, PEER, None)),
            "cb0bfc32426666f497dd516ae28f92745de13fcd55ea82cf4162f41423c04d11"
        );
        let shared = MontgomeryPoint(kms_public).mul_clamped(NODE_SECRET).0;
        let key = seal_key_v3_bytes(
            &shared,
            &SS_V3,
            &NONCE,
            &kms_public,
            node.public(),
            &EK_V3,
            &CT_V3,
            PEER,
        )
        .unwrap();
        assert_eq!(
            hex::encode(*key),
            "8ea7335ad9b36cfb0bafd5097a7a589507c2560ef69bd09ace121de6a9308f7b"
        );
        let sealed = seal_v3_with_secret_for_test(
            &KMS_SECRET,
            node.public(),
            &EK_V3,
            &CT_V3,
            &SS_V3,
            &NONCE,
            PEER,
            SEAL_NONCE,
            RECORD.as_bytes(),
        );
        assert_eq!(hex::encode(&sealed), SEALED_RECORD_V3_VECTOR);
    }

    /// A real ML-KEM-1024 exchange: the release opens for the key pair it was
    /// sealed to, and not with a changed ciphertext or another ML-KEM key.
    #[test]
    fn a_v3_release_opens_only_for_its_ml_kem_key_and_ciphertext() {
        let kms_public = public_for_test(&KMS_SECRET);
        let node = EphemeralSealKey::from_secret_for_test(NODE_SECRET);
        let ml_kem = MlKemSealKey::generate().unwrap();
        assert_eq!(
            ml_kem.encapsulation_key().len(),
            ML_KEM_ENCAPSULATION_KEY_LEN
        );
        let (ct, sealed) = seal_v3_for_test(
            &KMS_SECRET,
            node.public(),
            ml_kem.encapsulation_key(),
            &NONCE,
            PEER,
            SEAL_NONCE,
            KEY_HEX.as_bytes(),
        );
        let open = |ml_kem: &MlKemSealKey, ct: &[u8]| {
            node.open_v3(ml_kem, &kms_public, &NONCE, PEER, ct, &SEAL_NONCE, &sealed)
        };
        assert_eq!(open(&ml_kem, &ct).unwrap().as_slice(), KEY_HEX.as_bytes());
        let mut tampered = ct.clone();
        tampered[7] ^= 1;
        assert!(open(&ml_kem, &tampered).is_err(), "a changed ciphertext");
        assert!(open(&ml_kem, &ct[..100]).is_err(), "a short ciphertext");
        let other = MlKemSealKey::generate().unwrap();
        assert!(open(&other, &ct).is_err(), "another ML-KEM key");
    }

    const EK_V3: [u8; ML_KEM_ENCAPSULATION_KEY_LEN] = [0x88; ML_KEM_ENCAPSULATION_KEY_LEN];
    const CT_V3: [u8; ML_KEM_CIPHERTEXT_LEN] = [0x99; ML_KEM_CIPHERTEXT_LEN];
    const SS_V3: [u8; 32] = [0xaa; 32];
    const SEALED_RECORD_V3_VECTOR: &str = "511da8b3241795fd38a0016ae7824b6f6ece7e1e3934b0d00f6ddf283184f643\
        8def0e86298e506a455f888f940df9b78da8ca5452dc142b6760a9555db6b74b01933848c2c51bfe8f50f8791bb4fc6a\
        90025154e210ed7634022cdcc4c52a8dbedf8a695a9fd1d0cb36911e2d76c06373a27cbebea47f2bd7a4e0c5d9a84091\
        507aee2f047c2e54d989a63a66fa49ca8d8df679c15d4bd92b1399b7bd9304e1e4da20c34d2c41a9934c9aa55bf0c6ea\
        d691de40c992da7e90aaf8b52398dae60dd1e01bbf1bd3509f29f88df8989a44eb0621faa19ab885ab8fcee22a8a8bed\
        32cfed3d93c32281cf06f66298b2044beda68995dc78b375e444899527";

    const RECORD: &str = concat!(
        r#"{"keyHex":"00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff","#,
        r#""epoch":1,"generation":1,"mark":42,"sessionIdB64":"VVVVVVVVVVVVVVVVVVVVVQ==","#,
        r#""sessionKeyHex":"6666666666666666666666666666666666666666666666666666666666666666"}"#
    );
}
