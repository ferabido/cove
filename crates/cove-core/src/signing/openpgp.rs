//! A reader and verifier for the OpenPGP subset a forge needs (E20.4, E20.5): public keys
//! (RFC 4880 / RFC 9580 version 4 keys) and detached signatures over commits and tags. Pure Rust, no
//! program is run.
//!
//! Why not a library: the OpenPGP crate that fits (rPGP) pulls in `rsa` 0.9, `crypto-bigint` 0.5 and
//! `curve25519-dalek` 4.1, which carry open advisories that `cargo deny` refuses (docs/dev/signing.md). The
//! primitives come from `ssh-key` (RSA, ECDSA P-256/384/521 and Ed25519 verification; already in the tree
//! through the SSH server) and `sha2`.
//!
//! Supported: v4 keys and signatures; RSA, ECDSA (NIST P-256, P-384, P-521), EdDSA (legacy, algorithm 22,
//! and native Ed25519, algorithm 27); hashes SHA-224/256/384/512 (SHA-1 and MD5 signatures are refused);
//! binding signatures of subkeys, self-signatures of user IDs, key expiry, key and subkey revocation. Not
//! supported (answered with `Unsupported`): version 6 keys, other curves, ECDSA with a hash that is not the
//! curve's own, compressed or encrypted packets, secret keys (refused as such).
//!
//! Every parsing step is bounds-checked and capped: a hostile key or signature gets an error, never a panic
//! or an unbounded allocation.

use base64ct::{Base64, Encoding};
use sha1::Sha1;
use sha2::{Digest, Sha224, Sha256, Sha384, Sha512};
use ssh_key::public::{EcdsaPublicKey, Ed25519PublicKey, RsaPublicKey};
use ssh_key::{Algorithm, EcdsaCurve, HashAlg, Mpint, Signature};

/// The most bytes of an armored block that are read.
pub(crate) const MAX_ARMOR_BYTES: usize = 128 * 1024;
const MAX_PACKETS: usize = 400;
const MAX_SUBPACKETS: usize = 64;
const MAX_MPI_BYTES: usize = 1100;
const MAX_USER_ID_BYTES: usize = 1024;

/// Why something could not be read or verified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PgpError {
    /// Not (valid) OpenPGP data.
    Malformed,
    /// Valid, but outside the supported subset.
    Unsupported,
    /// A secret key: never accepted.
    SecretKey,
    /// The signature does not match.
    BadSignature,
}

type Result<T> = std::result::Result<T, PgpError>;

/// The armor kinds of the two inputs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Armor {
    PublicKey,
    Signature,
}

/// Removes the armor (RFC 4880 section 6.2): the base64 body between the header lines. The checksum line
/// is ignored (the signatures protect the content).
pub(crate) fn dearmor(text: &str, kind: Armor) -> Result<Vec<u8>> {
    if text.len() > MAX_ARMOR_BYTES {
        return Err(PgpError::Malformed);
    }
    let begin = match kind {
        Armor::PublicKey => "-----BEGIN PGP PUBLIC KEY BLOCK-----",
        Armor::Signature => "-----BEGIN PGP SIGNATURE-----",
    };
    if text.contains("-----BEGIN PGP PRIVATE KEY BLOCK-----") {
        return Err(PgpError::SecretKey);
    }
    let mut lines = text.lines().map(str::trim_end);
    // Skip what comes before the begin line.
    loop {
        match lines.next() {
            Some(line) if line == begin => break,
            Some(_) => {}
            None => return Err(PgpError::Malformed),
        }
    }
    // Armor headers up to the empty line.
    for line in lines.by_ref() {
        if line.is_empty() {
            break;
        }
        if !line.contains(':') {
            return Err(PgpError::Malformed);
        }
    }
    let mut body = String::new();
    let mut ended = false;
    for line in lines {
        if line.starts_with("-----END PGP") {
            ended = true;
            break;
        }
        if line.starts_with('=') {
            continue;
        }
        body.push_str(line.trim());
    }
    if !ended {
        return Err(PgpError::Malformed);
    }
    Base64::decode_vec(&body).map_err(|_| PgpError::Malformed)
}

struct Packet<'a> {
    tag: u8,
    body: &'a [u8],
}

