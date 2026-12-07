//! Reading an OpenSSH key revocation list (KRL): the binary form of a `RevokedHostKeys` file
//! that `ssh-keygen -k` writes, as OpenSSH's `PROTOCOL.krl` describes it and its `krl.c`
//! reads it.
//!
//! Every section that can revoke a host key or a host certificate is read: keys listed
//! whole, by SHA-1 or by SHA-256 hash of their blob, and certificates by serial (lists,
//! ranges and bitmaps) or by key ID under the CA that signed them, or under any CA. A file
//! that does not start with the KRL magic is not a KRL ([`parse`] gives `None`), so the caller
//! reads it as a list of public keys, as `ssh` does. Anything else this reader cannot follow
//! (another format version, an unknown section, a critical extension, a truncated field) is
//! an error, and `ssh` refuses the connection then: a revocation list that cannot be read must
//! not let a revoked key through.

use std::collections::HashSet;

/// The first eight bytes of every KRL: `SSHKRL\n\0`.
const MAGIC: &[u8; 8] = b"SSHKRL\n\0";
/// The one format version there is.
const FORMAT_VERSION: u32 = 1;

// The top-level sections.
const SECTION_CERTIFICATES: u8 = 1;
const SECTION_EXPLICIT_KEY: u8 = 2;
const SECTION_FINGERPRINT_SHA1: u8 = 3;
const SECTION_SIGNATURE: u8 = 4;
const SECTION_FINGERPRINT_SHA256: u8 = 5;
const SECTION_EXTENSION: u8 = 255;

// The sections inside a certificates section.
const CERT_SERIAL_LIST: u8 = 0x20;
const CERT_SERIAL_RANGE: u8 = 0x21;
const CERT_SERIAL_BITMAP: u8 = 0x22;
const CERT_KEY_ID: u8 = 0x23;
const CERT_EXTENSION: u8 = 0x39;

/// A KRL as far as host keys are concerned.
#[derive(Clone, Debug, Default)]
pub(crate) struct Krl {
    /// Key blobs revoked whole, as a key's plain (not certificate) blob reads.
    explicit: HashSet<Vec<u8>>,
    /// SHA-1 and SHA-256 hashes of revoked key blobs.
    sha1: HashSet<Vec<u8>>,
    sha256: HashSet<Vec<u8>>,
    /// The certificates revoked, by the CA that signed them.
    certificates: Vec<RevokedCertificates>,
}

/// The certificates of one CA that a KRL revokes.
#[derive(Clone, Debug, Default)]
struct RevokedCertificates {
    /// The CA's key blob; `None` for every CA, which a KRL may say for key IDs.
    ca: Option<Vec<u8>>,
    serials: Vec<Serials>,
    key_ids: HashSet<String>,
}

/// Revoked serial numbers, as a section gives them.
#[derive(Clone, Debug)]
enum Serials {
    /// From the first to the second, both included (a list gives one-number ranges).
    Range(u64, u64),
    /// Bit `n` of the number in `bits` (big-endian, as an SSH `mpint`) revokes serial
    /// `offset + n`.
    Bitmap { offset: u64, bits: Vec<u8> },
}

impl Serials {
    fn contains(&self, serial: u64) -> bool {
        match self {
            Serials::Range(lo, hi) => (*lo..=*hi).contains(&serial),
            Serials::Bitmap { offset, bits } => {
                let Some(n) = serial.checked_sub(*offset) else {
                    return false;
                };
                let byte = usize::try_from(n / 8).ok().and_then(|i| bits.len().checked_sub(i + 1));
                byte.is_some_and(|b| bits[b] & (1 << (n % 8)) != 0)
            }
        }
    }
}

/// Why a KRL revokes a key or certificate, for the error text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KrlRevokes {
    /// The key itself, listed whole.
    Key,
    KeySha1,
    KeySha256,
    /// A certificate's serial number under its CA.
    Serial(u64),
    /// A certificate's key ID under its CA.
    KeyId(String),
}

