//! CPace (draft-irtf-cfrg-cpace-21), cipher suite CPACE-RISTR255-SHA512, initiator-responder mode, with
//! explicit key confirmation as in section 10.4 of the draft. The group arithmetic is curve25519-dalek's
//! ristretto255 (RFC 9496) and the hashes are RustCrypto's SHA-512 / HMAC / ChaCha20-Poly1305; this file
//! only composes them as the draft specifies and is checked against the draft's own test vectors.
//!
//! DuoDeck binds confirmation-code pairing with it (docs/PROTOCOL.md "Pairing by confirmation code"): the
//! phone is the initiator A, the engine the responder B, the password is the 6-digit code and the channel
//! identifier carries the certificate fingerprint, so the two sides agree only if they used the same code
//! and the phone saw the engine's own certificate.
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit,
    aead::{Aead, Payload},
};
use curve25519_dalek::{
    ristretto::{CompressedRistretto, RistrettoPoint},
    scalar::Scalar,
    traits::IsIdentity,
};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha512};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const DSI: &[u8] = b"CPaceRistretto255";
/// SHA-512 input block size (H.s_in_bytes).
const BLOCK: usize = 128;
/// Domain label at the start of DuoDeck's channel identifier; bump it with any change to the exchange.
pub const PAIRING_LABEL: &[u8] = b"DuoDeck pair v2";

/// LEB128 length prefix followed by the data.
fn prepend_len(out: &mut Vec<u8>, data: &[u8]) {
    let mut length = data.len();
    loop {
        if length < 128 {
            out.push(length as u8);
        } else {
            out.push((length as u8 & 0x7f) | 0x80);
        }
        length >>= 7;
        if length == 0 {
            break;
        }
    }
    out.extend_from_slice(data);
}

pub fn lv_cat(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        prepend_len(&mut out, part);
    }
    out
}

fn generator_string(prs: &[u8], ci: &[u8], sid: &[u8]) -> Vec<u8> {
    let len = |s: &[u8]| lv_cat(&[s]).len();
    let zpad = BLOCK.saturating_sub(1 + len(prs) + len(DSI));
    lv_cat(&[DSI, prs, &vec![0; zpad], ci, sid])
}

pub fn generator(prs: &[u8], ci: &[u8], sid: &[u8]) -> RistrettoPoint {
    let hash: [u8; 64] = Sha512::digest(generator_string(prs, ci, sid)).into();
    RistrettoPoint::from_uniform_bytes(&hash)
}

/// 32 random bytes with the bits above the group size (252) cleared, read little-endian (draft 8.3).
pub fn sample_scalar() -> Scalar {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the OS random source failed");
    bytes[31] &= 0x0f;
    let scalar = Scalar::from_bytes_mod_order(bytes);
    bytes.zeroize();
    scalar
}

pub fn scalar_mult(y: &Scalar, g: &RistrettoPoint) -> [u8; 32] {
    (y * g).compress().to_bytes()
}

/// `G.scalar_mult_vfy`: None when `x` does not decode or the product is the neutral element (abort).
pub fn scalar_mult_vfy(y: &Scalar, x: &[u8]) -> Option<[u8; 32]> {
    let point = CompressedRistretto::from_slice(x).ok()?.decompress()?;
    let product = y * point;
    (!product.is_identity()).then(|| product.compress().to_bytes())
}

/// ISK = H(lv_cat(DSI || "_ISK", sid, K) || transcript_ir(Ya, ADa, Yb, ADb)).
pub fn isk(
    sid: &[u8],
    k: &[u8; 32],
    ya: &[u8; 32],
    ada: &[u8],
    yb: &[u8; 32],
    adb: &[u8],
) -> [u8; 64] {
    let mut h = Sha512::new();
    h.update(Zeroizing::new(lv_cat(&[b"CPaceRistretto255_ISK", sid, k])));
    h.update(lv_cat(&[ya, ada]));
    h.update(lv_cat(&[yb, adb]));
    h.finalize().into()
}