fn packets(data: &[u8]) -> Result<Vec<Packet<'_>>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < data.len() {
        if out.len() >= MAX_PACKETS {
            return Err(PgpError::Unsupported);
        }
        let ctb = data[at];
        at += 1;
        if ctb & 0x80 == 0 {
            return Err(PgpError::Malformed);
        }
        let (tag, len) = if ctb & 0x40 != 0 {
            let first = *data.get(at).ok_or(PgpError::Malformed)?;
            at += 1;
            let len = match first {
                0..=191 => usize::from(first),
                192..=223 => {
                    let second = *data.get(at).ok_or(PgpError::Malformed)?;
                    at += 1;
                    ((usize::from(first) - 192) << 8) + usize::from(second) + 192
                }
                255 => {
                    let bytes = data.get(at..at + 4).ok_or(PgpError::Malformed)?;
                    at += 4;
                    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize
                }
                // Partial lengths: only for data packets.
                _ => return Err(PgpError::Unsupported),
            };
            (ctb & 0x3f, len)
        } else {
            let len = match ctb & 3 {
                0 => {
                    let b = *data.get(at).ok_or(PgpError::Malformed)?;
                    at += 1;
                    usize::from(b)
                }
                1 => {
                    let b = data.get(at..at + 2).ok_or(PgpError::Malformed)?;
                    at += 2;
                    usize::from(u16::from_be_bytes([b[0], b[1]]))
                }
                2 => {
                    let b = data.get(at..at + 4).ok_or(PgpError::Malformed)?;
                    at += 4;
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
                }
                _ => return Err(PgpError::Unsupported),
            };
            ((ctb & 0x3c) >> 2, len)
        };
        let end = at.checked_add(len).ok_or(PgpError::Malformed)?;
        let body = data.get(at..end).ok_or(PgpError::Malformed)?;
        out.push(Packet { tag, body });
        at = end;
    }
    Ok(out)
}

/// A cursor over a packet body.
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { data, at: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).ok_or(PgpError::Malformed)?;
        let slice = self.data.get(self.at..end).ok_or(PgpError::Malformed)?;
        self.at = end;
        Ok(slice)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    /// A multiprecision integer: the value without leading zeros, and its bit length.
    fn mpi(&mut self) -> Result<(&'a [u8], usize)> {
        let bits = usize::from(self.u16()?);
        let bytes = bits.div_ceil(8);
        if bytes > MAX_MPI_BYTES {
            return Err(PgpError::Unsupported);
        }
        let value = self.take(bytes)?;
        let value = strip_zeros(value);
        Ok((value, bits))
    }
    fn rest(&self) -> &'a [u8] {
        &self.data[self.at..]
    }
}

fn strip_zeros(mut value: &[u8]) -> &[u8] {
    while let [0, rest @ ..] = value {
        value = rest;
    }
    value
}

/// The public part of a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Material {
    Rsa {
        n: Vec<u8>,
        e: Vec<u8>,
    },
    Ed25519([u8; 32]),
    Ecdsa {
        curve: Curve,
        point: Vec<u8>,
    },
    /// Encryption or another algorithm: cannot sign, but it is a valid key packet.
    Other(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Curve {
    P256,
    P384,
    P521,
}

const OID_P256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07];
const OID_P384: &[u8] = &[0x2B, 0x81, 0x04, 0x00, 0x22];
const OID_P521: &[u8] = &[0x2B, 0x81, 0x04, 0x00, 0x23];
const OID_ED25519: &[u8] = &[0x2B, 0x06, 0x01, 0x04, 0x01, 0xDA, 0x47, 0x0F, 0x01];

/// A public key or subkey packet.
#[derive(Clone, Debug)]
pub(crate) struct KeyPacket {
    /// The body, as hashed for fingerprints and certifications.
    body: Vec<u8>,
    /// Creation time, seconds since the epoch.
    pub(crate) created: u32,
    pub(crate) algorithm: u8,
    pub(crate) material: Material,
    /// The size in bits.
    pub(crate) bits: u32,
    pub(crate) fingerprint: [u8; 20],
}

