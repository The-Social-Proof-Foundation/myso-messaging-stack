//! Multisig sender authentication for relayer requests.
//!
//! A social account is a 1-of-2 multisig of {zkLogin, phrase Ed25519 key}. No single key derives
//! its address, so clients send the full serialized multisig signature (flag `0x03`) with
//! `public_key` set to just `03`.
//!
//! Verification:
//! 1. Parse the signature; it must be a multisig with exactly one member signature.
//! 2. The multisig public key must hash to the claimed `sender_address`.
//! 3. The one member must carry the whole threshold.
//! 4. An Ed25519 member signature is verified locally. A zkLogin member signature goes through
//!    [`super::zklogin`] against the member's own zkLogin address, which also checks that the
//!    proof's identifier is that member.
//!
//! Per-message signatures are then checked against the member key that signed the request (the
//! phrase key, or the zkLogin proof's ephemeral key), as for plain and zkLogin senders.

use std::borrow::Cow;

use myso_crypto::{MySoVerifier, UserSignatureVerifier};
use myso_sdk_types::{
    MultisigMemberPublicKey, MultisigMemberSignature, PersonalMessage, SimpleSignature,
    UserSignature,
};

use super::schemes::SignatureScheme;
use super::types::AuthError;
use super::zklogin;

/// `public_key` / scheme flag clients send for a multisig-signed request.
pub const MULTISIG_FLAG: u8 = 0x03;

/// Which multisig member signed, and the key per-message signatures are checked against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultisigSender {
    /// Index of the signing member in the multisig public key.
    pub member_index: u8,
    pub scheme: SignatureScheme,
    /// The member's Ed25519 key, or the zkLogin proof's ephemeral key.
    pub public_key: Vec<u8>,
    /// BCS of the multisig public key (`MultiSigPublicKey`); it hashes to the sender address.
    pub multisig_public_key: Vec<u8>,
}

/// Authenticates `claimed_sender` for `message` signed by the serialized multisig `signature`.
pub async fn verify(
    message: &[u8],
    signature: &[u8],
    claimed_sender: &str,
) -> Result<MultisigSender, AuthError> {
    let parsed = UserSignature::from_bytes(signature).map_err(|e| {
        AuthError::InvalidSignatureFormat(format!("Failed to parse multisig signature: {e}"))
    })?;
    let UserSignature::Multisig(multisig) = parsed else {
        return Err(AuthError::InvalidSignatureFormat(
            "Expected a multisig signature".to_string(),
        ));
    };

    let committee = multisig.committee();
    if !committee.is_valid() {
        return Err(AuthError::InvalidSignatureFormat(
            "Invalid multisig public key".to_string(),
        ));
    }

    let sender = claimed_sender.trim().to_ascii_lowercase();
    let derived = committee.derive_address().to_string();
    if !derived.eq_ignore_ascii_case(&sender) {
        return Err(AuthError::AddressMismatch {
            expected: derived,
            got: sender,
        });
    }

    let [member_signature] = multisig.signatures() else {
        return Err(AuthError::InvalidSignatureFormat(format!(
            "Expected exactly one multisig member signature, got {}",
            multisig.signatures().len()
        )));
    };
    let bitmap = multisig.bitmap();
    if bitmap.count_ones() != 1 {
        return Err(AuthError::InvalidSignatureFormat(
            "Multisig bitmap must name exactly one member".to_string(),
        ));
    }
    let member_index = bitmap.trailing_zeros() as u8;
    let member = committee
        .members()
        .get(member_index as usize)
        .ok_or_else(|| {
            AuthError::InvalidSignatureFormat("Multisig bitmap names no member".to_string())
        })?;
    if u16::from(member.weight()) < committee.threshold() {
        return Err(AuthError::SignatureVerificationFailed(
            "Multisig member weight is below the threshold".to_string(),
        ));
    }

    let (scheme, public_key) = match (member.public_key(), member_signature) {
        (MultisigMemberPublicKey::Ed25519(public_key), MultisigMemberSignature::Ed25519(sig)) => {
            let simple = UserSignature::Simple(SimpleSignature::Ed25519 {
                signature: *sig,
                public_key: *public_key,
            });
            UserSignatureVerifier::default()
                .verify_personal_message(&PersonalMessage(Cow::Borrowed(message)), &simple)
                .map_err(|e| AuthError::SignatureVerificationFailed(e.to_string()))?;
            (SignatureScheme::Ed25519, public_key.as_bytes().to_vec())
        }
        (MultisigMemberPublicKey::ZkLogin(identifier), MultisigMemberSignature::ZkLogin(auth)) => {
            let member_address = identifier.derive_address_padded().to_string();
            let serialized = UserSignature::ZkLogin(auth.clone()).to_bytes();
            let ephemeral = zklogin::shared()
                .verify(message, &serialized, &member_address)
                .await?;
            (ephemeral.scheme, ephemeral.ephemeral_public_key)
        }
        _ => {
            return Err(AuthError::InvalidSignatureFormat(
                "Multisig members must be Ed25519 or zkLogin, signed with the matching scheme"
                    .to_string(),
            ))
        }
    };

    let multisig_public_key = bcs::to_bytes(committee).map_err(|e| {
        AuthError::InvalidSignatureFormat(format!("Failed to encode multisig public key: {e}"))
    })?;

    Ok(MultisigSender {
        member_index,
        scheme,
        public_key,
        multisig_public_key,
    })
}

