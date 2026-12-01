//! A package's recipes ride in the signed manifest like every artifact, and are never read as
//! anything but bytes.

use std::sync::Arc;

use flate2::write::GzEncoder;
use flate2::Compression;
use semver::Version;
use sha2::{Digest, Sha256};
use tar::{Builder, Header};

use crate::{
    sign_manifest_json, BundleArtifact, VerifiedBundle, MAX_RECIPES_PER_PACKAGE, MAX_RECIPE_BYTES,
};

fn artifact(path: &str, bytes: &[u8]) -> serde_json::Value {
    serde_json::to_value(BundleArtifact {
        path: path.to_owned(),
        hash: hex::encode(Sha256::digest(bytes)),
        size: bytes.len() as u64,
    })
    .unwrap()
}

fn bundle(manifest: serde_json::Value, files: &[(&str, &[u8])]) -> Arc<[u8]> {
    let key = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
    let mut manifest = manifest;
    sign_manifest_json(&mut manifest, &key).unwrap();
    let manifest = serde_json::to_vec(&manifest).unwrap();
    let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    for (name, bytes) in std::iter::once(&("manifest.json", manifest.as_slice())).chain(files) {
        let mut header = Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, *bytes).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap().into()
}

fn manifest(recipes: Vec<serde_json::Value>) -> serde_json::Value {
    serde_json::json!({
        "version": "1.0",
        "package": "com.example.recipes",
        "appVersion": "1.0.0",
        "minRuntimeVersion": "0.1.0",
        "compute": artifact("compute.wasm", b"job"),
        "recipes": recipes,
    })
}

fn open(data: Arc<[u8]>) -> eyre::Result<VerifiedBundle> {
    VerifiedBundle::open(data, &Version::new(1, 0, 0))
}

fn refused(manifest: serde_json::Value, files: &[(&str, &[u8])]) -> String {
    let opened = open(bundle(manifest, files));
    let err = match opened {
        Err(e) => e,
        Ok(b) => b.contents().err().expect("the bundle is refused"),
    };
    format!("{err:#}")
}

#[test]
fn a_recipe_whose_hash_does_not_match_is_refused() {
    let err = refused(
        manifest(vec![artifact("recipes/a.yaml", b"a: 1")]),
        &[("compute.wasm", b"job"), ("recipes/a.yaml", b"a: 2")],
    );
    assert!(err.contains("recipes/a.yaml"), "{err}");
}

#[test]
fn a_recipe_changed_after_signing_is_refused() {
    let mut m = manifest(vec![artifact("recipes/a.yaml", b"a: 1")]);
    let key = ed25519_dalek::SigningKey::from_bytes(&[5; 32]);
    sign_manifest_json(&mut m, &key).unwrap();
    m["recipes"][0]["hash"] = hex::encode(Sha256::digest(b"a: 2")).into();
    let tar = {
        let manifest = serde_json::to_vec(&m).unwrap();
        let mut tar = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
        for (name, bytes) in [
            ("manifest.json", manifest.as_slice()),
            ("compute.wasm", b"job"),
            ("recipes/a.yaml", b"a: 2"),
        ] {
            let mut header = Header::new_gnu();
            header.set_path(name).unwrap();
            header.set_size(bytes.len() as u64);
            header.set_cksum();
            tar.append(&header, bytes).unwrap();
        }
        Arc::<[u8]>::from(tar.into_inner().unwrap().finish().unwrap())
    };
    assert!(open(tar).is_err(), "the signature covers the recipe list");
}

#[test]
fn a_recipe_larger_than_its_declared_size_is_refused() {
    let big = vec![b'#'; 4096];
    let mut declared = artifact("recipes/a.yaml", &big);
    declared["size"] = 10.into();
    let err = refused(
        manifest(vec![declared]),
        &[("compute.wasm", b"job"), ("recipes/a.yaml", &big)],
    );
    assert!(err.contains("recipes/a.yaml"), "{err}");
}

#[test]
fn a_recipe_declared_far_over_any_cap_is_refused() {
    let mut declared = artifact("recipes/a.yaml", b"a: 1");
    declared["size"] = (64u64 * 1024 * 1024).into();
    let err = refused(
        manifest(vec![declared]),
        &[("compute.wasm", b"job"), ("recipes/a.yaml", b"a: 1")],
    );
    assert!(err.contains("recipe"), "{err}");
}

