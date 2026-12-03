//! A package's recipes ride in the signed manifest like every artifact, and are never read as
//! anything but bytes.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::test_support::{
    artifact, bundle_of, manifest_json, open, refused, signed_bundle, signing_key,
};
use crate::{sign_manifest_json, MAX_RECIPES_PER_PACKAGE, MAX_RECIPE_BYTES};

/// A compute-only manifest (`compute.wasm`) declaring `recipes`.
fn manifest(recipes: Vec<Value>) -> Value {
    manifest_json(
        "com.example.recipes",
        json!({ "compute": artifact("compute.wasm", b"job"), "recipes": recipes }),
    )
}

/// The compute component and one recipe at `recipes/a.yaml`.
fn files(recipe: &[u8]) -> [(&str, &[u8]); 2] {
    [("compute.wasm", b"job"), ("recipes/a.yaml", recipe)]
}

#[test]
fn a_recipe_whose_hash_does_not_match_is_refused() {
    let err = refused(
        manifest(vec![artifact("recipes/a.yaml", b"a: 1")]),
        &files(b"a: 2"),
    );
    assert!(err.contains("recipes/a.yaml"), "{err}");
}

#[test]
fn a_recipe_changed_after_signing_is_refused() {
    let mut m = manifest(vec![artifact("recipes/a.yaml", b"a: 1")]);
    let _signer = sign_manifest_json(&mut m, &signing_key()).unwrap();
    m["recipes"][0]["hash"] = hex::encode(Sha256::digest(b"a: 2")).into();
    let data = bundle_of(&m, &files(b"a: 2"));
    assert!(open(data).is_err(), "the signature covers the recipe list");
}

#[test]
fn a_recipe_larger_than_its_declared_size_is_refused() {
    let big = vec![b'#'; 4096];
    let mut declared = artifact("recipes/a.yaml", &big);
    declared["size"] = 10.into();
    let err = refused(manifest(vec![declared]), &files(&big));
    assert!(err.contains("recipes/a.yaml"), "{err}");
}

#[test]
fn a_recipe_declared_far_over_any_cap_is_refused() {
    let mut declared = artifact("recipes/a.yaml", b"a: 1");
    declared["size"] = (64u64 * 1024 * 1024).into();
    let err = refused(manifest(vec![declared]), &files(b"a: 1"));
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
    let twice = vec![
        artifact("recipes/a.yaml", b"a: 1"),
        artifact("recipes/a.yaml", b"a: 1"),
    ];
    let err = refused(manifest(twice), &files(b"a: 1"));
    assert!(err.contains("recipes/a.yaml"), "{err}");
}

#[test]
fn a_bundle_ships_its_recipe_files() {
    let data = signed_bundle(
        manifest(vec![artifact("recipes/a.yaml", b"a: 1")]),
        &files(b"a: 1"),
    );
    let contents = open(data).unwrap().contents().unwrap();
    assert_eq!(contents.recipes.len(), 1);
    assert_eq!(contents.recipes[0].0, "recipes/a.yaml");
    assert_eq!(&*contents.recipes[0].1, b"a: 1");
}

#[test]
fn a_recipe_at_the_size_cap_is_taken_and_one_over_is_refused() {
    let at = vec![b'#'; MAX_RECIPE_BYTES as usize];
    let data = signed_bundle(manifest(vec![artifact("recipes/a.yaml", &at)]), &files(&at));
    assert!(open(data).unwrap().contents().is_ok());
    let over = vec![b'#'; MAX_RECIPE_BYTES as usize + 1];
    let err = refused(
        manifest(vec![artifact("recipes/a.yaml", &over)]),
        &files(&over),
    );
    assert!(err.contains("recipes/a.yaml"), "{err}");
}

#[test]
fn the_maximum_recipes_are_taken_and_one_more_is_refused() {
    let names: Vec<String> = (0..=MAX_RECIPES_PER_PACKAGE)
        .map(|i| format!("recipes/r{i}.yaml"))
        .collect();
    let declared = |n: usize| names[..n].iter().map(|p| artifact(p, b"x")).collect();
    let mut archive: Vec<(&str, &[u8])> = vec![("compute.wasm", b"job")];
    archive.extend(names.iter().map(|p| (p.as_str(), &b"x"[..])));

    let data = signed_bundle(manifest(declared(MAX_RECIPES_PER_PACKAGE)), &archive);
    assert!(open(data).unwrap().contents().is_ok());
    let err = refused(manifest(declared(MAX_RECIPES_PER_PACKAGE + 1)), &archive);
    assert!(err.contains("recipes"), "{err}");
}

/// A node before recipes reads the manifest as JSON it does not know a field of: the signature
/// covers the field and verifies, and the field is ignored.
#[test]
fn a_manifest_with_a_field_this_build_does_not_know_still_verifies() {
    let mut m = manifest(Vec::new());
    m["notYetInvented"] = json!([{ "path": "x", "hash": "00", "size": 1 }]);
    let data = signed_bundle(m, &[("compute.wasm", b"job")]);
    assert!(open(data).unwrap().contents().is_ok());
}
