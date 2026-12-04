//! What checking a session token costs a request: a token's hybrid (Ed25519 +
//! ML-DSA-65) verification, and a token answered from the verification cache
//! (`cache.rs`: its SHA-256 and a lookup), which every request after a token's
//! first pays.
#![allow(clippy::unwrap_used, reason = "a bench")]

use calimero_identity::cache::{Verified, VerifiedSessions};
use calimero_identity::hybrid::HybridKeyPair;
use calimero_identity::{b64url, mint_session, verify_session, SessionClaims};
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
    let pair = HybridKeyPair::from_seed(&[5; 32]);
    let public = pair.public_key().ed25519();
    let token = mint_session(&pair, &claims(&public));
    println!("token bytes: {}", token.len());
    let mut g = c.benchmark_group("session");
    let _ = g.bench_function("verify", |b| {
        b.iter(|| verify_session(pair.public_key(), &token, 1).unwrap());
    });
    let cache = VerifiedSessions::default();
    cache.insert(
        &token,
        Verified {
            claims: verify_session(pair.public_key(), &token, 1).unwrap(),
            key: public,
        },
        1,
    );
    let _ = g.bench_function("cached", |b| {
        b.iter(|| cache.get(&token, 1).unwrap());
    });
    g.finish();
}

criterion_group!(benches, sessions);
criterion_main!(benches);
