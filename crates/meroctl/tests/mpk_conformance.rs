//! The `.mpk` conformance vectors in `crates/bundle/tests/conformance`: the generator that
//! rebuilds them with `meroctl app pack` and a fixed key, and the reader that holds each one
//! to its `<name>.expected.json` through the node's own `packages::verify`.
//! `CONFORMANCE_REGENERATE=1 cargo test -p meroctl --test mpk_conformance` rewrites the `.mpk` files.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use calimero_bundle::sign_manifest_json;
use serde_json::{json, Value};
use sha2::Digest;

type Files = BTreeMap<String, Vec<u8>>;

// The seed is public: these vectors prove the format, not a publisher.
const SEED: [u8; 32] = [0x42; 32];
const COMPONENT_HEADER: &[u8] = b"\0asm\x0d\0\x01\0";

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../bundle/tests/conformance")
}

fn key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&SEED)
}

/// A component holding only a `calimero:abi` section that declares `methods`.
fn component(methods: &[(&str, &str)]) -> Vec<u8> {
    let methods: serde_json::Map<String, Value> = methods
        .iter()
        .map(|(name, kind)| {
            (
                (*name).to_owned(),
                json!({ "kind": kind, "params": [], "returns": null }),
            )
        })
        .collect();
    let data = serde_json::to_vec(&json!({ "abiVersion": 1, "methods": methods })).unwrap();
    let mut section = vec![u8::try_from(calimero_app_abi::load::ABI_SECTION.len()).unwrap()];
    section.extend_from_slice(calimero_app_abi::load::ABI_SECTION.as_bytes());
    section.extend_from_slice(&data);
    let mut out = COMPONENT_HEADER.to_vec();
    out.push(0);
    let mut len = section.len();
    loop {
        let byte = u8::try_from(len & 0x7f).unwrap();
        len >>= 7;
        out.push(if len == 0 { byte } else { byte | 0x80 });
        if len == 0 {
            break;
        }
    }
    out.extend_from_slice(&section);
    out
}

fn untar(mpk: &[u8]) -> Files {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(mpk));
    tar.entries()
        .unwrap()
        .map(|e| {
            let mut e = e.unwrap();
            let name = e.path().unwrap().to_string_lossy().into_owned();
            let mut data = Vec::new();
            let _ = e.read_to_end(&mut data).unwrap();
            (name, data)
        })
        .collect()
}