impl Krl {
    /// Whether the KRL revokes the key whose plain blob is `blob`, and how.
    pub(crate) fn key(&self, blob: &[u8]) -> Option<KrlRevokes> {
        use sha1::Digest;
        if self.explicit.contains(blob) {
            return Some(KrlRevokes::Key);
        }
        if self.sha1.contains(sha1::Sha1::digest(blob).as_slice()) {
            return Some(KrlRevokes::KeySha1);
        }
        let sha256 = russh::keys::HashAlg::Sha256.digest(blob);
        self.sha256.contains(&sha256).then_some(KrlRevokes::KeySha256)
    }

    /// Whether the KRL revokes a certificate signed by the CA whose blob is `ca`, with
    /// `serial` and `key_id`, by either. A serial of 0 is never revoked by number: it is what a
    /// CA writes when it gives none (`is_cert_revoked` in `krl.c`).
    pub(crate) fn certificate(&self, ca: &[u8], serial: u64, key_id: &str) -> Option<KrlRevokes> {
        for rc in self.certificates.iter().filter(|rc| rc.ca.as_deref().is_none_or(|c| c == ca)) {
            if rc.key_ids.contains(key_id) {
                return Some(KrlRevokes::KeyId(key_id.to_owned()));
            }
            if serial != 0 && rc.serials.iter().any(|s| s.contains(serial)) {
                return Some(KrlRevokes::Serial(serial));
            }
        }
        None
    }
}

/// Reads `data` as a KRL. `Ok(None)` when it does not start with the KRL magic: then it is
/// a list of public keys, if anything.
pub(crate) fn parse(data: &[u8]) -> Result<Option<Krl>, String> {
    let Some(rest) = data.strip_prefix(MAGIC) else {
        return Ok(None);
    };
    let mut r = Reader(rest);
    let version = r.u32()?;
    if version != FORMAT_VERSION {
        return Err(format!("it is a KRL of format version {version}, which this reader does not know"));
    }
    // The KRL's own version, when it was made, its flags, a reserved field and a comment.
    r.u64()?;
    r.u64()?;
    r.u64()?;
    r.string()?;
    r.string()?;
    let mut krl = Krl::default();
    let mut signed = false;
    while !r.is_empty() {
        let kind = r.u8()?;
        let mut s = Reader(r.string()?);
        // Signatures come last; what follows the first one is signatures too.
        if signed && kind != SECTION_SIGNATURE {
            return Err(format!("section {kind} follows a signature"));
        }
        match kind {
            SECTION_CERTIFICATES => krl.certificates.push(certificates(&mut s)?),
            SECTION_EXPLICIT_KEY => {
                while !s.is_empty() {
                    krl.explicit.insert(s.string()?.to_vec());
                }
            }
            SECTION_FINGERPRINT_SHA1 => hashes(&mut s, 20, &mut krl.sha1)?,
            SECTION_FINGERPRINT_SHA256 => hashes(&mut s, 32, &mut krl.sha256)?,
            // A signature vouches for the list; it revokes nothing, and `ssh` does not ask
            // for one.
            SECTION_SIGNATURE => signed = true,
            SECTION_EXTENSION => extension(&mut s)?,
            other => return Err(format!("it has a section of type {other}, which this reader does not know")),
        }
    }
    Ok(Some(krl))
}

