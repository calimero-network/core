//! What checking a session token costs a request: a `v2` token's Ed25519
//! verification, a `v3` token's hybrid (Ed25519 + ML-DSA-65) verification,
//! and a `v3` token answered from the verification cache (`cache.rs`: its
//! SHA-256 and a lookup), which every request after a token's first pays.
#![allow(clippy::unwrap_used, reason = "a bench")]

use calimero_identity::cache::{Verified, VerifiedSessions};
use calimero_identity::hybrid::HybridKeyPair;
use calimero_identity::{
    b64url, mint_session, mint_session_v3, session_public, verify_session, IssuerKeys,
    SessionClaims, TokenVersion,
};
use criterion::{criterion_group, criterion_main, Criterion};

fn claims(key: &[u8; 32]) -> SessionClaims {
    SessionClaims {
        account: b64url(&[9; 32]),
        session: b64url(&[8; 16]),
        expires_at: u64::MAX,
        passkey: Some(b64url(&[7; 32])),
        app: None,
        origin: None,
        registration: String::new(),
        node: 3,
        key: b64url(key),
    }
}

fn sessions(c: &mut Criterion) {
    let seed = [5; 32];
    let pair = HybridKeyPair::from_seed(&seed);
    let public = session_public(&seed);
    let keys = IssuerKeys {
        ed25519: &public,
        hybrid: Some(pair.public_key()),
    };
    let v2 = mint_session(&seed, &claims(&public));
    let v3 = mint_session_v3(&pair, &claims(&public));
    println!("token bytes: v2 {}, v3 {}", v2.len(), v3.len());
    let mut g = c.benchmark_group("session");
    let _ = g.bench_function("v2 verify", |b| {
        b.iter(|| verify_session(keys, &v2, 1).unwrap());
    });
    let _ = g.bench_function("v3 verify", |b| {
        b.iter(|| verify_session(keys, &v3, 1).unwrap());
    });
    let cache = VerifiedSessions::default();
    cache.insert(
        &v3,
        Verified {
            claims: verify_session(keys, &v3, 1).unwrap(),
            version: TokenVersion::V3,
            key: public,
        },
        1,
    );
    let _ = g.bench_function("v3 cached", |b| {
        b.iter(|| cache.get(&v3, 1).unwrap());
    });
    g.finish();
}

criterion_group!(benches, sessions);
criterion_main!(benches);