/// Stored message key for a multisig sender:
/// `03 || member index (u8) || signing key (flag || bytes) || BCS(MultiSigPublicKey)`.
///
/// Clients accept the message when the multisig key hashes to the sender and, for an Ed25519
/// member, the signing key is that member's key and the message signature verifies.
pub fn stored_public_key(sender: &MultisigSender) -> Vec<u8> {
    let mut out =
        Vec::with_capacity(3 + sender.public_key.len() + sender.multisig_public_key.len());
    out.push(MULTISIG_FLAG);
    out.push(sender.member_index);
    out.push(sender.scheme.flag());
    out.extend_from_slice(&sender.public_key);
    out.extend_from_slice(&sender.multisig_public_key);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use myso_crypto::ed25519::Ed25519PrivateKey;
    use myso_crypto::MySoSigner;
    use myso_sdk_types::{
        Bn254FieldElement, MultisigAggregatedSignature, MultisigCommittee, MultisigMember,
        ZkLoginPublicIdentifier,
    };

    fn phrase_key(seed: u8) -> Ed25519PrivateKey {
        Ed25519PrivateKey::new([seed; 32])
    }

    /// The social account shape: zkLogin member first, phrase member second, 1-of-2.
    fn social_committee(phrase: &Ed25519PrivateKey) -> MultisigCommittee {
        let zk = ZkLoginPublicIdentifier::new(
            "https://accounts.google.com".to_string(),
            Bn254FieldElement::from_str_radix_10(
                "13322897930163218532266430409510394316985274769125667290600321564259466511711",
            )
            .unwrap(),
        )
        .unwrap();
        MultisigCommittee::new(
            vec![
                MultisigMember::new(MultisigMemberPublicKey::ZkLogin(zk), 1),
                MultisigMember::new(MultisigMemberPublicKey::Ed25519(phrase.public_key()), 1),
            ],
            1,
        )
    }

    fn sign_as_phrase_member(
        committee: &MultisigCommittee,
        phrase: &Ed25519PrivateKey,
        message: &[u8],
    ) -> Vec<u8> {
        let UserSignature::Simple(SimpleSignature::Ed25519 { signature, .. }) = phrase
            .sign_personal_message(&PersonalMessage(Cow::Borrowed(message)))
            .unwrap()
        else {
            panic!("ed25519 key signs ed25519");
        };
        UserSignature::Multisig(MultisigAggregatedSignature::new(
            committee.clone(),
            vec![MultisigMemberSignature::Ed25519(signature)],
            0b10,
        ))
        .to_bytes()
    }

    #[tokio::test]
    async fn shared_vector_address() {
        // Same vector as the TS and Swift SDKs (`social-account-vectors.json`).
        let vector_pk =
            hex::decode("656bc488c55e1264da1112f803da8e0a8f3b9988a9fdaa0c6fde7f5caa811c35")
                .unwrap();
        let committee = MultisigCommittee::new(
            vec![
                social_committee(&phrase_key(1)).members()[0].clone(),
                MultisigMember::new(
                    MultisigMemberPublicKey::Ed25519(myso_sdk_types::Ed25519PublicKey::new(
                        vector_pk.try_into().unwrap(),
                    )),
                    1,
                ),
            ],
            1,
        );
        assert_eq!(
            committee.derive_address().to_string(),
            "0xb29a3a15f189ee65ac7d500827338e7191247762da96c9d8411f735c3fb8ebbc"
        );
        assert_eq!(
            hex::encode(bcs::to_bytes(&committee).unwrap()),
            "02033c1b68747470733a2f2f6163636f756e74732e676f6f676c652e636f6d1d747e3579b5351c1861c5577041701c9583ad29d2d7826b4ed499020896855f0100656bc488c55e1264da1112f803da8e0a8f3b9988a9fdaa0c6fde7f5caa811c35010100"
        );
    }

    #[tokio::test]
    async fn phrase_member_resolves_to_account() {
        let phrase = phrase_key(7);
        let committee = social_committee(&phrase);
        let address = committee.derive_address().to_string();
        let sig = sign_as_phrase_member(&committee, &phrase, b"request");

        let sender = verify(b"request", &sig, &address).await.unwrap();
        assert_eq!(sender.member_index, 1);
        assert_eq!(sender.scheme, SignatureScheme::Ed25519);
        assert_eq!(sender.public_key, phrase.public_key().as_bytes().to_vec());
        assert_eq!(
            sender.multisig_public_key,
            bcs::to_bytes(&committee).unwrap()
        );

        let stored = stored_public_key(&sender);
        assert_eq!(stored[0], MULTISIG_FLAG);
        assert_eq!(stored[1], 1);
        assert_eq!(stored[2], 0x00);
        assert_eq!(&stored[3..35], phrase.public_key().as_bytes());
        assert_eq!(&stored[35..], bcs::to_bytes(&committee).unwrap().as_slice());
    }

    #[tokio::test]
    async fn wrong_sender_is_rejected() {
        let phrase = phrase_key(7);
        let committee = social_committee(&phrase);
        let sig = sign_as_phrase_member(&committee, &phrase, b"request");
        // The phrase key's own address is not the account.
        let own = phrase.public_key().derive_address().to_string();
        assert!(matches!(
            verify(b"request", &sig, &own).await,
            Err(AuthError::AddressMismatch { .. })
        ));
    }

    #[tokio::test]
    async fn wrong_message_is_rejected() {
        let phrase = phrase_key(7);
        let committee = social_committee(&phrase);
        let address = committee.derive_address().to_string();
        let sig = sign_as_phrase_member(&committee, &phrase, b"request");
        assert!(matches!(
            verify(b"other", &sig, &address).await,
            Err(AuthError::SignatureVerificationFailed(_))
        ));
    }

    #[tokio::test]
    async fn signature_from_a_non_member_is_rejected() {
        let phrase = phrase_key(7);
        let committee = social_committee(&phrase);
        let address = committee.derive_address().to_string();
        // A different key signs but the bitmap claims the phrase member.
        let sig = sign_as_phrase_member(&committee, &phrase_key(8), b"request");
        assert!(matches!(
            verify(b"request", &sig, &address).await,
            Err(AuthError::SignatureVerificationFailed(_))
        ));
    }

    #[tokio::test]
    async fn scheme_mismatch_is_rejected() {
        let phrase = phrase_key(7);
        let committee = social_committee(&phrase);
        let address = committee.derive_address().to_string();
        let UserSignature::Simple(SimpleSignature::Ed25519 { signature, .. }) = phrase
            .sign_personal_message(&PersonalMessage(Cow::Borrowed(b"request")))
            .unwrap()
        else {
            panic!();
        };
        // An Ed25519 signature claimed for the zkLogin member (bit 0).
        let sig = UserSignature::Multisig(MultisigAggregatedSignature::new(
            committee,
            vec![MultisigMemberSignature::Ed25519(signature)],
            0b01,
        ))
        .to_bytes();
        assert!(matches!(
            verify(b"request", &sig, &address).await,
            Err(AuthError::InvalidSignatureFormat(_))
        ));
    }

    #[tokio::test]
    async fn plain_signature_is_rejected() {
        let phrase = phrase_key(7);
        let plain = phrase
            .sign_personal_message(&PersonalMessage(Cow::Borrowed(b"request")))
            .unwrap()
            .to_bytes();
        assert!(matches!(
            verify(b"request", &plain, "0x1").await,
            Err(AuthError::InvalidSignatureFormat(_))
        ));
    }
}