/// A certificates section: the CA, then its sections of serials and key IDs.
fn certificates(s: &mut Reader) -> Result<RevokedCertificates, String> {
    let ca = s.string()?;
    s.string()?; // reserved
    let mut rc = RevokedCertificates { ca: (!ca.is_empty()).then(|| ca.to_vec()), ..RevokedCertificates::default() };
    while !s.is_empty() {
        let kind = s.u8()?;
        let mut c = Reader(s.string()?);
        match kind {
            CERT_SERIAL_LIST => {
                while !c.is_empty() {
                    let n = c.u64()?;
                    rc.serials.push(Serials::Range(n, n));
                }
            }
            CERT_SERIAL_RANGE => {
                let (lo, hi) = (c.u64()?, c.u64()?);
                if lo > hi {
                    return Err(format!("a serial range runs backwards ({lo} to {hi})"));
                }
                rc.serials.push(Serials::Range(lo, hi));
            }
            CERT_SERIAL_BITMAP => {
                let offset = c.u64()?;
                let bits = c.string()?;
                // An mpint whose first bit is set is negative, which no bitmap is.
                if bits.first().is_some_and(|b| b & 0x80 != 0) {
                    return Err("a serial bitmap is negative".to_owned());
                }
                rc.serials.push(Serials::Bitmap { offset, bits: bits.to_vec() });
            }
            CERT_KEY_ID => {
                while !c.is_empty() {
                    let id = c.string()?;
                    rc.key_ids.insert(String::from_utf8_lossy(id).into_owned());
                }
            }
            CERT_EXTENSION => extension(&mut c)?,
            other => return Err(format!("it has a certificate section of type {other:#x}, which this reader does not know")),
        }
        if !c.is_empty() {
            return Err(format!("a certificate section of type {kind:#x} has bytes left over"));
        }
    }
    Ok(rc)
}

/// A section of hashes, `len` bytes each.
fn hashes(s: &mut Reader, len: usize, into: &mut HashSet<Vec<u8>>) -> Result<(), String> {
    while !s.is_empty() {
        let h = s.string()?;
        if h.len() != len {
            return Err(format!("a key hash is {} bytes long, not {len}", h.len()));
        }
        into.insert(h.to_vec());
    }
    Ok(())
}

/// An extension: one that is not critical is passed over, as `ssh` does; a critical one
/// cannot be, as this reader does not know what it would revoke.
fn extension(s: &mut Reader) -> Result<(), String> {
    let name = String::from_utf8_lossy(s.string()?).into_owned();
    let critical = s.u8()? != 0;
    s.string()?;
    if critical {
        return Err(format!("it has the critical extension \"{name}\", which this reader does not know"));
    }
    Ok(())
}

