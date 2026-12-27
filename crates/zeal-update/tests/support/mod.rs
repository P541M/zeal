#![allow(dead_code)]

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use sha2::{Digest, Sha256};

pub struct TestKeyPair {
    pkcs8: Vec<u8>,
    pub public_base64: String,
    pub private_base64: String,
}

impl TestKeyPair {
    pub fn generate() -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("generate pkcs8");
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("parse pkcs8");
        let public_base64 = STANDARD.encode(pair.public_key().as_ref());
        let private_base64 = STANDARD.encode(pkcs8.as_ref());
        Self {
            pkcs8: pkcs8.as_ref().to_vec(),
            public_base64,
            private_base64,
        }
    }

    pub fn sign_base64(&self, data: &[u8]) -> String {
        let pair = Ed25519KeyPair::from_pkcs8(&self.pkcs8).expect("parse pkcs8");
        let sig = pair.sign(data);
        STANDARD.encode(sig.as_ref())
    }

    pub fn release_key(&self) -> zeal_update::ReleaseKey {
        zeal_update::ReleaseKey::from_base64(&self.public_base64).expect("valid test release key")
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn sample_manifest_bytes(
    version: &str,
    target: &str,
    file: &str,
    size: u64,
    sha256: &str,
) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schema": 1,
        "version": version,
        "published": "2027-01-15",
        "artifacts": [
            {
                "target": target,
                "file": file,
                "size": size,
                "sha256": sha256,
            }
        ]
    }))
    .expect("serialize manifest")
}