impl KeyPacket {
    fn parse(body: &[u8]) -> Result<KeyPacket> {
        let mut r = Reader::new(body);
        let version = r.u8()?;
        if version != 4 {
            return Err(PgpError::Unsupported);
        }
        let created = r.u32()?;
        let algorithm = r.u8()?;
        let (material, bits) = match algorithm {
            1..=3 => {
                let (n, bits) = r.mpi()?;
                let (e, _) = r.mpi()?;
                (
                    Material::Rsa {
                        n: n.to_vec(),
                        e: e.to_vec(),
                    },
                    u32::try_from(strip_bits(n))
                        .unwrap_or(0)
                        .max(u32::try_from(bits).unwrap_or(0)),
                )
            }
            19 => {
                let oid_len = usize::from(r.u8()?);
                let oid = r.take(oid_len)?;
                let (point, _) = r.mpi()?;
                let (curve, bits) = match oid {
                    OID_P256 => (Curve::P256, 256),
                    OID_P384 => (Curve::P384, 384),
                    OID_P521 => (Curve::P521, 521),
                    _ => return Err(PgpError::Unsupported),
                };
                (
                    Material::Ecdsa {
                        curve,
                        point: point.to_vec(),
                    },
                    bits,
                )
            }
            22 => {
                let oid_len = usize::from(r.u8()?);
                let oid = r.take(oid_len)?;
                if oid != OID_ED25519 {
                    return Err(PgpError::Unsupported);
                }
                let (point, _) = r.mpi()?;
                let point = match point {
                    [0x40, rest @ ..] if rest.len() == 32 => rest,
                    _ => return Err(PgpError::Malformed),
                };
                let mut key = [0u8; 32];
                key.copy_from_slice(point);
                (Material::Ed25519(key), 256)
            }
            27 => {
                let raw = r.take(32)?;
                let mut key = [0u8; 32];
                key.copy_from_slice(raw);
                (Material::Ed25519(key), 256)
            }
            other => (Material::Other(other), 0),
        };
        let mut hasher = Sha1::new();
        hasher.update([0x99]);
        hasher.update(
            u16::try_from(body.len())
                .map_err(|_| PgpError::Malformed)?
                .to_be_bytes(),
        );
        hasher.update(body);
        let digest = hasher.finalize();
        let mut fingerprint = [0u8; 20];
        fingerprint.copy_from_slice(&digest);
        Ok(KeyPacket {
            body: body.to_vec(),
            created,
            algorithm,
            material,
            bits,
            fingerprint,
        })
    }

    /// The 64-bit key id: the last eight bytes of the fingerprint.
    pub(crate) fn key_id(&self) -> [u8; 8] {
        let mut id = [0u8; 8];
        id.copy_from_slice(&self.fingerprint[12..]);
        id
    }

    /// The text of the key type for display.
    pub(crate) fn type_name(&self) -> &'static str {
        match &self.material {
            Material::Rsa { .. } => "rsa",
            Material::Ed25519(_) => "ed25519",
            Material::Ecdsa {
                curve: Curve::P256, ..
            } => "ecdsa-p256",
            Material::Ecdsa {
                curve: Curve::P384, ..
            } => "ecdsa-p384",
            Material::Ecdsa {
                curve: Curve::P521, ..
            } => "ecdsa-p521",
            Material::Other(_) => "other",
        }
    }

    /// The hashed form: `0x99`, the length and the body.
    fn hashed(&self) -> Vec<u8> {
        let mut out = vec![0x99];
        out.extend_from_slice(&u16::try_from(self.body.len()).unwrap_or(0).to_be_bytes());
        out.extend_from_slice(&self.body);
        out
    }
}

fn strip_bits(n: &[u8]) -> usize {
    match n.first() {
        Some(first) => n.len() * 8 - first.leading_zeros() as usize,
        None => 0,
    }
}

/// A signature packet (version 4).
#[derive(Clone, Debug)]
pub(crate) struct SigPacket {
    pub(crate) kind: u8,
    pub(crate) algorithm: u8,
    pub(crate) hash: u8,
    /// Version, type, algorithms and the hashed subpackets: what is hashed after the data.
    hashed_header: Vec<u8>,
    prefix: [u8; 2],
    mpis: Vec<Vec<u8>>,
    raw_signature: Vec<u8>,
    pub(crate) created: Option<u32>,
    sig_expiry: Option<u32>,
    key_expiry: Option<u32>,
    key_flags: Option<u8>,
    revocation_reason: Option<u8>,
    pub(crate) issuer_id: Option<[u8; 8]>,
    pub(crate) issuer_fpr: Option<[u8; 20]>,
}

