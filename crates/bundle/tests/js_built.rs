//! A package mero-js packed with recipes opens through this crate: the signature verifies,
//! every digest matches, and each recipe reads back byte for byte.

use std::sync::Arc;

use calimero_bundle::VerifiedBundle;
use semver::Version;

const JS_BUILT: &[u8] =
    include_bytes!("../../../sdks/clients/mero-js/src/package/fixtures/js-built-recipes.mpk");

#[test]
fn a_package_mero_js_packed_with_recipes_verifies_and_reads_back() {
    let bundle = VerifiedBundle::open(Arc::from(JS_BUILT), &Version::new(1, 0, 0)).unwrap();
    let paths: Vec<_> = bundle
        .manifest()
        .recipes
        .iter()
        .map(|r| r.path.as_str())
        .collect();
    assert_eq!(paths, ["recipes/etl.yaml", "recipes/b.v2.yaml"]);
    let contents = bundle.contents().unwrap();
    let recipes: Vec<_> = contents
        .recipes
        .iter()
        .map(|(p, b)| (p.as_str(), &b[..]))
        .collect();
    assert_eq!(
        recipes,
        [
            ("recipes/etl.yaml", &b"name: etl\nsteps: []\n"[..]),
            ("recipes/b.v2.yaml", &b"name: b\n"[..]),
        ]
    );
    assert!(contents.wasm[0].compute.is_some());
}