/// Keys derived from one CPace run. Only the engine and the phone that typed the right code, while
/// talking to the engine's certificate, hold them.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct Keys {
    mac_key: [u8; 32],
    token_key: [u8; 32],
}
impl Keys {
    pub fn new(sid: &[u8], isk: &[u8; 64]) -> Self {
        let first32 = |label: &[u8]| -> [u8; 32] {
            let mut h = Sha512::new();
            h.update(label);
            h.update(sid);
            h.update(isk);
            let full = Zeroizing::new(<[u8; 64]>::from(h.finalize()));
            full[..32].try_into().unwrap()
        };
        Keys {
            // Deliberate deviation from draft-21 section 10.4, which uses the full 64-byte
            // H.hash(b"CPaceMac" || sid || ISK): we keep the first 32 bytes, the key length
            // libsodium's crypto_auth_hmacsha512 takes. A uniform 256-bit HMAC-SHA512 key loses no
            // strength; other CPace implementations must truncate the same way to interoperate.
            mac_key: first32(b"CPaceMac"),
            token_key: first32(b"DuoDeckToken"),
        }
    }
    fn mac(&self, y: &[u8; 32], ad: &[u8]) -> Hmac<Sha512> {
        let mut mac = <Hmac<Sha512> as Mac>::new_from_slice(&self.mac_key)
            .expect("HMAC takes any key length");
        mac.update(&lv_cat(&[y, ad]));
        mac
    }
    /// The key-confirmation tag of the party that sent `y` with `ad`: HMAC-SHA512(mac_key, lv_cat(Y, AD)).
    pub fn tag(&self, y: &[u8; 32], ad: &[u8]) -> [u8; 64] {
        self.mac(y, ad).finalize().into_bytes().into()
    }
    /// Constant-time check of the other side's tag.
    pub fn verify(&self, y: &[u8; 32], ad: &[u8], tag: &[u8]) -> bool {
        self.mac(y, ad).verify_slice(tag).is_ok()
    }
    /// The long-lived token sealed with ChaCha20-Poly1305 under a key used for this one message only
    /// (so the all-zero nonce is safe); `ad` is the device id.
    pub fn seal(&self, ad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        ChaCha20Poly1305::new((&self.token_key).into())
            .encrypt(
                &[0u8; 12].into(),
                Payload {
                    msg: plaintext,
                    aad: ad,
                },
            )
            .expect("sealing a short token cannot fail")
    }
    #[cfg(test)]
    pub fn open(&self, ad: &[u8], sealed: &[u8]) -> Option<Vec<u8>> {
        ChaCha20Poly1305::new((&self.token_key).into())
            .decrypt(
                &[0u8; 12].into(),
                Payload {
                    msg: sealed,
                    aad: ad,
                },
            )
            .ok()
    }
}

/// CI = lv_cat("DuoDeck pair v2", certificate SHA-256 (32 raw bytes), phone device id).
pub fn pairing_ci(fingerprint: &[u8; 32], device_id: &str) -> Vec<u8> {
    lv_cat(&[PAIRING_LABEL, fingerprint, device_id.as_bytes()])
}

/// The engine's half of one exchange: what it sends back and what it keeps to check the phone's tag.
/// ADa is the phone's device name, ADb is empty.
pub struct Responded {
    pub yb: [u8; 32],
    pub tag_b: [u8; 64],
    pub ya: [u8; 32],
    pub ada: Vec<u8>,
    pub keys: Keys,
}
impl Responded {
    /// The phone's tag over (Ya, ADa), in constant time.
    pub fn verify_a(&self, tag: &[u8]) -> bool {
        self.keys.verify(&self.ya, &self.ada, tag)
    }
}