impl SigPacket {
    fn parse(body: &[u8]) -> Result<SigPacket> {
        let mut r = Reader::new(body);
        let version = r.u8()?;
        if version != 4 {
            return Err(PgpError::Unsupported);
        }
        let kind = r.u8()?;
        let algorithm = r.u8()?;
        let hash = r.u8()?;
        let hashed_len = usize::from(r.u16()?);
        let hashed = r.take(hashed_len)?;
        let unhashed_len = usize::from(r.u16()?);
        let unhashed = r.take(unhashed_len)?;
        let prefix_bytes = r.take(2)?;
        let prefix = [prefix_bytes[0], prefix_bytes[1]];
        let mut sig = SigPacket {
            kind,
            algorithm,
            hash,
            hashed_header: body[..6 + hashed_len].to_vec(),
            prefix,
            mpis: Vec::new(),
            raw_signature: Vec::new(),
            created: None,
            sig_expiry: None,
            key_expiry: None,
            key_flags: None,
            revocation_reason: None,
            issuer_id: None,
            issuer_fpr: None,
        };
        sig.subpackets(hashed, true)?;
        sig.subpackets(unhashed, false)?;
        match algorithm {
            1..=3 => sig.mpis.push(r.mpi()?.0.to_vec()),
            19 | 22 => {
                sig.mpis.push(r.mpi()?.0.to_vec());
                sig.mpis.push(r.mpi()?.0.to_vec());
            }
            27 => sig.raw_signature = r.take(64)?.to_vec(),
            _ => {}
        }
        Ok(sig)
    }

    /// Reads the subpackets of one area. Only the issuer hints are taken from the unhashed area (RFC 4880
    /// section 5.2.3.2): it is not covered by the signature, so anyone can add to it. Times, expiry, key
    /// flags and the revocation reason count only when they are hashed.
    fn subpackets(&mut self, area: &[u8], hashed: bool) -> Result<()> {
        let mut r = Reader::new(area);
        let mut count = 0;
        while !r.rest().is_empty() {
            count += 1;
            if count > MAX_SUBPACKETS {
                return Err(PgpError::Unsupported);
            }
            let first = r.u8()?;
            let len = match first {
                0..=191 => usize::from(first),
                192..=254 => {
                    let second = r.u8()?;
                    if first >= 224 {
                        return Err(PgpError::Malformed);
                    }
                    ((usize::from(first) - 192) << 8) + usize::from(second) + 192
                }
                255 => r.u32()? as usize,
            };
            if len == 0 {
                return Err(PgpError::Malformed);
            }
            let data = r.take(len)?;
            let (kind, data) = (data[0] & 0x7f, &data[1..]);
            let be32 = |d: &[u8]| (d.len() == 4).then(|| u32::from_be_bytes([d[0], d[1], d[2], d[3]]));
            if !hashed && !matches!(kind, 16 | 33) {
                continue;
            }
            match kind {
                2 => self.created = self.created.or(be32(data)),
                3 => self.sig_expiry = self.sig_expiry.or(be32(data)),
                9 => self.key_expiry = self.key_expiry.or(be32(data)),
                16 if data.len() == 8 => {
                    let mut id = [0u8; 8];
                    id.copy_from_slice(data);
                    self.issuer_id = self.issuer_id.or(Some(id));
                }
                33 if data.len() == 21 && data[0] == 4 => {
                    let mut f = [0u8; 20];
                    f.copy_from_slice(&data[1..]);
                    self.issuer_fpr = self.issuer_fpr.or(Some(f));
                }
                27 if !data.is_empty() => self.key_flags = self.key_flags.or(Some(data[0])),
                29 if !data.is_empty() => self.revocation_reason = self.revocation_reason.or(Some(data[0])),
                _ => {}
            }
        }
        Ok(())
    }

    /// Whether this signature names `key` as its issuer (or names nobody).
    fn is_by(&self, key: &KeyPacket) -> bool {
        match (&self.issuer_fpr, &self.issuer_id) {
            (Some(fpr), _) => *fpr == key.fingerprint,
            (None, Some(id)) => *id == key.key_id(),
            (None, None) => true,
        }
    }

    /// The key ids the signature names (fingerprint first).
    pub(crate) fn issuer_key_ids(&self) -> Vec<[u8; 8]> {
        let mut ids = Vec::new();
        if let Some(f) = &self.issuer_fpr {
            let mut id = [0u8; 8];
            id.copy_from_slice(&f[12..]);
            ids.push(id);
        }
        if let Some(id) = self.issuer_id
            && !ids.contains(&id)
        {
            ids.push(id);
        }
        ids
    }
}

/// Reads one armored detached signature (type 0 or 1).
pub(crate) fn parse_detached(armored: &[u8]) -> Result<SigPacket> {
    let text = std::str::from_utf8(armored).map_err(|_| PgpError::Malformed)?;
    let data = dearmor(text, Armor::Signature)?;
    let all = packets(&data)?;
    match all.as_slice() {
        [packet] if packet.tag == 2 => {
            let sig = SigPacket::parse(packet.body)?;
            if !matches!(sig.kind, 0 | 1) {
                return Err(PgpError::Unsupported);
            }
            if sig.created.is_none() {
                return Err(PgpError::Malformed);
            }
            Ok(sig)
        }
        _ => Err(PgpError::Malformed),
    }
}

