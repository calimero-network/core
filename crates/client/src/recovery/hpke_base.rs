//! RFC 9180 HPKE in base mode for a KEM the `hpke` crate does not carry: the
//! key schedule (`LabeledExtract`, `LabeledExpand`, `suite_id = "HPKE" ||
//! kem_id || kdf_id || aead_id`) over a shared secret the KEM already made,
//! with HKDF-SHA256 and AES-256-GCM, and a single message (sequence 0).
//! Format 2 of the recovery disk seals with it under X-Wing
//! ([Recovery files](https://calimero-network.github.io/core/protocol/storage/#recovery-files)).
//!
//! The tests run RFC 9180's DHKEM(X25519, HKDF-SHA256) vectors through these
//! same functions.

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
use ring::hmac;
use zeroize::Zeroizing;

/// HKDF-SHA256.
const KDF_ID: u16 = 0x0001;
/// AES-256-GCM.
const AEAD_ID: u16 = 0x0002;
/// `Nk` of AES-256-GCM.
const KEY_BYTES: u16 = 32;
/// `Nn` of AES-GCM.
const NONCE_BYTES: u16 = 12;
/// `mode_base`.
const MODE_BASE: u8 = 0x00;

/// `"HPKE" || I2OSP(kem_id, 2) || I2OSP(kdf_id, 2) || I2OSP(aead_id, 2)`.
fn suite_id(kem_id: u16, aead_id: u16) -> Vec<u8> {
    let mut s = b"HPKE".to_vec();
    s.extend_from_slice(&kem_id.to_be_bytes());
    s.extend_from_slice(&KDF_ID.to_be_bytes());
    s.extend_from_slice(&aead_id.to_be_bytes());
    s
}

/// HKDF-Extract (RFC 5869): HMAC-SHA256 keyed by `salt` (32 zeros when empty).
fn extract(salt: &[u8], ikm: &[u8]) -> Zeroizing<[u8; 32]> {
    let zeros = [0; 32];
    let key = hmac::Key::new(
        hmac::HMAC_SHA256,
        if salt.is_empty() { &zeros } else { salt },
    );
    let mut out = Zeroizing::new([0; 32]);
    out.copy_from_slice(hmac::sign(&key, ikm).as_ref());
    out
}

/// HKDF-Expand (RFC 5869) to `length` bytes, at most 255 blocks.
fn expand(prk: &[u8], info: &[u8], length: usize) -> Zeroizing<Vec<u8>> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, prk);
    let mut out = Zeroizing::new(Vec::with_capacity(length));
    let mut previous: Vec<u8> = Vec::new();
    let mut counter = 1_u8;
    while out.len() < length {
        let mut ctx = hmac::Context::with_key(&key);
        ctx.update(&previous);
        ctx.update(info);
        ctx.update(&[counter]);
        previous = ctx.sign().as_ref().to_vec();
        let take = previous.len().min(length - out.len());
        out.extend_from_slice(&previous[..take]);
        counter = counter.wrapping_add(1);
    }
    out
}

/// `LabeledExtract(salt, label, ikm)`.
pub(super) fn labeled_extract(
    suite: &[u8],
    salt: &[u8],
    label: &[u8],
    ikm: &[u8],
) -> Zeroizing<[u8; 32]> {
    let mut labeled = Zeroizing::new(b"HPKE-v1".to_vec());
    labeled.extend_from_slice(suite);
    labeled.extend_from_slice(label);
    labeled.extend_from_slice(ikm);
    extract(salt, &labeled)
}

/// `LabeledExpand(prk, label, info, L)`.
pub(super) fn labeled_expand(
    suite: &[u8],
    prk: &[u8],
    label: &[u8],
    info: &[u8],
    length: u16,
) -> Zeroizing<Vec<u8>> {
    let mut labeled = length.to_be_bytes().to_vec();
    labeled.extend_from_slice(b"HPKE-v1");
    labeled.extend_from_slice(suite);
    labeled.extend_from_slice(label);
    labeled.extend_from_slice(info);
    expand(prk, &labeled, usize::from(length))
}

/// `KeyScheduleS`/`KeyScheduleR` in base mode (no PSK): the AEAD key
/// (`key_bytes` long) and base nonce for `shared_secret` and `info`.
fn key_schedule(
    kem_id: u16,
    aead_id: u16,
    key_bytes: u16,
    shared_secret: &[u8],
    info: &[u8],
) -> (Zeroizing<Vec<u8>>, [u8; 12]) {
    let suite = suite_id(kem_id, aead_id);
    let psk_id_hash = labeled_extract(&suite, b"", b"psk_id_hash", b"");
    let info_hash = labeled_extract(&suite, b"", b"info_hash", info);
    let mut context = vec![MODE_BASE];
    context.extend_from_slice(psk_id_hash.as_ref());
    context.extend_from_slice(info_hash.as_ref());
    let secret = labeled_extract(&suite, shared_secret, b"secret", b"");
    let key = labeled_expand(&suite, secret.as_ref(), b"key", &context, key_bytes);
    let mut nonce = [0; 12];
    nonce.copy_from_slice(&labeled_expand(
        &suite,
        secret.as_ref(),
        b"base_nonce",
        &context,
        NONCE_BYTES,
    ));
    (key, nonce)
}

/// The AES-256-GCM key and nonce of the one message a base-mode context of
/// `kem_id` seals (sequence 0, so the nonce is the base nonce).
fn aead(kem_id: u16, shared_secret: &[u8], info: &[u8]) -> (LessSafeKey, Nonce) {
    let (key, nonce) = key_schedule(kem_id, AEAD_ID, KEY_BYTES, shared_secret, info);
    // SAFETY: the schedule expands exactly AES-256's key length.
    let key = UnboundKey::new(&AES_256_GCM, &key).expect("a 32-byte AES-256 key");
    (LessSafeKey::new(key), Nonce::assume_unique_for_key(nonce))
}

