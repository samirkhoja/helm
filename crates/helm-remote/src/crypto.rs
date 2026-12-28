//! Proofs, the key pairing makes, and the check of the human's signatures.
//!
//! The connection's TLS already names both ends by their Ed25519 endpoint
//! ids. That's not enough on its own: Ed25519 doesn't hold against a quantum
//! computer. So both sides also prove they know a shared key, with
//! HMAC-SHA256 over the connection's own exporter value (RFC 9266). Someone
//! in the middle has two connections with two exporter values, so nothing
//! they pass along fits the other one.

use std::fmt;

use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1, ML_DSA_65, UnparsedPublicKey};
use aws_lc_rs::{digest, hkdf, hmac, rand};
use helm_remote_proto::{Bytes, Signed, signing_bytes};
use zeroize::Zeroizing;

/// A P-256 public key, uncompressed.
pub const P256_PUBLIC_LEN: usize = 65;
/// An ML-DSA-65 public key.
pub const MLDSA_PUBLIC_LEN: usize = 1952;

/// 32 secret bytes: wiped when dropped, and never in a log.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Zeroizing<[u8; 32]>);

impl Secret {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    pub fn random() -> Self {
        Self::new(random())
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<secret>")
    }
}

/// Bytes nobody can guess.
pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    rand::fill(&mut bytes).expect("the system has random numbers");
    bytes
}

/// Who proves what: each proof is for one side of one protocol, so none can
/// be sent back as another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prover {
    /// The device saw the pairing code.
    PairingDevice,
    /// The host made it.
    PairingHost,
    /// The device holds the key made while pairing.
    Device,
    /// The host holds it.
    Host,
}

impl Prover {
    fn label(self) -> &'static [u8] {
        match self {
            Prover::PairingDevice => b"helm pair v1 device",
            Prover::PairingHost => b"helm pair v1 host",
            Prover::Device => b"helm remote v1 device",
            Prover::Host => b"helm remote v1 host",
        }
    }
}

/// One connection between two endpoints, as proofs see it.
#[derive(Clone)]
pub struct Channel {
    /// The connection's exporter value: the same at both ends of it, and
    /// different for every connection.
    pub exporter: [u8; 32],
    /// The host's endpoint id.
    pub host: [u8; 32],
    /// The device's.
    pub device: [u8; 32],
}

impl Channel {
    fn context(&self, label: &[u8], extra: &[u8]) -> hmac_input::Input {
        hmac_input::Input::new(&[label, &self.exporter, &self.host, &self.device, extra])
    }

    /// Proves knowledge of `key` on this connection. `extra` is covered too.
    pub fn prove(&self, key: &Secret, prover: Prover, extra: &[u8]) -> Bytes {
        let key = hmac::Key::new(hmac::HMAC_SHA256, key.bytes());
        let tag = hmac::sign(&key, &self.context(prover.label(), extra).0);
        Bytes(tag.as_ref().to_vec())
    }

    /// Checks the other side's proof, in constant time.
    pub fn check(&self, key: &Secret, prover: Prover, extra: &[u8], proof: &Bytes) -> bool {
        let key = hmac::Key::new(hmac::HMAC_SHA256, key.bytes());
        let input = self.context(prover.label(), extra);
        hmac::verify(&key, &input.0, proof.as_ref()).is_ok()
    }

    /// The key both sides keep from pairing. Both work it out from the code's
    /// secret and this connection; it never travels.
    pub fn device_key(&self, secret: &Secret) -> Secret {
        let salt = hkdf::Salt::new(hkdf::HKDF_SHA256, &self.exporter);
        let mut key = [0; 32];
        salt.extract(secret.bytes())
            .expand(
                &[b"helm device key v1", &self.host, &self.device],
                hkdf::HKDF_SHA256,
            )
            .and_then(|okm| okm.fill(&mut key))
            .expect("32 bytes is a valid length");
        Secret::new(key)
    }

    /// Six digits both sides show while pairing, so the human can tell their
    /// phone from someone else's.
    pub fn pairing_digits(&self, secret: &Secret) -> String {
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.bytes());
        let tag = hmac::sign(&key, &self.context(b"helm pair v1 digits", b"").0);
        let number =
            u64::from_be_bytes(tag.as_ref()[..8].try_into().expect("32 bytes")) % 1_000_000;
        format!("{:03} {:03}", number / 1000, number % 1000)
    }
}

mod hmac_input {
    /// Parts put together so that no two lists of parts read the same.
    pub struct Input(pub Vec<u8>);

