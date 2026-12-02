//! Wrapping a 32-byte secret: the AES-GCM helpers the node's job wraps share (a compute run's
//! noise seed). A file's data is not wrapped: files are not encrypted on their own.

use eyre::{bail, eyre, Result as EyreResult};
use ring::aead::{Aad, LessSafeKey, Nonce, AES_256_GCM, NONCE_LEN};
use zeroize::Zeroizing;

pub fn push_prefixed(info: &mut Vec<u8>, field: &str) -> EyreResult<()> {
    let len = u32::try_from(field.len()).map_err(|_| eyre!("an id is too long"))?;
    info.extend_from_slice(&len.to_be_bytes());
    info.extend_from_slice(field.as_bytes());
    Ok(())
}

/// `nonce || AES-256-GCM(key, secret)`.
pub fn seal(
    key: &LessSafeKey,
    nonce: [u8; NONCE_LEN],
    aad: &[u8],
    secret: &[u8; 32],
) -> EyreResult<Vec<u8>> {
    let mut sealed = Zeroizing::new(Vec::with_capacity(secret.len() + AES_256_GCM.tag_len()));
    sealed.extend_from_slice(secret);
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(aad),
        &mut *sealed,
    )
    .map_err(|_| eyre!("cannot wrap the key"))?;
    Ok([nonce.as_slice(), &sealed].concat())
}

/// Open what [`seal`] wrote.
pub fn open(key: &LessSafeKey, aad: &[u8], bytes: &[u8]) -> EyreResult<Zeroizing<[u8; 32]>> {
    if bytes.len() < NONCE_LEN {
        bail!("the wrapped key is truncated");
    }
    let (nonce, sealed) = bytes.split_at(NONCE_LEN);
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| eyre!("bad nonce"))?;
    let mut sealed = Zeroizing::new(sealed.to_vec());
    let plain = key
        .open_in_place(nonce, Aad::from(aad), &mut sealed)
        .map_err(|_| eyre!("the wrapped key does not open"))?;
    let key: [u8; 32] = (&*plain)
        .try_into()
        .map_err(|_| eyre!("the wrapped key has the wrong length"))?;
    Ok(Zeroizing::new(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::cipher;

    #[test]
    fn a_wrap_opens_under_its_key_and_aad_only() {
        let secret = [7; 32];
        let sealed = seal(&cipher(&[1; 32]), [2; NONCE_LEN], b"aad", &secret).unwrap();
        assert_eq!(*open(&cipher(&[1; 32]), b"aad", &sealed).unwrap(), secret);
        assert!(
            open(&cipher(&[9; 32]), b"aad", &sealed).is_err(),
            "another key"
        );
        assert!(
            open(&cipher(&[1; 32]), b"other", &sealed).is_err(),
            "another aad"
        );
        assert!(
            open(&cipher(&[1; 32]), b"aad", &sealed[..5]).is_err(),
            "truncated"
        );
    }

    #[test]
    fn ids_that_differ_only_in_where_they_split_get_different_prefixes() {
        let mut a = Vec::new();
        push_prefixed(&mut a, "ab").unwrap();
        push_prefixed(&mut a, "c").unwrap();
        let mut b = Vec::new();
        push_prefixed(&mut b, "a").unwrap();
        push_prefixed(&mut b, "bc").unwrap();
        assert_ne!(a, b);
    }
}
