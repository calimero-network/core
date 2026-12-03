//! Fixtures the crate's tests share: manifests as JSON, artifacts, signed `.mpk` archives.

use std::sync::Arc;

use flate2::write::GzEncoder;
use flate2::Compression;
use semver::Version;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tar::{Builder, Header};

use crate::{sign_manifest_json, BundleArtifact, BundleManifest, VerifiedBundle};

/// The key every test bundle is signed with.
pub(crate) fn signing_key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[5; 32])
}

/// The fields every manifest needs, for `package`, plus `extra`'s.
pub(crate) fn manifest_json(package: &str, extra: Value) -> Value {
    merged(
        json!({
            "version": "1.0",
            "package": package,
            "appVersion": "1.0.0",
            "minRuntimeVersion": "0.1.0",
        }),
        extra,
    )
}

/// [`manifest_json`] read as a [`BundleManifest`].
pub(crate) fn manifest(package: &str, extra: Value) -> BundleManifest {
    serde_json::from_value(manifest_json(package, extra)).expect("the manifest parses")
}

/// `base` with `extra`'s top-level fields added or replaced.
pub(crate) fn merged(mut base: Value, extra: Value) -> Value {
    let Value::Object(extra) = extra else {
        panic!("extra fields are a JSON object, got {extra}");
    };
    base.as_object_mut()
        .expect("the base is a JSON object")
        .extend(extra);
    base
}

/// A manifest entry declaring `bytes` at `path`, with their real digest and size.
pub(crate) fn artifact(path: &str, bytes: &[u8]) -> Value {
    serde_json::to_value(BundleArtifact {
        path: path.to_owned(),
        hash: hex::encode(Sha256::digest(bytes)),
        size: bytes.len() as u64,
    })
    .expect("an artifact serializes")
}

/// A gzipped tar of `entries`, as a producer writes an `.mpk`.
pub(crate) fn pack(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    for (name, bytes) in entries {
        let mut header = Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, *bytes).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

/// An archive of `manifest`, as it stands, and `files`.
pub(crate) fn bundle_of(manifest: &Value, files: &[(&str, &[u8])]) -> Arc<[u8]> {
    let manifest = serde_json::to_vec(manifest).unwrap();
    let mut entries = vec![("manifest.json", manifest.as_slice())];
    entries.extend_from_slice(files);
    pack(&entries).into()
}

/// An archive of `manifest`, signed with [`signing_key`], and `files`.
pub(crate) fn signed_bundle(mut manifest: Value, files: &[(&str, &[u8])]) -> Arc<[u8]> {
    let _signer = sign_manifest_json(&mut manifest, &signing_key()).unwrap();
    bundle_of(&manifest, files)
}

/// Opens `data` on a 1.0.0 runtime.
pub(crate) fn open(data: Arc<[u8]>) -> eyre::Result<VerifiedBundle> {
    VerifiedBundle::open(data, &Version::new(1, 0, 0))
}

/// Why `manifest` and `files` are refused, by [`VerifiedBundle::open`] or by
/// [`VerifiedBundle::contents`]; panics when they are taken.
pub(crate) fn refused(manifest: Value, files: &[(&str, &[u8])]) -> String {
    let err = match open(signed_bundle(manifest, files)) {
        Err(e) => e,
        Ok(bundle) => bundle.contents().err().expect("the bundle is refused"),
    };
    format!("{err:#}")
}

/// Asserts the signature covers `field`: `manifest` verifies once signed, and no longer once
/// `field` is set to `changed`.
pub(crate) fn assert_signature_covers(mut manifest: Value, field: &str, changed: Value) {
    let _signer = sign_manifest_json(&mut manifest, &signing_key()).unwrap();
    assert!(crate::verify_manifest_signature(&manifest).is_ok());
    manifest[field] = changed;
    assert!(
        crate::verify_manifest_signature(&manifest).is_err(),
        "changing {field} breaks the signature"
    );
}
