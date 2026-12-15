//! Ed25519 signature verification (RFC 8032) for the signed plugin catalogue, through the audited
//! `ed25519-dalek` crate. `verify_strict` refuses small-order (weak) keys and `R` points and
//! non-canonical `s` (malleable signatures). Only verification ships; the signing tool lives outside the
//! engine (`tools/sign-catalogue`) and reads its private key from the login keychain.
use ed25519_dalek::{Signature, VerifyingKey};

pub const PUBLIC_KEY_LEN: usize = ed25519_dalek::PUBLIC_KEY_LENGTH;
pub const SIGNATURE_LEN: usize = ed25519_dalek::SIGNATURE_LENGTH;

/// True when `signature` is a valid Ed25519 signature of `message` under `public_key`.
pub fn verify(
    public_key: &[u8; PUBLIC_KEY_LEN],
    message: &[u8],
    signature: &[u8; SIGNATURE_LEN],
) -> bool {
    let Ok(key) = VerifyingKey::from_bytes(public_key) else {
        return false;
    };
    key.verify_strict(message, &Signature::from_bytes(signature))
        .is_ok()
}

/// Test-only signer (deterministic RFC 8032 signing from a 32-byte seed), so tests can make catalogues
/// signed by a throwaway key. The real key never touches the engine.
#[cfg(test)]
pub fn test_sign(seed: &[u8; 32], message: &[u8]) -> ([u8; PUBLIC_KEY_LEN], [u8; SIGNATURE_LEN]) {
    use ed25519_dalek::{Signer, SigningKey};
    let key = SigningKey::from_bytes(seed);
    (key.verifying_key().to_bytes(), key.sign(message).to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex<const N: usize>(s: &str) -> [u8; N] {
        hex::decode(s).unwrap().try_into().unwrap()
    }

    const SEED: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
    const PUBLIC: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";

    #[test]
    fn rfc8032_test_1_verifies() {
        let signature = unhex::<64>(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        );
        assert!(verify(&unhex(PUBLIC), b"", &signature));
    }

    #[test]
    fn rfc8032_tests_2_and_3_verify_and_sign_identically() {
        for (seed, public, message, signature) in [
            (
                "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
                "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
                "72",
                "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
            ),
            (
                "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
                "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
                "af82",
                "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
            ),
        ] {
            let message = hex::decode(message).unwrap();
            let signature = unhex::<64>(signature);
            assert!(verify(&unhex(public), &message, &signature));
            assert_eq!(
                test_sign(&unhex(seed), &message),
                (unhex(public), signature)
            );
        }
    }

    #[test]
    fn matches_openssl_on_a_message() {
        // `openssl pkeyutl -sign -rawin` with the RFC 8032 test-1 seed over "DuoDeck catalogue".
        let signature = unhex::<64>(
            "81da9d293a13db78202ab39a69a4874b8de4d673a590430837d4bce03d493ef47c4fb11a7483d82759abe91f72931cb21f06861ff681fff52c278b506453d204",
        );
        assert!(verify(&unhex(PUBLIC), b"DuoDeck catalogue", &signature));
        let (public_key, ours) = test_sign(&unhex(SEED), b"DuoDeck catalogue");
        assert_eq!(public_key, unhex::<32>(PUBLIC));
        assert_eq!(ours, signature);
    }

    #[test]
    fn rejects_tampering_wrong_key_and_malleable_s() {
        let (public_key, signature) = test_sign(&[7; 32], b"catalogue bytes");
        assert!(verify(&public_key, b"catalogue bytes", &signature));
        assert!(!verify(&public_key, b"catalogue bytez", &signature));
        let (other_key, _) = test_sign(&[8; 32], b"x");
        assert!(!verify(&other_key, b"catalogue bytes", &signature));
        let mut flipped = signature;
        flipped[5] ^= 1;
        assert!(!verify(&public_key, b"catalogue bytes", &flipped));
        // s + l is the same scalar but not canonical: refused.
        const L: [u8; 32] = [
            0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9,
            0xde, 0x14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
        ];
        let mut malleable = signature;
        let mut carry = 0u16;
        for (i, l) in L.iter().enumerate() {
            let sum = malleable[32 + i] as u16 + *l as u16 + carry;
            malleable[32 + i] = sum as u8;
            carry = sum >> 8;
        }
        assert!(!verify(&public_key, b"catalogue bytes", &malleable));
        // The identity point as a key (small order) is refused.
        let mut identity = [0u8; 32];
        identity[0] = 1;
        assert!(!verify(&identity, b"catalogue bytes", &signature));
    }
}
