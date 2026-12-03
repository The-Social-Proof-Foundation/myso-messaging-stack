//! ML-KEM-768 for hybrid messaging data keys.
//!
//! The boxed form is `share XOR shared_secret` (32 bytes) followed by the
//! 1088-byte ciphertext, matching `encapsulateShare` in the TypeScript SDK.
//! Libcrux is the same FIPS 203 implementation family OpenMLS uses for the
//! hybrid ciphersuite.

use libcrux_ml_kem::mlkem768::{
    self, MlKem768Ciphertext, MlKem768PrivateKey, MlKem768PublicKey,
};
use libcrux_ml_kem::{KEY_GENERATION_SEED_SIZE, SHARED_SECRET_SIZE};

pub const PUBLIC_KEY_LEN: usize = 1184;
pub const SECRET_KEY_LEN: usize = 2400;
pub const CIPHERTEXT_LEN: usize = 1088;

fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    getrandom::getrandom(&mut bytes).map_err(|error| error.to_string())?;
    Ok(bytes)
}

/// `(secret_key, public_key)`.
pub fn generate() -> Result<(Vec<u8>, Vec<u8>), String> {
    let seed = random_bytes::<KEY_GENERATION_SEED_SIZE>()?;
    let pair = mlkem768::generate_key_pair(seed);
    Ok((pair.sk().to_vec(), pair.pk().to_vec()))
}

/// Box `share` (32 bytes) to `public_key`.
pub fn encapsulate(public_key: &[u8], share: &[u8]) -> Result<Vec<u8>, String> {
    if public_key.len() != PUBLIC_KEY_LEN {
        return Err("ML-KEM-768 public key must be 1184 bytes.".into());
    }
    if share.len() != 32 {
        return Err("shareB must be 32 bytes.".into());
    }
    let key = MlKem768PublicKey::try_from(public_key).map_err(|_| "ML-KEM-768 public key is invalid.")?;
    let randomness = random_bytes::<SHARED_SECRET_SIZE>()?;
    let (ciphertext, shared_secret) = mlkem768::encapsulate(&key, randomness);
    let ct = ciphertext.as_ref();
    let ss = shared_secret.as_ref();
    let mut out = vec![0u8; 32 + ct.len()];
    for i in 0..32 {
        out[i] = share[i] ^ ss[i];
    }
    out[32..].copy_from_slice(ct);
    Ok(out)
}

/// Recover share B from a box produced by [`encapsulate`].
pub fn decapsulate(secret_key: &[u8], boxed: &[u8]) -> Result<Vec<u8>, String> {
    if secret_key.len() != SECRET_KEY_LEN {
        return Err("ML-KEM-768 secret key must be 2400 bytes.".into());
    }
    if boxed.len() != 32 + CIPHERTEXT_LEN {
        return Err("Hybrid encapsulation has the wrong length.".into());
    }
    let key = MlKem768PrivateKey::try_from(secret_key).map_err(|_| "ML-KEM-768 secret key is invalid.")?;
    let ciphertext = MlKem768Ciphertext::try_from(&boxed[32..]).map_err(|_| "ML-KEM ciphertext is invalid.")?;
    let shared_secret = mlkem768::decapsulate(&key, &ciphertext);
    let ss = shared_secret.as_ref();
    let mut share = vec![0u8; 32];
    for i in 0..32 {
        share[i] = boxed[i] ^ ss[i];
    }
    Ok(share)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encapsulate_round_trips_and_rejects_a_flipped_ciphertext() {
        let (secret, public_key) = generate().unwrap();
        let share = [7u8; 32];
        let boxed = encapsulate(&public_key, &share).unwrap();
        assert_eq!(decapsulate(&secret, &boxed).unwrap(), share);
        let mut flipped = boxed.clone();
        flipped[40] ^= 1;
        assert_ne!(decapsulate(&secret, &flipped).unwrap(), share);
    }
}
