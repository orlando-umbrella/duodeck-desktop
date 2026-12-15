//! Ed25519 signature verification (RFC 8032) for the signed plugin catalogue.
//!
//! The group arithmetic is curve25519-dalek's (already used for pairing), and the hash is SHA-512, so the
//! engine needs no extra crypto dependency. Only verification ships; the signing tool lives outside the
//! engine (`tools/sign-catalogue`) and reads its private key from the login keychain.
use curve25519_dalek::{
    edwards::{CompressedEdwardsY, EdwardsPoint},
    scalar::Scalar,
};
use sha2::{Digest, Sha512};

pub const PUBLIC_KEY_LEN: usize = 32;
pub const SIGNATURE_LEN: usize = 64;

/// `k = SHA-512(R || A || M) mod l`.
fn challenge(r: &[u8; 32], public_key: &[u8; 32], message: &[u8]) -> Scalar {
    let mut hash = Sha512::new();
    hash.update(r);
    hash.update(public_key);
    hash.update(message);
    let mut wide = [0u8; 64];
    wide.copy_from_slice(&hash.finalize());
    Scalar::from_bytes_mod_order_wide(&wide)
}

/// True when `signature` is a valid Ed25519 signature of `message` under `public_key`.
///
/// Rejects non-canonical `s` (signature malleability) and small-order keys or `R` points; checks
/// `[s]B == R + [k]A`.
pub fn verify(
    public_key: &[u8; PUBLIC_KEY_LEN],
    message: &[u8],
    signature: &[u8; SIGNATURE_LEN],
) -> bool {
    let Some(a) = CompressedEdwardsY(*public_key).decompress() else {
        return false;
    };
    if a.is_small_order() {
        return false;
    }
    let mut r_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&signature[..32]);
    let mut s_bytes = [0u8; 32];
    s_bytes.copy_from_slice(&signature[32..]);
    let Some(s) = Option::<Scalar>::from(Scalar::from_canonical_bytes(s_bytes)) else {
        return false;
    };
    let Some(r) = CompressedEdwardsY(r_bytes).decompress() else {
        return false;
    };
    if r.is_small_order() {
        return false;
    }
    let k = challenge(&r_bytes, public_key, message);
    // [s]B - [k]A must equal R.
    let check = EdwardsPoint::vartime_double_scalar_mul_basepoint(&k, &(-a), &s);
    check.compress().to_bytes() == r_bytes
}

/// Test-only signer (deterministic RFC 8032 signing from a 32-byte seed), so tests can make catalogues
/// signed by a throwaway key. The real key never touches the engine.
#[cfg(test)]
pub fn test_sign(seed: &[u8; 32], message: &[u8]) -> ([u8; PUBLIC_KEY_LEN], [u8; SIGNATURE_LEN]) {
    let expanded = Sha512::digest(seed);
    let mut scalar_bytes = [0u8; 32];
    scalar_bytes.copy_from_slice(&expanded[..32]);
    scalar_bytes[0] &= 248;
    scalar_bytes[31] &= 127;
    scalar_bytes[31] |= 64;
    let secret = Scalar::from_bytes_mod_order(scalar_bytes);
    let public_key = EdwardsPoint::mul_base(&secret).compress().to_bytes();
    let mut nonce_hash = Sha512::new();
    nonce_hash.update(&expanded[32..]);
    nonce_hash.update(message);
    let mut wide = [0u8; 64];
    wide.copy_from_slice(&nonce_hash.finalize());
    let nonce = Scalar::from_bytes_mod_order_wide(&wide);
    let r = EdwardsPoint::mul_base(&nonce).compress().to_bytes();
    let s = nonce + challenge(&r, &public_key, message) * secret;
    let mut signature = [0u8; SIGNATURE_LEN];
    signature[..32].copy_from_slice(&r);
    signature[32..].copy_from_slice(&s.to_bytes());
    (public_key, signature)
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
