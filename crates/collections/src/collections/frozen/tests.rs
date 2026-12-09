use super::*;
use crate::store::MemStore;

#[test]
fn insert_is_write_once_and_content_addressed() {
    let store = MemStore::new();
    let mut f: Frozen<String, CborSha256, MemStore> = Frozen::with_store("f", store.clone());
    let (h1, fresh) = f.insert(&"hello".into()).unwrap();
    assert!(fresh);
    assert_eq!(h1.len(), 64);
    assert_eq!(
        h1,
        Frozen::<String, CborSha256, MemStore>::hash_of(&"hello".into()).unwrap()
    );
    let writes = store.writes();
    assert_eq!(f.insert(&"hello".into()).unwrap(), (h1.clone(), false));
    assert_eq!(store.writes(), writes, "the same content writes nothing");
    assert_eq!(f.get(&h1).unwrap().as_deref(), Some("hello"));
    assert_eq!(f.get(&h1.to_uppercase()).unwrap().as_deref(), Some("hello"));
    assert!(f.contains(&h1).unwrap());
    let (h2, _) = f.insert(&"world".into()).unwrap();
    assert_ne!(h1, h2);
}

#[test]
fn the_default_hash_is_sha256_of_the_stored_cbor() {
    // "abc" as CBOR is 0x63 'a' 'b' 'c'.
    let expected: String = Sha256::digest(b"\x63abc")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        Frozen::<String, CborSha256, MemStore>::hash_of(&"abc".into()).unwrap(),
        expected
    );
}

#[test]
fn malformed_and_unknown_hashes_read_nothing() {
    let f: Frozen<String, CborSha256, MemStore> = Frozen::with_store("f", MemStore::new());
    assert_eq!(f.get("nothex").unwrap(), None);
    assert_eq!(f.get(&"zz".repeat(32)).unwrap(), None);
    assert_eq!(f.get(&"00".repeat(32)).unwrap(), None);
    assert!(!f.contains("").unwrap());
}

/// An app keeping v1's hashes: SHA-256 of the borsh encoding of a string.
struct BorshSha256;

impl ContentHash<String> for BorshSha256 {
    fn hash(value: &String) -> Result<[u8; 32], StorageError> {
        let mut hasher = Sha256::new();
        hasher.update((value.len() as u32).to_le_bytes());
        hasher.update(value.as_bytes());
        Ok(hasher.finalize().into())
    }
}

#[test]
fn a_custom_hash_addresses_the_value() {
    let mut f: Frozen<String, BorshSha256, MemStore> = Frozen::with_store("f", MemStore::new());
    let (hash, _) = f.insert(&"SomeFrozenString".into()).unwrap();
    assert_eq!(
        hash,
        "c8acd3c44a96324de12a82dd674aa1c93a635fbb76a852ae14363f9b1971beb1"
    );
}