fn digest(hash: u8, parts: &[&[u8]]) -> Result<Vec<u8>> {
    fn run<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
        let mut d = D::new();
        for p in parts {
            d.update(p);
        }
        d.finalize().to_vec()
    }
    Ok(match hash {
        8 => run::<Sha256>(parts),
        9 => run::<Sha384>(parts),
        10 => run::<Sha512>(parts),
        11 => run::<Sha224>(parts),
        _ => return Err(PgpError::Unsupported),
    })
}

fn left_pad(value: &[u8], len: usize) -> Result<Vec<u8>> {
    if value.len() > len {
        return Err(PgpError::Malformed);
    }
    let mut out = vec![0u8; len - value.len()];
    out.extend_from_slice(value);
    Ok(out)
}

fn mpint(value: &[u8]) -> Result<Mpint> {
    Mpint::from_bytes(value).map_err(|_| PgpError::Malformed)
}

/// Verifies `sig` made by `key` over `data` (the bytes in front of the signature trailer).
fn verify_with(sig: &SigPacket, key: &KeyPacket, data: &[&[u8]]) -> Result<()> {
    let trailer = {
        let mut t = vec![0x04, 0xff];
        t.extend_from_slice(
            &u32::try_from(sig.hashed_header.len())
                .map_err(|_| PgpError::Malformed)?
                .to_be_bytes(),
        );
        t
    };
    let mut parts: Vec<&[u8]> = data.to_vec();
    parts.push(&sig.hashed_header);
    parts.push(&trailer);
    let hashed = digest(sig.hash, &parts)?;
    if hashed[..2] != sig.prefix {
        return Err(PgpError::BadSignature);
    }
    let ok = |r: std::result::Result<(), signature::Error>| r.map_err(|_| PgpError::BadSignature);
    use signature::Verifier as _;
    match (&key.material, sig.algorithm) {
        (Material::Rsa { n, e }, 1..=3) => {
            let alg = match sig.hash {
                8 => HashAlg::Sha256,
                10 => HashAlg::Sha512,
                _ => return Err(PgpError::Unsupported),
            };
            let public = RsaPublicKey::new(mpint(e)?, mpint(n)?).map_err(|_| PgpError::Malformed)?;
            let size = n.len();
            let value = left_pad(sig.mpis.first().ok_or(PgpError::Malformed)?, size)?;
            let signature =
                Signature::new(Algorithm::Rsa { hash: Some(alg) }, value).map_err(|_| PgpError::Malformed)?;
            let mut message = Vec::new();
            for p in &parts {
                message.extend_from_slice(p);
            }
            ok(public.verify(&message, &signature))
        }
        (Material::Ed25519(public), 22 | 27) => {
            let raw = if sig.algorithm == 27 {
                sig.raw_signature.clone()
            } else {
                let r = left_pad(sig.mpis.first().ok_or(PgpError::Malformed)?, 32)?;
                let s = left_pad(sig.mpis.get(1).ok_or(PgpError::Malformed)?, 32)?;
                [r, s].concat()
            };
            let signature = Signature::new(Algorithm::Ed25519, raw).map_err(|_| PgpError::Malformed)?;
            // EdDSA in OpenPGP signs the digest.
            ok(Ed25519PublicKey(*public).verify(&hashed, &signature))
        }
        (Material::Ecdsa { curve, point }, 19) => {
            let (ssh_curve, size, wanted) = match curve {
                Curve::P256 => (EcdsaCurve::NistP256, 32, 8),
                Curve::P384 => (EcdsaCurve::NistP384, 48, 9),
                Curve::P521 => (EcdsaCurve::NistP521, 66, 10),
            };
            if sig.hash != wanted {
                return Err(PgpError::Unsupported);
            }
            let public = EcdsaPublicKey::from_sec1_bytes(point).map_err(|_| PgpError::Malformed)?;
            let r = left_pad(sig.mpis.first().ok_or(PgpError::Malformed)?, size)?;
            let s = left_pad(sig.mpis.get(1).ok_or(PgpError::Malformed)?, size)?;
            let mut wire = Vec::new();
            for part in [&r, &s] {
                let stripped = strip_zeros(part);
                let pad = usize::from(stripped.first().is_some_and(|b| b & 0x80 != 0));
                wire.extend_from_slice(&u32::try_from(stripped.len() + pad).unwrap_or(0).to_be_bytes());
                if pad == 1 {
                    wire.push(0);
                }
                wire.extend_from_slice(stripped);
            }
            let signature = Signature::new(Algorithm::Ecdsa { curve: ssh_curve }, wire)
                .map_err(|_| PgpError::Malformed)?;
            let mut message = Vec::new();
            for p in &parts {
                message.extend_from_slice(p);
            }
            ok(public.verify(&message, &signature))
        }
        _ => Err(PgpError::Unsupported),
    }
}