/// An archive of `files`, written as `meroctl app pack` writes one.
fn retar(files: &Files) -> Vec<u8> {
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (name, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, data.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

fn manifest_of(files: &Files) -> Value {
    serde_json::from_slice(&files["manifest.json"]).unwrap()
}

/// `files` with `edit` applied to its manifest, signed again with the vectors' key.
fn resigned(mut files: Files, edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut manifest = manifest_of(&files);
    edit(&mut manifest);
    let _signer = sign_manifest_json(&mut manifest, &key()).unwrap();
    let _prev = files.insert(
        "manifest.json".into(),
        serde_json::to_vec(&manifest).unwrap(),
    );
    retar(&files)
}

/// `files` with `edit` applied to its manifest and the signature left as it was.
fn edited(mut files: Files, edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut manifest = manifest_of(&files);
    edit(&mut manifest);
    let _prev = files.insert(
        "manifest.json".into(),
        serde_json::to_vec(&manifest).unwrap(),
    );
    retar(&files)
}

struct Packer {
    work: tempfile::TempDir,
}

impl Packer {
    fn new() -> Self {
        let work = tempfile::tempdir().unwrap();
        let seed = URL_SAFE_NO_PAD.encode(SEED);
        let public = URL_SAFE_NO_PAD.encode(key().verifying_key().as_bytes());
        let signer = calimero_bundle::derive_signer_id_did_key(key().verifying_key().as_bytes());
        let key_file = work.path().join("key.json");
        std::fs::write(
            &key_file,
            json!({ "private_key": seed, "public_key": public, "signer_id": signer }).to_string(),
        )
        .unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(
            &key_file,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .unwrap();
        Self { work }
    }

    fn put(&self, name: &str, data: &[u8]) {
        let path = self.work.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, data).unwrap();
    }

    /// `meroctl app pack` for `package` with `args`; the packed files.
    fn pack(&self, package: &str, args: &[&str]) -> Files {
        let out = Command::new(env!("CARGO_BIN_EXE_meroctl"))
            .current_dir(self.work.path())
            .env("CALIMERO_HOME", self.work.path().join("home"))
            .args([
                "app",
                "pack",
                "--package",
                package,
                "--app-version",
                "1.0.0",
            ])
            .args(["--min-runtime-version", "0.1.0", "--key", "key.json"])
            .args(["--out", "out.mpk"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        untar(&std::fs::read(self.work.path().join("out.mpk")).unwrap())
    }
}

/// Every vector by name, rebuilt from nothing but this file and the fixed key.
fn vectors() -> BTreeMap<&'static str, Vec<u8>> {
    let p = Packer::new();
    p.put("app.wasm", &component(&[("put", "call"), ("get", "view")]));
    p.put(
        "app-job.wasm",
        &component(&[("put", "call"), ("summarize", "compute")]),
    );
    p.put("job.wasm", &component(&[("summarize", "compute")]));
    p.put("digest.yaml", b"name: digest\n");
    p.put("recipe.yaml", b"name: summarize-notes\n");
    p.put("dist/index.html", b"<!doctype html><title>app</title>");
    p.put("svc-a.wasm", &component(&[("put", "call")]));
    p.put("svc-b.wasm", &component(&[("get", "view")]));

    let app = p.pack("com.example.app", &["--wasm", "app.wasm"]);
    let app_compute = p.pack(
        "com.example.app-compute",
        &[
            "--wasm",
            "app-job.wasm",
            "--compute",
            "job.wasm",
            "--pipeline",
            "digest.yaml",
        ],
    );
    let module = p.pack(
        "com.example.module",
        &["--compute", "job.wasm", "--recipe", "recipe.yaml"],
    );
    let frontend = p.pack(
        "com.example.app-frontend",
        &["--wasm", "app.wasm", "--frontend", "dist"],
    );
    let manifest_only = || {
        let mut f = Files::new();
        let _prev = f.insert(
            "manifest.json".into(),
            serde_json::to_vec(&json!({
                "version": "1.0", "package": "com.example.empty", "appVersion": "1.0.0",
                "minRuntimeVersion": "0.1.0",
            }))
            .unwrap(),
        );
        f
    };

    let mut v = BTreeMap::new();
    let _prev = v.insert("app", retar(&app));
    let _prev = v.insert("app-compute", retar(&app_compute));
    let _prev = v.insert(
        "own-module",
        retar(&p.pack(
            "com.example.own-module",
            &["--compute", "job.wasm", "--pipeline", "digest.yaml"],
        )),
    );
    let _prev = v.insert("module", retar(&module));
    let _prev = v.insert(
        "pipelines-only",
        retar(&p.pack("com.example.pipelines", &["--pipeline", "digest.yaml"])),
    );
    let _prev = v.insert("app-frontend", retar(&frontend));
    let _prev = v.insert(
        "app-multi-service",
        retar(&p.pack(
            "com.example.services",
            &["--service", "a=svc-a.wasm", "--service", "b=svc-b.wasm"],
        )),
    );

    let _prev = v.insert("refuse-empty", resigned(manifest_only(), |_| {}));
    let _prev = v.insert(
        "refuse-frontend-only",
        resigned(frontend.clone(), |m| {
            let _gone = m.as_object_mut().unwrap().remove("wasm");
        }),
    );
    let mut tampered = app.clone();
    tampered.get_mut("app.wasm").unwrap().push(0);
    let _prev = v.insert("refuse-tampered-hash", retar(&tampered));
    let _prev = v.insert(
        "refuse-bad-signature",
        edited(app.clone(), |m| m["appVersion"] = json!("1.0.1")),
    );
    let _prev = v.insert(
        "refuse-unsigned",
        edited(app.clone(), |m| {
            let _gone = m.as_object_mut().unwrap().remove("signature");
        }),
    );
    let mut missing = app.clone();
    let _gone = missing.remove("app.wasm");
    let _prev = v.insert("refuse-missing-file", retar(&missing));
    let _prev = v.insert(
        "refuse-path-traversal",
        resigned(app.clone(), |m| m["wasm"]["path"] = json!("../app.wasm")),
    );
    let _prev = v.insert(
        "refuse-runtime-too-new",
        resigned(app.clone(), |m| m["minRuntimeVersion"] = json!("999.0.0")),
    );
    let mut renamed = module.clone();
    let recipe = renamed.remove("recipes/recipe.yaml").unwrap();
    let _prev = renamed.insert("recipes/Bad Name.yaml".into(), recipe);
    let _prev = v.insert(
        "refuse-bad-recipe-path",
        resigned(renamed, |m| {
            m["recipes"][0]["path"] = json!("recipes/Bad Name.yaml")
        }),
    );
    let mut many = p.pack("com.example.many", &["--pipeline", "digest.yaml"]);
    let extra: Vec<(String, Vec<u8>)> = (0..16)
        .map(|i| {
            (
                format!("pipelines/p{i}.yaml"),
                format!("name: p{i}\n").into_bytes(),
            )
        })
        .collect();
    let declared: Vec<Value> = extra
        .iter()
        .map(|(path, data)| {
            json!({ "path": path, "hash": hex::encode(sha2::Sha256::digest(data)), "size": data.len() })
        })
        .collect();
    many.extend(extra);
    let _prev = v.insert(
        "refuse-too-many-pipelines",
        resigned(many, |m| {
            m["pipelines"].as_array_mut().unwrap().extend(declared)
        }),
    );
    v
}

#[test]
fn the_committed_vectors_are_what_the_generator_writes() {
    let regenerate = std::env::var_os("CONFORMANCE_REGENERATE").is_some();
    let vectors = vectors();
    for (name, bytes) in &vectors {
        let path = dir().join(format!("{name}.mpk"));
        if regenerate {
            std::fs::File::create(&path)
                .unwrap()
                .write_all(bytes)
                .unwrap();
        }
        assert_eq!(
            std::fs::read(&path).ok().as_deref(),
            Some(bytes.as_slice()),
            "{name}.mpk is stale: CONFORMANCE_REGENERATE=1 cargo test -p meroctl --test mpk_conformance"
        );
    }
    let on_disk = |ext: &str| -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir())
            .unwrap()
            .filter_map(|e| {
                let f = e.unwrap().file_name().into_string().unwrap();
                f.strip_suffix(ext).map(str::to_owned)
            })
            .collect();
        names.sort();
        names
    };
    let generated: Vec<String> = vectors.keys().map(|n| (*n).to_owned()).collect();
    assert_eq!(
        on_disk(".mpk"),
        generated,
        "a vector without a generator, or the reverse"
    );
    assert_eq!(
        on_disk(".expected.json"),
        generated,
        "a vector without an expected file"
    );
}

/// The facts of an accepted package, in the shape of the expected files.
fn facts(pkg: &calimero_node::packages::VerifiedPackage) -> Value {
    let (bundle, services, recipes) = pkg;
    let manifest = bundle.manifest();
    let mut slots = Vec::new();
    let present = [
        (
            "wasm",
            manifest.wasm.is_some() || !services.iter().all(|s| s.wasm.is_none()),
        ),
        ("abi", manifest.abi.is_some()),
        ("compute", services.iter().any(|s| s.compute.is_some())),
        (
            "pipelines",
            services.iter().any(|s| !s.pipelines.is_empty()),
        ),
        ("recipes", !recipes.is_empty()),
        ("frontend", manifest.frontend.is_some()),
    ];
    for (slot, yes) in present {
        if yes {
            slots.push(slot);
        }
    }
    let stem = |path: &str| {
        Path::new(path)
            .file_stem()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    let mut compute_methods = Vec::new();
    for s in services {
        for bytes in s.compute.iter().chain(&s.wasm) {
            let abi = calimero_app_abi::load::wasm_abi(bytes).unwrap();
            for (name, m) in abi["methods"].as_object().unwrap() {
                if m["kind"] == "compute" && !compute_methods.contains(name) {
                    compute_methods.push(name.clone());
                }
            }
        }
    }
    compute_methods.sort();
    json!({
        "verdict": "accept",
        "package": manifest.package,
        "version": manifest.app_version,
        "signerId": bundle.signer_id(),
        "slots": slots,
        "services": manifest.service_names(),
        "pipelines": services.iter().flat_map(|s| s.pipelines.iter().map(|(p, _)| stem(p))).collect::<Vec<_>>(),
        "recipes": recipes.iter().map(|(p, _)| stem(p)).collect::<Vec<_>>(),
        "computeMethods": compute_methods,
    })
}

#[tokio::test]
async fn every_vector_reads_as_its_expected_file() {
    let mut seen = 0;
    for entry in std::fs::read_dir(dir()).unwrap() {
        let path = entry.unwrap().path();
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".mpk"))
        else {
            continue;
        };
        seen += 1;
        let expected: Value = serde_json::from_slice(
            &std::fs::read(dir().join(format!("{name}.expected.json"))).unwrap(),
        )
        .unwrap();
        let mpk: Arc<[u8]> = std::fs::read(&path).unwrap().into();
        match calimero_node::packages::verify(mpk).await {
            Ok(package) => assert_eq!(facts(&package), expected, "{name}"),
            Err(refusal) => {
                let got = format!("{}: {}", refusal.code, refusal.message);
                assert_eq!(expected["verdict"], "refuse", "{name} was refused: {got}");
                assert_eq!(
                    refusal.code,
                    expected["code"].as_str().unwrap(),
                    "{name}: {got}"
                );
                let reason = expected["reason"].as_str().unwrap();
                assert!(refusal.message.contains(reason), "{name}: {got}");
            }
        }
    }
    assert!(seen >= 17, "the vectors are missing: {seen}");
}