/// Responder B: from the phone's `Ya` and `ADa`, with the code shown on the Mac. None when `Ya` is not
/// a valid non-neutral element (the protocol aborts).
pub fn respond(
    prs: &[u8],
    ci: &[u8],
    sid: &[u8],
    ya: &[u8],
    ada: &[u8],
    yb_scalar: &Scalar,
) -> Option<Responded> {
    let ya: [u8; 32] = ya.try_into().ok()?;
    let yb = scalar_mult(yb_scalar, &generator(prs, ci, sid));
    let k = Zeroizing::new(scalar_mult_vfy(yb_scalar, &ya)?);
    let isk = Zeroizing::new(isk(sid, &k, &ya, ada, &yb, b""));
    let keys = Keys::new(sid, &isk);
    Some(Responded {
        yb,
        tag_b: keys.tag(&yb, b""),
        ya,
        ada: ada.to_vec(),
        keys,
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn unhex(s: &str) -> Vec<u8> {
        hex::decode(s.split_whitespace().collect::<String>()).unwrap()
    }
    fn scalar(s: &str) -> Scalar {
        Scalar::from_bytes_mod_order(unhex(s).try_into().unwrap())
    }

    /// Initiator A, as the phone runs it; used by the tests and the MITM simulation.
    pub struct Initiator {
        pub ya: [u8; 32],
        pub ada: Vec<u8>,
        y: Scalar,
        sid: Vec<u8>,
    }
    impl Initiator {
        pub fn start(prs: &[u8], ci: &[u8], sid: &[u8], ada: &[u8], y: Scalar) -> Self {
            Initiator {
                ya: scalar_mult(&y, &generator(prs, ci, sid)),
                ada: ada.to_vec(),
                y,
                sid: sid.to_vec(),
            }
        }
        /// The phone's own tag over (Ya, ADa).
        pub fn tag(&self, keys: &Keys) -> [u8; 64] {
            keys.tag(&self.ya, &self.ada)
        }
        /// Keys after checking B's tag; None on an invalid `Yb` or a tag that does not verify.
        pub fn finish(&self, yb: &[u8], tag_b: &[u8]) -> Option<Keys> {
            let yb: [u8; 32] = yb.try_into().ok()?;
            let k = scalar_mult_vfy(&self.y, &yb)?;
            let keys = Keys::new(
                &self.sid,
                &isk(&self.sid, &k, &self.ya, &self.ada, &yb, b""),
            );
            keys.verify(&yb, b"", tag_b).then_some(keys)
        }
    }

    #[test]
    fn string_utilities_match_the_draft() {
        assert_eq!(lv_cat(&[b""]), unhex("00"));
        assert_eq!(lv_cat(&[b"1234"]), unhex("0431323334"));
        let long: Vec<u8> = (0..128).collect();
        assert_eq!(&lv_cat(&[&long])[..2], &[0x80, 0x01]);
        assert_eq!(
            lv_cat(&[b"1234", b"5", b"", b"678"]),
            unhex("043132333401350003363738")
        );
    }

    /// Appendix B.3 of draft-irtf-cfrg-cpace-21 (ristretto255, SHA-512).
    #[test]
    fn ristretto255_sha512_vectors_from_the_draft() {
        let prs = b"Password";
        let ci = unhex("0b415f696e69746961746f720b425f726573706f6e646572");
        let sid = unhex("7e4b4791d6a8ef019b936c79fb7f2c57");
        assert_eq!(
            generator_string(prs, &ci, &sid),
            unhex(
                "11435061636552697374726574746f3235350850617373776f726464
                 00000000000000000000000000000000000000000000000000000000
                 00000000000000000000000000000000000000000000000000000000
                 00000000000000000000000000000000000000000000000000000000
                 00000000000000000000000000000000180b415f696e69746961746f
                 720b425f726573706f6e646572107e4b4791d6a8ef019b936c79fb7f
                 2c57"
            )
        );
        let g = generator(prs, &ci, &sid);
        assert_eq!(
            g.compress().to_bytes().to_vec(),
            unhex("222b6b195fe84b1652badb6f6a3ae3d24341e7306967f0b8115b40d5698c7e56")
        );
        let ya = scalar("da3d23700a9e5699258aef94dc060dfda5ebb61f02a5ea77fad53f4ff0976d08");
        let yb = scalar("d2316b454718c35362d83d69df6320f38578ed5984651435e2949762d900b80d");
        let ya_pub = scalar_mult(&ya, &g);
        let yb_pub = scalar_mult(&yb, &g);
        assert_eq!(
            ya_pub.to_vec(),
            unhex("d6bac480f2c386c394efc7c47adb9925dcd2630b64f240c50f8d0eec482b9157")
        );
        assert_eq!(
            yb_pub.to_vec(),
            unhex("3ea7e0b19560d7c0b0f5734f63b955286dfa8232b5ebe63324e2d9e7433f7258")
        );
        let k = scalar_mult_vfy(&ya, &yb_pub).unwrap();
        assert_eq!(scalar_mult_vfy(&yb, &ya_pub).unwrap(), k);
        assert_eq!(
            k.to_vec(),
            unhex("80b69a8a76457ab6a4d7f887a4bf6b55a2f80ac19c333f917a05fc9887c8b40f")
        );
        assert_eq!(
            isk(&sid, &k, &ya_pub, b"ADa", &yb_pub, b"ADb").to_vec(),
            unhex(
                "b69effbf61b51d56401c0f65601abe428de8206feaaf0e32198896dc
                 ae7b35cd2b38950a39dfd5d4a79164614c2984f7daa460b588c1e80c
                 3fa2068af7900447"
            )
        );
    }

    #[test]
    fn invalid_and_neutral_points_abort() {
        let s = scalar("7cd0e075fa7955ba52c02759a6c90dbbfc10e6d40aea8d283e407d88cf538a05");
        let valid = unhex("2c3c6b8c4f3800e7aef6864025b4ed79bd599117e427c41bd47d93d654b4a51c");
        assert_eq!(
            scalar_mult_vfy(&s, &valid).unwrap().to_vec(),
            unhex("7c13645fe790a468f62c39beb7388e541d8405d1ade69d1778c5fe3e7f6b600e")
        );
        let invalid = unhex("2b3c6b8c4f3800e7aef6864025b4ed79bd599117e427c41bd47d93d654b4a51c");
        assert!(scalar_mult_vfy(&s, &invalid).is_none());
        assert!(scalar_mult_vfy(&s, &[0; 32]).is_none());
        assert!(scalar_mult_vfy(&s, &[1; 31]).is_none());
        assert!(respond(b"123456", b"ci", b"sid", &[0; 32], b"", &s).is_none());
    }

    #[test]
    fn sampled_scalars_fit_the_group_size() {
        for _ in 0..64 {
            assert!(sample_scalar().to_bytes()[31] < 0x10);
        }
        assert_ne!(sample_scalar(), sample_scalar());
    }

    /// The exchange both implementations must reproduce byte for byte: docs/cpace-test-vectors.json.
    /// The app's unit tests check the same file's values.
    #[test]
    fn duodeck_pairing_vector() {
        let v: serde_json::Value =
            serde_json::from_str(include_str!("../../docs/cpace-test-vectors.json")).unwrap();
        let v = &v["pairing"];
        let s = |k: &str| v[k].as_str().unwrap().to_owned();
        let fingerprint: [u8; 32] = unhex(&s("fingerprint")).try_into().unwrap();
        let ci = pairing_ci(&fingerprint, &s("deviceId"));
        assert_eq!(ci, unhex(&s("ci")));
        let sid = s("requestId").into_bytes();
        let code = s("code").into_bytes();
        assert_eq!(
            generator(&code, &ci, &sid).compress().to_bytes().to_vec(),
            unhex(&s("generator"))
        );
        let name = s("deviceName").into_bytes();
        let a = Initiator::start(&code, &ci, &sid, &name, scalar(&s("yaScalar")));
        assert_eq!(a.ya.to_vec(), unhex(&s("ya")));
        let b = respond(&code, &ci, &sid, &a.ya, &name, &scalar(&s("ybScalar"))).unwrap();
        assert_eq!(b.yb.to_vec(), unhex(&s("yb")));
        assert_eq!(b.tag_b.to_vec(), unhex(&s("tagB")));
        let keys = a.finish(&b.yb, &b.tag_b).unwrap();
        let tag_a = a.tag(&keys);
        assert_eq!(tag_a.to_vec(), unhex(&s("tagA")));
        assert!(b.verify_a(&tag_a));
        // ADa is authenticated: a name changed in transit makes the phone's tag fail.
        let renamed =
            respond(&code, &ci, &sid, &a.ya, b"Mallory", &scalar(&s("ybScalar"))).unwrap();
        assert!(!renamed.verify_a(&tag_a));
        let sealed = b.keys.seal(s("deviceId").as_bytes(), s("token").as_bytes());
        assert_eq!(sealed, unhex(&s("sealedToken")));
        assert_eq!(
            keys.open(s("deviceId").as_bytes(), &sealed).unwrap(),
            s("token").into_bytes()
        );
        // Each input matters: another code or another certificate gives a tag the phone rejects.
        let other_fp = pairing_ci(&[0xee; 32], &s("deviceId"));
        for (prs, ci) in [(&b"000000"[..], &ci[..]), (&code[..], &other_fp[..])] {
            let a = Initiator::start(prs, ci, &sid, &name, scalar(&s("yaScalar")));
            let b = respond(
                &code,
                &ci_of(v),
                &sid,
                &a.ya,
                &name,
                &scalar(&s("ybScalar")),
            )
            .unwrap();
            assert!(a.finish(&b.yb, &b.tag_b).is_none());
        }
    }
    fn ci_of(v: &serde_json::Value) -> Vec<u8> {
        let fingerprint: [u8; 32] = unhex(v["fingerprint"].as_str().unwrap())
            .try_into()
            .unwrap();
        pairing_ci(&fingerprint, v["deviceId"].as_str().unwrap())
    }
}