/// Verifies a detached signature over `payload` made by `key` (`KeyPacket` of the primary key or a subkey).
pub(crate) fn verify_detached(sig: &SigPacket, key: &KeyPacket, payload: &[u8]) -> Result<()> {
    if sig.algorithm != key.algorithm && !(sig.algorithm == 22 && key.algorithm == 22) {
        // The algorithm of the signature must be the key's (RSA variants count as one).
        if !(matches!(sig.algorithm, 1..=3) && matches!(key.algorithm, 1..=3)) {
            return Err(PgpError::BadSignature);
        }
    }
    verify_with(sig, key, &[payload])
}

/// One user ID with its self-signature.
#[derive(Clone, Debug)]
pub(crate) struct UserId {
    pub(crate) text: String,
    raw: Vec<u8>,
    /// A valid self-certification exists.
    pub(crate) certified: bool,
}

impl UserId {
    /// The address in `Name <address>`; a bare `address` counts too. Lower case.
    pub(crate) fn email(&self) -> Option<String> {
        let text = self.text.trim();
        let candidate = match (text.rfind('<'), text.rfind('>')) {
            (Some(open), Some(close)) if open < close => &text[open + 1..close],
            _ if !text.contains(char::is_whitespace) => text,
            _ => return None,
        };
        let candidate = candidate.trim();
        (candidate.contains('@') && !candidate.contains(char::is_whitespace) && candidate.len() <= 254)
            .then(|| candidate.to_ascii_lowercase())
    }
}

/// A subkey with the facts of its binding signature.
#[derive(Clone, Debug)]
pub(crate) struct Subkey {
    pub(crate) packet: KeyPacket,
    bound: bool,
    can_sign: bool,
    expiry: Option<u32>,
    revoked: Option<Revocation>,
}

#[derive(Clone, Copy, Debug)]
struct Revocation {
    at: u32,
    /// A revocation that says "retired" or "superseded" only affects signatures made after it.
    soft: bool,
}

/// A public key with its user IDs and subkeys, every signature of it checked as far as possible.
#[derive(Clone, Debug)]
pub(crate) struct PublicKey {
    pub(crate) primary: KeyPacket,
    pub(crate) user_ids: Vec<UserId>,
    pub(crate) subkeys: Vec<Subkey>,
    primary_can_sign: bool,
    expiry: Option<u32>,
    revoked: Option<Revocation>,
}

/// What a key may do at the time of a signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyState {
    Usable,
    Expired,
    Revoked,
    NotYetValid,
    /// The key (or subkey) is not meant for signing, or a subkey has no valid binding.
    NotForSigning,
}