#[test]
fn far_more_recipes_than_any_package_needs_are_refused() {
    let many = (0..1000)
        .map(|i| artifact(&format!("recipes/r{i}.yaml"), b"x"))
        .collect();
    let err = refused(manifest(many), &[("compute.wasm", b"job")]);
    assert!(err.contains("recipes"), "{err}");
}

#[test]
fn a_recipe_path_outside_recipes_or_climbing_out_is_refused() {
    for path in [
        "recipes/../escape.yaml",
        "../recipes/a.yaml",
        "/recipes/a.yaml",
        "pipelines/a.yaml",
        "recipes/sub/a.yaml",
        "recipes/a.txt",
        "recipes/.yaml",
    ] {
        let err = refused(
            manifest(vec![artifact(path, b"a: 1")]),
            &[("compute.wasm", b"job")],
        );
        assert!(err.contains("recipe"), "{path}: {err}");
    }
}

#[test]
fn two_recipes_of_one_name_are_refused() {
    let err = refused(
        manifest(vec![
            artifact("recipes/a.yaml", b"a: 1"),
            artifact("recipes/a.yaml", b"a: 1"),
        ]),
        &[("compute.wasm", b"job"), ("recipes/a.yaml", b"a: 1")],
    );
    assert!(err.contains("recipes/a.yaml"), "{err}");
}
#[test]
fn a_bundle_ships_its_recipe_files() {
    let data = bundle(
        manifest(vec![artifact("recipes/a.yaml", b"a: 1")]),
        &[("compute.wasm", b"job"), ("recipes/a.yaml", b"a: 1")],
    );
    let contents = open(data).unwrap().contents().unwrap();
    assert_eq!(contents.recipes.len(), 1);
    assert_eq!(contents.recipes[0].0, "recipes/a.yaml");
    assert_eq!(&*contents.recipes[0].1, b"a: 1");
}

#[test]
fn a_recipe_at_the_size_cap_is_taken_and_one_over_is_refused() {
    let at = vec![b'#'; MAX_RECIPE_BYTES as usize];
    let data = bundle(
        manifest(vec![artifact("recipes/a.yaml", &at)]),
        &[("compute.wasm", b"job"), ("recipes/a.yaml", &at)],
    );
    assert!(open(data).unwrap().contents().is_ok());
    let over = vec![b'#'; MAX_RECIPE_BYTES as usize + 1];
    let err = refused(
        manifest(vec![artifact("recipes/a.yaml", &over)]),
        &[("compute.wasm", b"job"), ("recipes/a.yaml", &over)],
    );
    assert!(err.contains("recipes/a.yaml"), "{err}");
}

#[test]
fn the_maximum_recipes_are_taken_and_one_more_is_refused() {
    let named = |n: usize| {
        (0..n)
            .map(|i| artifact(&format!("recipes/r{i}.yaml"), b"x"))
            .collect::<Vec<_>>()
    };
    let files: Vec<(String, &[u8])> = (0..=MAX_RECIPES_PER_PACKAGE)
        .map(|i| (format!("recipes/r{i}.yaml"), &b"x"[..]))
        .collect();
    let mut tar_files: Vec<(&str, &[u8])> = vec![("compute.wasm", b"job")];
    tar_files.extend(files.iter().map(|(n, b)| (n.as_str(), *b)));
    let data = bundle(manifest(named(MAX_RECIPES_PER_PACKAGE)), &tar_files);
    assert!(open(data).unwrap().contents().is_ok());
    let err = refused(manifest(named(MAX_RECIPES_PER_PACKAGE + 1)), &tar_files);
    assert!(err.contains("recipes"), "{err}");
}

/// A node before recipes reads the manifest as JSON it does not know a field of: the signature
/// covers the field and verifies, and the field is ignored.
#[test]
fn a_manifest_with_a_field_this_build_does_not_know_still_verifies() {
    let mut m = manifest(Vec::new());
    m["notYetInvented"] = serde_json::json!([{ "path": "x", "hash": "00", "size": 1 }]);
    let data = bundle(m, &[("compute.wasm", b"job")]);
    assert!(open(data).unwrap().contents().is_ok());
}
