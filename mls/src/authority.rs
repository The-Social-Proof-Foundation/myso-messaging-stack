//! A device's MLS **authority key**: ML-DSA-65 (FIPS 204), registered on-chain in
//! `mls_device_registry`. It is the transaction sender for `rotate` / `revoke_by_device` (address
//! `blake2b256(0x07 || public key)`), so it keeps authorizing once the network requires
//! post-quantum signatures, and it signs v2 device certificates (pure ML-DSA-65, empty context).
//! Only the 32-byte FIPS 204 seed is stored.

use libcrux_ml_dsa::ml_dsa_65::{self, MLDSA65KeyPair, MLDSA65Signature, MLDSA65VerificationKey};

use crate::{MlsError, Result};

pub const AUTHORITY_SEED_LENGTH: usize = 32;
pub const AUTHORITY_PUBLIC_KEY_LENGTH: usize = 1952;
pub const AUTHORITY_SIGNATURE_LENGTH: usize = 3309;

pub struct AuthorityKey {
    keypair: MLDSA65KeyPair,
}

impl AuthorityKey {
    /// The key for a 32-byte FIPS 204 seed (the same key CryptoKit, noble and fastcrypto derive).
    pub fn from_seed(seed: &[u8]) -> Result<Self> {
        let seed: [u8; AUTHORITY_SEED_LENGTH] = seed
            .try_into()
            .map_err(|_| MlsError::Protocol("authority seed must be 32 bytes".into()))?;
        Ok(Self { keypair: ml_dsa_65::generate_key_pair(seed) })
    }

    pub fn public_key(&self) -> Vec<u8> {
        self.keypair.verification_key.as_slice().to_vec()
    }

    /// Hedged (randomized) pure ML-DSA-65 signature, empty context.
    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        let mut randomness = [0u8; 32];
        getrandom::getrandom(&mut randomness).map_err(|e| MlsError::Protocol(e.to_string()))?;
        let signature = ml_dsa_65::sign(&self.keypair.signing_key, message, b"", randomness)
            .map_err(|e| MlsError::Protocol(format!("{e:?}")))?;
        Ok(signature.as_slice().to_vec())
    }
}

/// Pure ML-DSA-65 verification (empty context) of `signature` by `public_key` over `message`.
pub fn verify_authority_signature(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let (Ok(key), Ok(sig)) = (
        <[u8; AUTHORITY_PUBLIC_KEY_LENGTH]>::try_from(public_key),
        <[u8; AUTHORITY_SIGNATURE_LENGTH]>::try_from(signature),
    ) else {
        return false;
    };
    ml_dsa_65::verify(&MLDSA65VerificationKey::new(key), message, b"", &MLDSA65Signature::new(sig)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shared with myso-keys (Rust), the TS SDK, the Swift kit and the salt service.
    const VECTORS: &str = include_str!("testdata/pq-social-account-vectors.json");
    /// A signature made by the TS SDK (noble) with the vector key over a raw UTF-8 message.
    const TS_SIGNATURE: &str = include_str!("testdata/ts-mldsa65-raw-signature.json");

    fn field(json: &str, path: &[&str]) -> String {
        let mut value: serde_json::Value = serde_json::from_str(json).unwrap();
        for key in path {
            value = value[*key].clone();
        }
        value.as_str().unwrap().to_string()
    }

    #[test]
    fn seed_derives_the_shared_vector_key() {
        let seed = hex::decode(field(VECTORS, &["phrase", "seedHex"])).unwrap();
        let key = AuthorityKey::from_seed(&seed).unwrap();
        assert_eq!(hex::encode(key.public_key()), field(VECTORS, &["phrase", "publicKeyHex"]));
        assert!(AuthorityKey::from_seed(&seed[..31]).is_err());
    }

    #[test]
    fn signs_and_verifies() {
        let key = AuthorityKey::from_seed(&[7u8; 32]).unwrap();
        let signature = key.sign(b"certificate").unwrap();
        assert_eq!(signature.len(), AUTHORITY_SIGNATURE_LENGTH);
        assert!(verify_authority_signature(&key.public_key(), b"certificate", &signature));
        assert!(!verify_authority_signature(&key.public_key(), b"other", &signature));
        let other = AuthorityKey::from_seed(&[8u8; 32]).unwrap();
        assert!(!verify_authority_signature(&other.public_key(), b"certificate", &signature));
        assert!(!verify_authority_signature(&key.public_key()[..32], b"certificate", &signature));
    }

    /// TS (noble) and CryptoKit sign pure ML-DSA-65 with an empty context too.
    #[test]
    fn verifies_a_typescript_signature() {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(field(TS_SIGNATURE, &["signature"]))
            .unwrap();
        assert_eq!(bytes[0], 0x07);
        let signature = &bytes[1..1 + AUTHORITY_SIGNATURE_LENGTH];
        let public_key = &bytes[1 + AUTHORITY_SIGNATURE_LENGTH..];
        assert_eq!(hex::encode(public_key), field(VECTORS, &["phrase", "publicKeyHex"]));
        assert!(verify_authority_signature(public_key, field(TS_SIGNATURE, &["message"]).as_bytes(), signature));
    }
}