impl PublicKey {
    /// Reads an armored public key block. Exactly one primary key is accepted.
    pub(crate) fn parse(armored: &str) -> Result<PublicKey> {
        let data = dearmor(armored, Armor::PublicKey)?;
        let all = packets(&data)?;
        let mut iter = all.iter();
        let first = iter.next().ok_or(PgpError::Malformed)?;
        match first.tag {
            6 => {}
            5 | 7 => return Err(PgpError::SecretKey),
            _ => return Err(PgpError::Malformed),
        }
        let primary = KeyPacket::parse(first.body)?;
        let mut key = PublicKey {
            primary,
            user_ids: Vec::new(),
            subkeys: Vec::new(),
            primary_can_sign: true,
            expiry: None,
            revoked: None,
        };
        enum Ctx {
            Primary,
            User(usize),
            Sub(usize),
            Skip,
        }
        let mut ctx = Ctx::Primary;
        // The latest valid self-signature wins for the primary's flags and expiry.
        let mut latest_self: Option<u32> = None;
        let mut user_sigs: Vec<(usize, SigPacket)> = Vec::new();
        let mut direct_sigs: Vec<SigPacket> = Vec::new();
        let mut sub_sigs: Vec<(usize, SigPacket)> = Vec::new();
        for packet in iter {
            match packet.tag {
                5 | 7 => return Err(PgpError::SecretKey),
                6 => return Err(PgpError::Malformed),
                13 => {
                    if packet.body.len() > MAX_USER_ID_BYTES {
                        return Err(PgpError::Unsupported);
                    }
                    key.user_ids.push(UserId {
                        text: String::from_utf8_lossy(packet.body).into_owned(),
                        raw: packet.body.to_vec(),
                        certified: false,
                    });
                    ctx = Ctx::User(key.user_ids.len() - 1);
                }
                17 => ctx = Ctx::Skip,
                14 => {
                    // A subkey of an algorithm or version we do not read cannot sign: skip it.
                    match KeyPacket::parse(packet.body) {
                        Ok(p) => {
                            key.subkeys.push(Subkey {
                                packet: p,
                                bound: false,
                                can_sign: false,
                                expiry: None,
                                revoked: None,
                            });
                            ctx = Ctx::Sub(key.subkeys.len() - 1);
                        }
                        Err(PgpError::Unsupported) => ctx = Ctx::Skip,
                        Err(e) => return Err(e),
                    }
                }
                2 => {
                    let Ok(sig) = SigPacket::parse(packet.body) else {
                        continue;
                    };
                    match ctx {
                        Ctx::Primary => direct_sigs.push(sig),
                        Ctx::User(i) => user_sigs.push((i, sig)),
                        Ctx::Sub(i) => sub_sigs.push((i, sig)),
                        Ctx::Skip => {}
                    }
                }
                _ => {}
            }
        }
        let primary_hash = key.primary.hashed();
        let primary = key.primary.clone();
        // Direct-key signatures and revocations of the primary key.
        for sig in &direct_sigs {
            if !sig.is_by(&primary) || verify_with(sig, &primary, &[&primary_hash]).is_err() {
                continue;
            }
            match sig.kind {
                0x1f => key.adopt_self(sig, &mut latest_self),
                0x20 => key.revoked = Some(revocation_of(sig)),
                _ => {}
            }
        }
        for (i, sig) in &user_sigs {
            let raw = &key.user_ids[*i].raw;
            let mut cert = vec![0xb4];
            cert.extend_from_slice(&u32::try_from(raw.len()).unwrap_or(0).to_be_bytes());
            cert.extend_from_slice(raw);
            if !sig.is_by(&primary) || !matches!(sig.kind, 0x10..=0x13) {
                continue;
            }
            if verify_with(sig, &primary, &[&primary_hash, &cert]).is_ok() {
                key.user_ids[*i].certified = true;
                key.adopt_self(sig, &mut latest_self);
            }
        }
        for (i, sig) in &sub_sigs {
            if !sig.is_by(&primary) {
                continue;
            }
            let sub_hash = key.subkeys[*i].packet.hashed();
            if verify_with(sig, &primary, &[&primary_hash, &sub_hash]).is_err() {
                continue;
            }
            let sub = &mut key.subkeys[*i];
            match sig.kind {
                0x18 => {
                    sub.bound = true;
                    sub.can_sign = sig.key_flags.is_some_and(|f| f & 0x02 != 0);
                    sub.expiry = sig.key_expiry.filter(|s| *s > 0);
                }
                0x28 => sub.revoked = Some(revocation_of(sig)),
                _ => {}
            }
        }
        Ok(key)
    }

    fn adopt_self(&mut self, sig: &SigPacket, latest: &mut Option<u32>) {
        let at = sig.created.unwrap_or(0);
        if latest.is_none_or(|l| at >= l) {
            *latest = Some(at);
            self.expiry = sig.key_expiry.filter(|s| *s > 0);
            if let Some(flags) = sig.key_flags {
                self.primary_can_sign = flags & 0x02 != 0;
            }
        }
    }

    /// The primary key's fingerprint as 40 upper-case hexadecimal digits.
    pub(crate) fn fingerprint_hex(&self) -> String {
        hex_upper(&self.primary.fingerprint)
    }

    /// The addresses of the user IDs that carry a valid self-certification, lower case, without repeats.
    pub(crate) fn emails(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for uid in self.user_ids.iter().filter(|u| u.certified) {
            if let Some(email) = uid.email()
                && !out.contains(&email)
            {
                out.push(email);
            }
        }
        out
    }