    impl Input {
        pub fn new(parts: &[&[u8]]) -> Self {
            let mut bytes = Vec::new();
            for part in parts {
                bytes.extend((part.len() as u64).to_be_bytes());
                bytes.extend(*part);
            }
            Self(bytes)
        }
    }
}

/// The public halves of a device's signing keys.
#[derive(Clone, PartialEq, Eq)]
pub struct SigningKeys {
    p256: Vec<u8>,
    mldsa: Vec<u8>,
}

impl fmt::Debug for SigningKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SigningKeys({})", self.fingerprint())
    }
}

impl SigningKeys {
    /// `None` when either isn't the right size for its kind.
    pub fn new(p256: &[u8], mldsa: &[u8]) -> Option<Self> {
        // 4 marks an uncompressed point.
        let sizes = p256.len() == P256_PUBLIC_LEN && mldsa.len() == MLDSA_PUBLIC_LEN;
        (sizes && p256[0] == 4).then(|| Self {
            p256: p256.to_vec(),
            mldsa: mldsa.to_vec(),
        })
    }

    pub fn p256(&self) -> &[u8] {
        &self.p256
    }

    pub fn mldsa(&self) -> &[u8] {
        &self.mldsa
    }

    /// Whether the human signed this action, on this connection: both
    /// signatures have to be right.
    pub fn check(&self, host: &[u8; 32], device: &[u8; 32], nonce: &[u8], signed: &Signed) -> bool {
        let message = signing_bytes(host, device, nonce, signed.counter, &signed.action);
        let p256 = UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, &self.p256)
            .verify(&message, signed.p256.as_ref());
        let mldsa =
            UnparsedPublicKey::new(&ML_DSA_65, &self.mldsa).verify(&message, signed.mldsa.as_ref());
        p256.is_ok() && mldsa.is_ok()
    }

    /// Enough of a hash of both to tell devices apart in a log.
    pub fn fingerprint(&self) -> String {
        let mut context = digest::Context::new(&digest::SHA256);
        context.update(&self.p256);
        context.update(&self.mldsa);
        let hash = context.finish();
        hash.as_ref()[..6]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

/// Signing keys in memory, for tests and the command-line test client. The
/// phone's are in its Secure Enclave.
pub mod software {
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
    use aws_lc_rs::signature::{ML_DSA_65_SIGNING, PqdsaKeyPair};

    use super::*;

    pub struct SoftwareKeys {
        p256: EcdsaKeyPair,
        mldsa: PqdsaKeyPair,
    }

    impl SoftwareKeys {
        pub fn generate() -> Self {
            Self {
                p256: EcdsaKeyPair::generate(&ECDSA_P256_SHA256_ASN1_SIGNING).expect("a P-256 key"),
                mldsa: PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).expect("an ML-DSA key"),
            }
        }

        pub fn public(&self) -> SigningKeys {
            SigningKeys::new(
                self.p256.public_key().as_ref(),
                self.mldsa.public_key().as_ref(),
            )
            .expect("keys of the right size")
        }

        pub fn sign(&self, message: &[u8]) -> (Bytes, Bytes) {
            let p256 = self
                .p256
                .sign(&SystemRandom::new(), message)
                .expect("a P-256 signature");
            let mut mldsa = vec![0; ML_DSA_65_SIGNING.signature_len()];
            let length = self
                .mldsa
                .sign(message, &mut mldsa)
                .expect("an ML-DSA signature");
            mldsa.truncate(length);
            (p256.as_ref().into(), mldsa.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::software::SoftwareKeys;
    use super::*;

    const PROVERS: [Prover; 4] = [
        Prover::PairingDevice,
        Prover::PairingHost,
        Prover::Device,
        Prover::Host,
    ];

    fn channel(exporter: u8) -> Channel {
        Channel {
            exporter: [exporter; 32],
            host: [1; 32],
            device: [2; 32],
        }
    }

    #[test]
    fn a_proof_fits_only_its_connection_key_and_side() {
        let (here, key) = (channel(9), Secret::random());
        for prover in PROVERS {
            let proof = here.prove(&key, prover, b"keys");
            assert!(here.check(&key, prover, b"keys", &proof));
            assert!(!here.check(&key, prover, b"other keys", &proof));
            assert!(!here.check(&Secret::random(), prover, b"keys", &proof));
            // Someone in the middle holds two connections: a proof made on
            // one, with the right key, doesn't fit the other.
            assert!(!channel(8).check(&key, prover, b"keys", &proof));
            for other in PROVERS.into_iter().filter(|other| *other != prover) {
                assert!(!here.check(&key, other, b"keys", &proof));
            }
            let cut = Bytes(proof.0[..31].to_vec());
            assert!(!here.check(&key, prover, b"keys", &cut));
            assert!(!here.check(&key, prover, b"keys", &Bytes::default()));
        }
        let elsewhere = Channel {
            device: [3; 32],
            ..channel(9)
        };
        let proof = here.prove(&key, Prover::Device, b"");
        assert!(!elsewhere.check(&key, Prover::Device, b"", &proof));
    }

    #[test]
    fn both_sides_make_the_same_device_key() {
        let secret = Secret::random();
        // Each side builds its own view of the one connection.
        let (host, device) = (channel(9), channel(9));
        assert_eq!(host.device_key(&secret), device.device_key(&secret));
        assert_eq!(host.pairing_digits(&secret), device.pairing_digits(&secret));
        assert_ne!(host.device_key(&secret), secret);
        assert_ne!(host.device_key(&secret), channel(8).device_key(&secret));
        assert_ne!(host.device_key(&secret), host.device_key(&Secret::random()));
        let digits = host.pairing_digits(&secret);
        assert_eq!(digits.len(), 7);
        assert!(digits.chars().all(|c| c.is_ascii_digit() || c == ' '));
    }

    #[test]
    fn an_action_needs_both_signatures_over_exactly_it() {
        let keys = SoftwareKeys::generate();
        let public = keys.public();
        let (host, device, nonce) = ([1; 32], [2; 32], [3; 32]);
        let sign = |keys: &SoftwareKeys, nonce: &[u8], counter, action: &str| {
            let (p256, mldsa) = keys.sign(&signing_bytes(&host, &device, nonce, counter, action));
            Signed {
                action: action.into(),
                counter,
                p256,
                mldsa,
            }
        };
        let good = sign(&keys, &nonce, 1, "{}");
        assert!(public.check(&host, &device, &nonce, &good));

        // Another connection, phone or computer.
        assert!(!public.check(&host, &device, &[4; 32], &good));
        assert!(!public.check(&host, &[5; 32], &nonce, &good));
        assert!(!public.check(&[5; 32], &device, &nonce, &good));
        // Another action, or the same one under another number.
        let mut other = good.clone();
        other.action = "{ }".into();
        assert!(!public.check(&host, &device, &nonce, &other));
        other = good.clone();
        other.counter = 2;
        assert!(!public.check(&host, &device, &nonce, &other));

        // Only one of the two, or one from other keys.
        let stranger = sign(&SoftwareKeys::generate(), &nonce, 1, "{}");
        assert!(!public.check(&host, &device, &nonce, &stranger));
        for (p256, mldsa) in [
            (good.p256.clone(), Bytes::default()),
            (Bytes::default(), good.mldsa.clone()),
            (good.p256.clone(), stranger.mldsa.clone()),
            (stranger.p256.clone(), good.mldsa.clone()),
        ] {
            let mixed = Signed {
                p256,
                mldsa,
                ..good.clone()
            };
            assert!(!public.check(&host, &device, &nonce, &mixed));
        }
    }

    #[test]
    fn signing_keys_have_their_sizes() {
        let public = SoftwareKeys::generate().public();
        assert!(SigningKeys::new(public.p256(), public.mldsa()).is_some());
        assert!(SigningKeys::new(&public.p256()[1..], public.mldsa()).is_none());
        assert!(SigningKeys::new(public.p256(), &[]).is_none());
        assert!(SigningKeys::new(&[0; P256_PUBLIC_LEN], public.mldsa()).is_none());
    }

    #[test]
    fn secrets_stay_out_of_logs() {
        assert_eq!(format!("{:?}", Secret::new([7; 32])), "<secret>");
    }

    /// Made by CryptoKit with keys in a Mac's Secure Enclave, over the bytes
    /// "helm approval": what the phone signs is what this crate checks.
    #[test]
    fn secure_enclave_signatures_check_out() {
        let vectors = include_str!("../testdata/secure_enclave.txt");
        let hex = |line: &str| serde_json::from_str::<Bytes>(&format!("\"{line}\"")).unwrap();
        let [mldsa, mldsa_sig, p256, p256_sig] =
            <[Bytes; 4]>::try_from(vectors.lines().map(hex).collect::<Vec<_>>()).unwrap();
        assert!(SigningKeys::new(p256.as_ref(), mldsa.as_ref()).is_some());
        let message = b"helm approval";
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, p256.as_ref())
            .verify(message, p256_sig.as_ref())
            .unwrap();
        UnparsedPublicKey::new(&ML_DSA_65, mldsa.as_ref())
            .verify(message, mldsa_sig.as_ref())
            .unwrap();
    }
}