/// The fields of the SSH wire format, from the front of a byte slice.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.0.len() < n {
            return Err("it ends in the middle of a field".to_owned());
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap_or_default()))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap_or_default()))
    }

    /// A length-prefixed string of bytes.
    fn string(&mut self) -> Result<&'a [u8], String> {
        let n = self.u32()? as usize;
        self.take(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A KRL built by hand, section by section, for what `ssh-keygen` does not write: a
    /// wildcard CA, extensions, a truncated or unknown section.
    #[derive(Default)]
    struct Builder(Vec<u8>);

    fn string(out: &mut Vec<u8>, s: &[u8]) {
        out.extend_from_slice(&(s.len() as u32).to_be_bytes());
        out.extend_from_slice(s);
    }

    impl Builder {
        fn header(version: u32) -> Builder {
            let mut b = MAGIC.to_vec();
            b.extend_from_slice(&version.to_be_bytes());
            b.extend_from_slice(&[0; 24]);
            string(&mut b, b"");
            string(&mut b, b"a comment");
            Builder(b)
        }

        fn section(mut self, kind: u8, data: &[u8]) -> Builder {
            self.0.push(kind);
            string(&mut self.0, data);
            self
        }
    }

    /// The data of a certificates section for `ca` (empty for any CA) with `sections`.
    fn certs(ca: &[u8], sections: &[(u8, Vec<u8>)]) -> Vec<u8> {
        let mut d = Vec::new();
        string(&mut d, ca);
        string(&mut d, b"");
        for (kind, data) in sections {
            d.push(*kind);
            string(&mut d, data);
        }
        d
    }

    fn extension_data(name: &str, critical: bool) -> Vec<u8> {
        let mut d = Vec::new();
        string(&mut d, name.as_bytes());
        d.push(u8::from(critical));
        string(&mut d, b"whatever");
        d
    }

    #[test]
    fn a_file_without_the_magic_is_no_krl() {
        assert!(parse(b"ssh-ed25519 AAAA...\n").unwrap().is_none());
        assert!(parse(b"").unwrap().is_none());
    }

    /// Key IDs under an empty CA key hold for certificates of every CA; serial 0 is never
    /// revoked by number.
    #[test]
    fn a_wildcard_ca_revokes_key_ids_of_every_ca() {
        let mut ids = Vec::new();
        string(&mut ids, b"lost-laptop");
        let mut range = 1u64.to_be_bytes().to_vec();
        range.extend_from_slice(&u64::MAX.to_be_bytes());
        let krl = Builder::header(1).section(SECTION_CERTIFICATES, &certs(b"", &[(CERT_KEY_ID, ids), (CERT_SERIAL_RANGE, range)])).0;
        let krl = parse(&krl).unwrap().unwrap();
        assert_eq!(krl.certificate(b"any ca", 0, "lost-laptop"), Some(KrlRevokes::KeyId("lost-laptop".into())));
        assert_eq!(krl.certificate(b"other ca", 7, "fine"), Some(KrlRevokes::Serial(7)));
        assert_eq!(krl.certificate(b"other ca", 0, "fine"), None);
    }

    /// Bit n of a bitmap is serial offset + n, counted from the end of the big-endian number.
    #[test]
    fn bitmaps_count_from_the_lowest_bit() {
        let mut data = 100u64.to_be_bytes().to_vec();
        string(&mut data, &[0x01, 0x80, 0x01]);
        let krl = Builder::header(1).section(SECTION_CERTIFICATES, &certs(b"ca", &[(CERT_SERIAL_BITMAP, data)])).0;
        let krl = parse(&krl).unwrap().unwrap();
        let revoked: Vec<u64> = (90..130).filter(|&s| krl.certificate(b"ca", s, "").is_some()).collect();
        assert_eq!(revoked, [100, 115, 116]);
        assert_eq!(krl.certificate(b"other", 100, ""), None);
    }

    /// Extensions that are not critical are passed over, inside a certificates section too; a
    /// critical one, another format version, an unknown section, a field cut short or a
    /// backwards range cannot be read.
    #[test]
    fn what_cannot_be_followed_is_an_error() {
        let fine = Builder::header(1)
            .section(SECTION_EXTENSION, &extension_data("later@example", false))
            .section(SECTION_CERTIFICATES, &certs(b"ca", &[(CERT_EXTENSION, extension_data("x@example", false))]))
            .section(SECTION_SIGNATURE, b"anything");
        assert!(parse(&fine.0).unwrap().is_some());

        let critical = Builder::header(1).section(SECTION_EXTENSION, &extension_data("must@example", true));
        assert!(parse(&critical.0).unwrap_err().contains("must@example"));
        let critical = Builder::header(1).section(SECTION_CERTIFICATES, &certs(b"ca", &[(CERT_EXTENSION, extension_data("must@example", true))]));
        assert!(parse(&critical.0).is_err());
        assert!(parse(&Builder::header(2).0).unwrap_err().contains("version 2"));
        assert!(parse(&Builder::header(1).section(7, b"").0).unwrap_err().contains("type 7"));
        assert!(parse(&Builder::header(1).section(SECTION_CERTIFICATES, &certs(b"ca", &[(0x30, Vec::new())])).0).is_err());
        let after_signature = Builder::header(1).section(SECTION_SIGNATURE, b"sig").section(SECTION_EXPLICIT_KEY, b"");
        assert!(parse(&after_signature.0).is_err());
        let mut cut = Builder::header(1).section(SECTION_FINGERPRINT_SHA1, &[0; 24]).0;
        cut.truncate(cut.len() - 3);
        assert!(parse(&cut).unwrap_err().contains("middle"));
        let mut short_hash = Vec::new();
        string(&mut short_hash, &[0; 19]);
        assert!(parse(&Builder::header(1).section(SECTION_FINGERPRINT_SHA1, &short_hash).0).is_err());
        let mut backwards = 9u64.to_be_bytes().to_vec();
        backwards.extend_from_slice(&3u64.to_be_bytes());
        assert!(parse(&Builder::header(1).section(SECTION_CERTIFICATES, &certs(b"ca", &[(CERT_SERIAL_RANGE, backwards)])).0).is_err());
        assert!(parse(&MAGIC[..]).is_err());
    }
}