    /// Every key id (primary and subkeys that can sign) a signature may name, as 16 lower-case digits.
    pub(crate) fn signing_key_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        if self.primary_can_sign && !matches!(self.primary.material, Material::Other(_)) {
            ids.push(hex_lower(&self.primary.key_id()));
        }
        for sub in self.subkeys.iter().filter(|s| s.bound && s.can_sign) {
            ids.push(hex_lower(&sub.packet.key_id()));
        }
        ids
    }

    /// The key (primary or subkey) with this key id, if it can sign, with its state at `signed_at`.
    pub(crate) fn signer(&self, key_id: &[u8; 8], signed_at: u32) -> Option<(&KeyPacket, KeyState)> {
        let primary_state = self.state_of(self.primary.created, self.expiry, self.revoked, signed_at);
        if self.primary.key_id() == *key_id {
            let state = if !self.primary_can_sign || matches!(self.primary.material, Material::Other(_)) {
                KeyState::NotForSigning
            } else {
                primary_state
            };
            return Some((&self.primary, state));
        }
        let sub = self.subkeys.iter().find(|s| s.packet.key_id() == *key_id)?;
        let expiry = sub.expiry;
        let own = self.state_of(sub.packet.created, expiry, sub.revoked, signed_at);
        let state = if !sub.bound || !sub.can_sign {
            KeyState::NotForSigning
        } else if primary_state != KeyState::Usable {
            // A subkey is only as good as its primary.
            primary_state
        } else {
            own
        };
        Some((&sub.packet, state))
    }

    fn state_of(&self, created: u32, expiry: Option<u32>, revoked: Option<Revocation>, at: u32) -> KeyState {
        if let Some(rev) = revoked
            && (!rev.soft || at >= rev.at)
        {
            return KeyState::Revoked;
        }
        if created > at.saturating_add(86_400) {
            return KeyState::NotYetValid;
        }
        // The expiry is counted from the creation of the key packet it belongs to; for a subkey the binding
        // signature's value is relative to the subkey's creation, for the primary to the primary's.
        if let Some(secs) = expiry
            && u64::from(created) + u64::from(secs) <= u64::from(at)
        {
            return KeyState::Expired;
        }
        KeyState::Usable
    }
}

fn revocation_of(sig: &SigPacket) -> Revocation {
    Revocation {
        at: sig.created.unwrap_or(0),
        soft: matches!(sig.revocation_reason, Some(1 | 3)),
    }
}

pub(crate) fn hex_upper(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod subpacket_tests {
    use super::SigPacket;

    /// A version 4 signature body of type 0 (EdDSA, SHA-256) with the given hashed and unhashed areas.
    fn body(hashed: &[u8], unhashed: &[u8]) -> Vec<u8> {
        let mut out = vec![4, 0, 22, 8];
        out.extend_from_slice(&(hashed.len() as u16).to_be_bytes());
        out.extend_from_slice(hashed);
        out.extend_from_slice(&(unhashed.len() as u16).to_be_bytes());
        out.extend_from_slice(unhashed);
        out.extend_from_slice(&[0xab, 0xcd]);
        // Two one-byte MPIs.
        out.extend_from_slice(&[0, 8, 1, 0, 8, 1]);
        out
    }

    const CREATED_2020: [u8; 6] = [5, 2, 0x5e, 0x0b, 0xe1, 0x00];
    const CREATED_2030: [u8; 6] = [5, 2, 0x7d, 0x2b, 0x75, 0x00];
    const KEY_FLAGS_SIGN: [u8; 3] = [2, 27, 0x02];
    const ISSUER: [u8; 10] = [9, 16, 1, 2, 3, 4, 5, 6, 7, 8];

    #[test]
    fn times_and_flags_count_only_when_they_are_hashed() {
        // Only the unhashed area carries them: anyone could have put them there.
        let unhashed = [CREATED_2030.as_slice(), &KEY_FLAGS_SIGN, &[5, 9, 0, 0, 0, 1]].concat();
        let sig = SigPacket::parse(&body(&[], &unhashed)).unwrap();
        assert_eq!(sig.created, None);
        assert_eq!(sig.key_flags, None);
        assert_eq!(sig.key_expiry, None);
    }

    #[test]
    fn a_hashed_value_is_not_overridden_by_an_unhashed_one() {
        let sig = SigPacket::parse(&body(&CREATED_2020, &CREATED_2030)).unwrap();
        assert_eq!(sig.created, Some(0x5e0b_e100));
    }

    #[test]
    fn the_issuer_hint_is_read_from_the_unhashed_area() {
        let sig = SigPacket::parse(&body(&CREATED_2020, &ISSUER)).unwrap();
        assert_eq!(sig.issuer_id, Some([1, 2, 3, 4, 5, 6, 7, 8]));
    }
}