/// `Seal(aad, pt)` of a base-mode context of `kem_id` over `shared_secret`
/// (`Encap` already ran): the ciphertext with its 16-byte tag.
pub(super) fn seal(
    kem_id: u16,
    shared_secret: &[u8],
    info: &[u8],
    aad: &[u8],
    plaintext: &[u8],
) -> Vec<u8> {
    let (key, nonce) = aead(kem_id, shared_secret, info);
    let mut out = plaintext.to_vec();
    // SAFETY: AES-GCM fails only past 2^36 bytes; a data key is 32.
    key.seal_in_place_append_tag(nonce, Aad::from(aad), &mut out)
        .expect("AES-256-GCM seals a short message");
    out
}

/// `Open(aad, ct)` of a base-mode context of `kem_id` over `shared_secret`
/// (`Decap` already ran); `None` when the tag does not hold.
pub(super) fn open(
    kem_id: u16,
    shared_secret: &[u8],
    info: &[u8],
    aad: &[u8],
    ciphertext: &[u8],
) -> Option<Zeroizing<Vec<u8>>> {
    let (key, nonce) = aead(kem_id, shared_secret, info);
    let mut buf = Zeroizing::new(ciphertext.to_vec());
    let plain = key.open_in_place(nonce, Aad::from(aad), &mut buf).ok()?;
    Some(Zeroizing::new(plain.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DHKEM(X25519, HKDF-SHA256)'s `kem_id`.
    const DHKEM_X25519: u16 = 0x0020;
    /// AES-128-GCM's `aead_id`, for RFC 9180 A.1's schedule.
    const AES_128_GCM_ID: u16 = 0x0001;

    fn h(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    /// DHKEM(X25519)'s `Decap`: `ExtractAndExpand(DH(skR, enc), enc || pkR)`,
    /// on the same labeled functions under the KEM's own suite id.
    fn dhkem_x25519_decap(sk_r: &[u8], enc: &[u8]) -> Zeroizing<Vec<u8>> {
        let sk: [u8; 32] = sk_r.try_into().unwrap();
        let sk = x25519_dalek::StaticSecret::from(sk);
        let pk_r = x25519_dalek::PublicKey::from(&sk);
        let pk_e: [u8; 32] = enc.try_into().unwrap();
        let dh = sk.diffie_hellman(&x25519_dalek::PublicKey::from(pk_e));
        let mut suite = b"KEM".to_vec();
        suite.extend_from_slice(&DHKEM_X25519.to_be_bytes());
        let eae_prk = labeled_extract(&suite, b"", b"eae_prk", dh.as_bytes());
        let mut kem_context = enc.to_vec();
        kem_context.extend_from_slice(pk_r.as_bytes());
        labeled_expand(&suite, eae_prk.as_ref(), b"shared_secret", &kem_context, 32)
    }

    /// RFC 9180 A.1 (DHKEM(X25519, HKDF-SHA256), HKDF-SHA256, AES-128-GCM,
    /// base mode): the KEM's shared secret, then the schedule's key and base
    /// nonce, from the recipient's key and `enc`.
    #[test]
    fn rfc_9180_a1_key_schedule() {
        let info = h("4f6465206f6e2061204772656369616e2055726e");
        let shared = dhkem_x25519_decap(
            &h("4612c550263fc8ad58375df3f557aac531d26850903e55a9f23f21d8534e8ac8"),
            &h("37fda3567bdbd628e88668c3c8d7e97d1d1253b6d4ea6d44c150f741f1bf4431"),
        );
        assert_eq!(
            hex::encode(&*shared),
            "fe0e18c9f024ce43799ae393c7e8fe8fce9d218875e8227b0187c04e7d2ea1fc"
        );
        let (key, nonce) = key_schedule(DHKEM_X25519, AES_128_GCM_ID, 16, &shared, &info);
        assert_eq!(hex::encode(&*key), "4531685d41d65f03dc48f6b8302c05b0");
        assert_eq!(hex::encode(nonce), "56d890e5accaaf011cff4b7d");
    }

    /// RFC 9180's published vector for the recovery disk's own suite
    /// (DHKEM(X25519, HKDF-SHA256), HKDF-SHA256, AES-256-GCM, base mode, the
    /// first encryption): `seal` and `open` as format 2 calls them.
    #[test]
    fn rfc_9180_aes_256_gcm_seal_and_open() {
        let info = h("4f6465206f6e2061204772656369616e2055726e");
        let shared = dhkem_x25519_decap(
            &h("497b4502664cfea5d5af0b39934dac72242a74f8480451e1aee7d6a53320333d"),
            &h("6c93e09869df3402d7bf231bf540fadd35cd56be14f97178f0954db94b7fc256"),
        );
        assert_eq!(
            hex::encode(&*shared),
            "3101c54c3a4f87439eaac080699ed9bbcc726ffe44e860c0424ccb7e3e2ead7b"
        );
        let aad = h("436f756e742d30");
        let pt = h("4265617574792069732074727574682c20747275746820626561757479");
        let ct = "e5d84cd531cfb583096e7cfa9641bd3079cf3a91cda813c52deb5f512be9931980a41de125a925cdad859d5b7a";
        assert_eq!(
            hex::encode(seal(DHKEM_X25519, &shared, &info, &aad, &pt)),
            ct
        );
        assert_eq!(
            open(DHKEM_X25519, &shared, &info, &aad, &h(ct)).as_deref(),
            Some(&pt)
        );
        let mut bad = h(ct);
        bad[0] ^= 1;
        assert!(open(DHKEM_X25519, &shared, &info, &aad, &bad).is_none());
    }
}
