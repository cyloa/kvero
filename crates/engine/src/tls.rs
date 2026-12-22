//! TLS client settings for database connections: one stack (`rustls`) with one crypto provider
//! (`aws-lc-rs`), as everywhere in the project. The one exception is the OpenSSL connector of a
//! SQL Server profile with `tls_legacy` (`legacy_connector`, only with the `legacy-tls` feature),
//! for servers that know only TLS that `rustls` does not speak.
//!
//! A TLS 1.3 handshake offers the hybrid post-quantum key exchange `X25519MLKEM768` first
//! (`rustls`'s `prefer-post-quantum`, PLAN-AWS-LC section 2), with an `X25519` key share beside
//! it, so a server that does not know the hybrid but takes `X25519` needs no other round trip.
//! One that wants P-256 (PostgreSQL 17, MySQL 8.4, Azure's endpoints) asks for it again, as it
//! did before the hybrid was offered.
//!
//! The modes follow libpq: `prefer` and `require` encrypt without checking the certificate,
//! `verify` checks it against the trusted roots and the database host name as written in the
//! connection profile (never the tunnel's local end).
//!
//! What each mode means is decided here: [`verifying`] is `verify`'s configuration and
//! [`unchecked`] that of `prefer` and `require`; [`for_mode`] picks one for a driver that does
//! exactly what the profile's mode says (PostgreSQL). SQL Server encrypts its login also with
//! `off`, so it takes [`unchecked`] for every mode but `verify`. `mysql_async` builds its own
//! `rustls` configuration and takes none of ours: the MySQL driver hands it [`roots_der`] for
//! `verify`, the same roots in the same order, and for `prefer` and `require` its own way of
//! taking any certificate, which still checks the handshake's signature with the certificate's
//! key, as [`unchecked`] does.

use std::fmt::Display;
use std::path::Path;
use std::sync::Arc;

use kvero_core::config::TlsMode;
use kvero_core::driver::{CertificateProblem, DbError, Obstacle, Stage};
#[cfg(feature = "legacy-tls")]
use openssl::error::ErrorStack;
#[cfg(feature = "legacy-tls")]
use openssl::ssl::{SslConnector, SslMethod, SslOptions, SslVerifyMode, SslVersion};
#[cfg(feature = "legacy-tls")]
use openssl::x509::X509;
#[cfg(feature = "legacy-tls")]
use openssl::x509::store::X509StoreBuilder;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, ConfigBuilder, DigitallySignedStruct, RootCertStore, SignatureScheme, WantsVerifier};

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// A configuration with `provider` and the protocol versions `rustls` holds safe (TLS 1.2 and
/// 1.3), still to be told how it checks the server.
fn builder(provider: Arc<CryptoProvider>) -> Result<ConfigBuilder<ClientConfig, WantsVerifier>, DbError> {
    ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().map_err(|e| DbError::new(Stage::Tls, e.to_string()))
}

/// The client configuration of `verify`: the certificate is checked against the trusted roots
/// ([`roots_der`]: `ca_file` alone when the profile names one) and against the name the
/// connection is opened for ([`server_name`]).
pub(crate) fn verifying(ca_file: Option<&str>) -> Result<Arc<ClientConfig>, DbError> {
    let roots = roots(ca_file)?;
    Ok(Arc::new(builder(provider())?.with_root_certificates(roots).with_no_client_auth()))
}

/// The client configuration of `prefer` and `require`: any certificate is taken, but the server
/// must still prove that it holds the certificate's key ([`Unchecked`]).
pub(crate) fn unchecked() -> Result<Arc<ClientConfig>, DbError> {
    let provider = provider();
    let verifier = Arc::new(Unchecked(provider.signature_verification_algorithms));
    Ok(Arc::new(builder(provider)?.dangerous().with_custom_certificate_verifier(verifier).with_no_client_auth()))
}

/// The client configuration of `mode`, for a driver that does exactly what the mode says: `None`
/// for [`TlsMode::Off`].
pub(crate) fn for_mode(mode: TlsMode, ca_file: Option<&str>) -> Result<Option<Arc<ClientConfig>>, DbError> {
    match mode {
        TlsMode::Off => Ok(None),
        TlsMode::Prefer | TlsMode::Require => unchecked().map(Some),
        TlsMode::Verify => verifying(ca_file).map(Some),
    }
}

/// The roots `verify` trusts, as certificates: those of the profile's CA file alone when it
/// names one ([`ca_roots`]), else the system's ([`system_roots`]). `None` when the system has
/// none: the built-in roots (Mozilla's list, `webpki-roots`) are trusted then, which come as
/// trust anchors, not certificates.
pub(crate) fn roots_der(ca_file: Option<&str>) -> Result<Option<Vec<CertificateDer<'static>>>, DbError> {
    match ca_file {
        Some(f) => ca_roots(f).map(Some),
        None => Ok(system_roots()),
    }
}

/// The trusted roots of [`verifying`]: [`roots_der`], else the built-in ones.
fn roots(ca_file: Option<&str>) -> Result<RootCertStore, DbError> {
    Ok(store(roots_der(ca_file)?))
}

/// A root store of `certs`, or of the built-in roots for `None`.
fn store(certs: Option<Vec<CertificateDer<'static>>>) -> RootCertStore {
    let mut store = RootCertStore::empty();
    match certs {
        Some(certs) => {
            store.add_parsable_certificates(certs);
        }
        None => store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    }
    store
}

/// The certificates of the CA file `f` (`~` allowed) that can be a root, in the file's order. A
/// file that cannot be read, is no PEM, or holds no such certificate is an error, in the same
/// words for every engine.
fn ca_roots(f: &str) -> Result<Vec<CertificateDer<'static>>, DbError> {
    let path = kvero_platform::paths::expand_tilde(f);
    let certs = usable_roots(load_pem(&path).map_err(|e| unreadable_ca(f, e))?);
    if certs.is_empty() {
        return Err(no_ca_certificate(&path));
    }
    Ok(certs)
}

/// The error of a CA file at `path` that holds no certificate to trust.
fn no_ca_certificate(path: &Path) -> DbError {
    DbError::new(Stage::Tls, format!("no CA certificate in {}", path.display()))
}

/// The error of the CA file `f` when it cannot be read, or not as PEM, for `e`.
fn unreadable_ca(f: &str, e: impl Display) -> DbError {
    DbError::new(Stage::Tls, format!("cannot read the CA file {}: {e}", kvero_platform::paths::expand_tilde(f).display()))
}

/// The OpenSSL connector of a SQL Server profile with `tls_legacy`, for a server that refused the
/// `rustls` handshake: as the .NET and ODBC drivers on Linux do with a lowered OpenSSL
/// configuration, it also offers TLS 1.0 and 1.1, CBC ciphers, RSA key exchange, SHA-1
/// signatures and short keys (security level 0), and goes on with a server that does not know
/// secure renegotiation (RFC 5746). Only for this connection: nothing changes OpenSSL's settings
/// for the process.
///
/// With `verify` the certificate and the host name are checked as for `rustls`: against
/// `ca_file` alone when the profile names one, else the system's roots. Otherwise nothing of the
/// certificate is checked, as `prefer` and `require` do.
#[cfg(feature = "legacy-tls")]
pub(crate) fn legacy_connector(verify: bool, ca_file: Option<&str>) -> Result<SslConnector, DbError> {
    let err = |e: ErrorStack| DbError::new(Stage::Tls, format!("cannot set up outdated TLS: {e}"));
    let mut b = SslConnector::builder(SslMethod::tls_client()).map_err(err)?;
    b.set_security_level(0);
    b.set_min_proto_version(Some(SslVersion::TLS1)).map_err(err)?;
    b.set_cipher_list("DEFAULT:@SECLEVEL=0").map_err(err)?;
    b.set_options(SslOptions::ALLOW_UNSAFE_LEGACY_RENEGOTIATION | SslOptions::from_bits_retain(openssl_sys::SSL_OP_LEGACY_SERVER_CONNECT));
    if !verify {
        b.set_verify(SslVerifyMode::NONE);
    } else if let Some(f) = ca_file {
        // The builder starts out with the system's roots; the profile's CA file replaces them.
        // OpenSSL reads it itself: this is the way to old servers, whose CA file may be old too
        // (the `X509 CERTIFICATE` heading, a root `rustls` would not take), and OpenSSL trusts
        // what it always did. The errors read as for every other connection.
        let path = kvero_platform::paths::expand_tilde(f);
        let pem = std::fs::read(&path).map_err(|e| unreadable_ca(f, e))?;
        let certs = X509::stack_from_pem(&pem).map_err(|e| unreadable_ca(f, e))?;
        if certs.is_empty() {
            return Err(no_ca_certificate(&path));
        }
        let mut store = X509StoreBuilder::new().map_err(err)?;
        for c in certs {
            store.add_cert(c).map_err(err)?;
        }
        b.set_verify_cert_store(store.build()).map_err(err)?;
    } else {
        // The builder's roots are the system's files where it has them (Linux); where the
        // system keeps its roots in a store (Windows), they are added from there. A root that
        // is there twice is no error.
        for der in kvero_platform::certs::system_roots() {
            if let Ok(c) = X509::from_der(&der) {
                let _ = b.cert_store_mut().add_cert(c);
            }
        }
    }
    Ok(b.build())
}

/// Why the server's certificate was not accepted, when `e` or one of its causes is `rustls`
/// saying so. An `io::Error` holds the error it was made from without naming it as its cause.
pub(crate) fn certificate_problem(e: &(dyn std::error::Error + 'static)) -> Option<Obstacle> {
    let mut cur = Some(e);
    while let Some(e) = cur {
        let inner = e.downcast_ref::<std::io::Error>().and_then(|io| io.get_ref());
        let found = e.downcast_ref::<rustls::Error>().or_else(|| inner.and_then(|i| i.downcast_ref::<rustls::Error>()));
        if let Some(rustls::Error::InvalidCertificate(why)) = found {
            return problem_of(why);
        }
        cur = e.source();
    }
    None
}

/// [`certificate_problem`] for `tiberius`, which gives the error of the handshake as a text
/// only: `rustls`'s own words in it, which are the same on every machine.
pub(crate) fn certificate_problem_in(text: &str) -> Option<Obstacle> {
    let why = text.split_once("invalid peer certificate: ")?.1;
    let starts = |words: &str| why.starts_with(words);
    let problem = if starts("UnknownIssuer") {
        CertificateProblem::Untrusted
    } else if starts("certificate not valid for") || starts("NotValidForName") {
        CertificateProblem::OtherName
    } else if starts("certificate expired") || starts("Expired") {
        CertificateProblem::Expired
    } else if starts("certificate not valid yet") || starts("NotValidYet") {
        CertificateProblem::NotYetValid
    } else {
        return None;
    };
    Some(Obstacle::Certificate(problem))
}

fn problem_of(why: &CertificateError) -> Option<Obstacle> {
    use CertificateError as E;
    let problem = match why {
        E::UnknownIssuer => CertificateProblem::Untrusted,
        E::NotValidForName | E::NotValidForNameContext { .. } => CertificateProblem::OtherName,
        E::Expired | E::ExpiredContext { .. } => CertificateProblem::Expired,
        E::NotValidYet | E::NotValidYetContext { .. } => CertificateProblem::NotYetValid,
        _ => return None,
    };
    Some(Obstacle::Certificate(problem))
}

/// The name the certificate must carry: the database host from the profile.
pub(crate) fn server_name(host: &str) -> Result<ServerName<'static>, DbError> {
    ServerName::try_from(host.to_string()).map_err(|e| DbError::new(Stage::Tls, format!("\"{host}\" cannot be checked against a certificate: {e}")))
}

/// The certificates of the PEM file at `path`; other sections (keys, CRLs) are passed over.
fn load_pem(path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    let pem = std::fs::read(path).map_err(|e| e.to_string())?;
    CertificateDer::pem_slice_iter(&pem).collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
}

/// Those of `certs` that `rustls` can take as a root, in their order.
fn usable_roots(certs: Vec<CertificateDer<'static>>) -> Vec<CertificateDer<'static>> {
    certs.into_iter().filter(|c| RootCertStore::empty().add(c.clone()).is_ok()).collect()
}

/// The certificates of the first system CA bundle that has any usable ones
/// ([`kvero_platform::paths::ca_bundles`]), else of the system's certificate store
/// ([`kvero_platform::certs::system_roots`], Windows), without those `rustls` cannot use as a
/// root. `None` when the system has none: the caller falls back to the built-in roots.
fn system_roots() -> Option<Vec<CertificateDer<'static>>> {
    let bundles = kvero_platform::paths::ca_bundles().into_iter().filter_map(|path| load_pem(&path).ok());
    let store = std::iter::once_with(|| kvero_platform::certs::system_roots().into_iter().map(CertificateDer::from).collect());
    bundles.chain(store).map(usable_roots).find(|usable| !usable.is_empty())
}

/// Accepts any certificate (modes `prefer` and `require`) but still checks that the server holds
/// its key, so the session is at least encrypted to whoever answered.
///
/// The key is read from the certificate here rather than by `rustls`, which parses the whole
/// certificate first and refuses anything but X.509 v3: the certificate SQL Server makes for
/// itself when none is configured is a v1 one, so no stock SQL Server could be reached.
#[derive(Debug)]
struct Unchecked(WebPkiSupportedAlgorithms);

impl ServerCertVerifier for Unchecked {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_with_key(&self.0, message, cert, dss.scheme, dss.signature())
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        // TLS 1.3 forbids SHA-224 and older hashes (first byte 0 to 3) and RSA PKCS#1 (second
        // byte 1), RFC 8446 section 4.2.3; `rustls` keeps its own test of this private.
        let [hash, sign] = u16::from(dss.scheme).to_be_bytes();
        if hash <= 3 || sign == 1 {
            return Err(rustls::PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme.into());
        }
        verify_with_key(&self.0, message, cert, dss.scheme, dss.signature())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_schemes()
    }
}

/// Checks `signature` over `message` with the public key in `cert`, as `rustls` does but without
/// its checks on the rest of the certificate. Of the algorithms `scheme` may mean (in TLS 1.2 an
/// ECDSA scheme does not name the curve), the one made for the key's type is used.
fn verify_with_key(
    algs: &WebPkiSupportedAlgorithms,
    message: &[u8],
    cert: &CertificateDer<'_>,
    scheme: SignatureScheme,
    signature: &[u8],
) -> Result<HandshakeSignatureValid, rustls::Error> {
    let (key_alg, key) = public_key(cert).ok_or(rustls::Error::InvalidCertificate(CertificateError::BadEncoding))?;
    let candidates =
        algs.mapping.iter().find(|(s, _)| *s == scheme).map(|(_, a)| *a).ok_or(rustls::PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme)?;
    let alg = candidates.iter().find(|a| a.public_key_alg_id().as_ref() == key_alg).ok_or(rustls::Error::InvalidCertificate(CertificateError::BadSignature))?;
    alg.verify_signature(key, message, signature)
        .map(|()| HandshakeSignatureValid::assertion())
        .map_err(|_| rustls::Error::InvalidCertificate(CertificateError::BadSignature))
}

/// The subject's public key in a DER certificate: the contents of its algorithm identifier and
/// the key itself, the two parts a signature algorithm checks against. Only the fields before it
/// are walked, so the version and extensions do not matter.
fn public_key(cert: &[u8]) -> Option<(&[u8], &[u8])> {
    const SEQUENCE: u8 = 0x30;
    let (cert, _) = der(cert, SEQUENCE)?;
    let (mut tbs, _) = der(cert, SEQUENCE)?;
    // The explicit version tag [0] is there in v2 and v3 certificates only.
    if tbs.first() == Some(&0xa0) {
        tbs = der(tbs, 0xa0)?.1;
    }
    // serialNumber, signature, issuer, validity, subject.
    for tag in [0x02, SEQUENCE, SEQUENCE, SEQUENCE, SEQUENCE] {
        tbs = der(tbs, tag)?.1;
    }
    let (spki, _) = der(tbs, SEQUENCE)?;
    let (alg, rest) = der(spki, SEQUENCE)?;
    let (bits, _) = der(rest, 0x03)?;
    // A key is a whole number of bytes: the bit string's count of unused bits must be zero.
    match bits.split_first() {
        Some((0, key)) => Some((alg, key)),
        _ => None,
    }
}

/// Reads one DER element with tag `tag` from the front of `input`: its contents and what follows.
fn der(input: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (&t, rest) = input.split_first()?;
    if t != tag {
        return None;
    }
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (first as usize, rest)
    } else {
        let n = (first & 0x7f) as usize;
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n].iter().fold(0usize, |l, b| (l << 8) | *b as usize);
        (len, &rest[n..])
    };
    (rest.len() >= len).then(|| rest.split_at(len))
}

#[cfg(test)]
mod tests {
    use kvero_core::config::TlsMode;
    use kvero_core::driver::{CertificateProblem, Obstacle, Stage};
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::{PemObject, SliceIter};

    /// Why a certificate was not accepted is found in the error as the drivers hand it over (an
    /// I/O error of the handshake, or one that names it as its cause), and in `rustls`'s words
    /// where only those are left: this fails when a new `rustls` writes them otherwise. Other
    /// TLS failures say nothing of the certificate.
    #[test]
    fn why_a_certificate_was_not_accepted() {
        use CertificateProblem::*;
        use rustls::pki_types::{ServerName, UnixTime};
        use rustls::{CertificateError as E, Error};
        let at = |secs| UnixTime::since_unix_epoch(std::time::Duration::from_secs(secs));
        let name = ServerName::try_from("db.example").unwrap();
        for (why, problem) in [
            (E::UnknownIssuer, Some(Untrusted)),
            (E::NotValidForName, Some(OtherName)),
            (E::NotValidForNameContext { expected: name, presented: vec!["other.example".into()] }, Some(OtherName)),
            (E::Expired, Some(Expired)),
            (E::ExpiredContext { time: at(200), not_after: at(100) }, Some(Expired)),
            (E::NotValidYet, Some(NotYetValid)),
            (E::NotValidYetContext { time: at(100), not_before: at(200) }, Some(NotYetValid)),
            (E::Revoked, None),
        ] {
            let want = problem.map(Obstacle::Certificate);
            let e = Error::InvalidCertificate(why);
            assert_eq!(super::certificate_problem_in(&e.to_string()), want, "{e}");
            assert_eq!(super::certificate_problem(&e), want, "{e}");
            let io = std::io::Error::new(std::io::ErrorKind::InvalidData, e);
            assert_eq!(super::certificate_problem(&io), want, "{io}");
            assert_eq!(super::certificate_problem(&mysql_async::Error::from(io)), want);
        }
        let other = Error::HandshakeNotComplete;
        assert_eq!((super::certificate_problem(&other), super::certificate_problem_in(&other.to_string())), (None, None));
    }

    /// Every TLS 1.3 handshake offers the hybrid post-quantum key exchange first: ours, and
    /// `mysql_async`'s, which builds its configuration from `rustls`'s default provider. This
    /// fails when `prefer-post-quantum` is taken from the engine's `rustls` features, and panics
    /// when a second provider (`ring`) comes into the build, which `rustls` cannot choose
    /// between.
    #[test]
    fn the_hybrid_post_quantum_key_exchange_comes_first() {
        use rustls::NamedGroup;

        assert_eq!(super::provider().kx_groups.first().map(|g| g.name()), Some(NamedGroup::X25519MLKEM768));
        // The call `mysql_async` makes (`io/tls/rustls_io.rs`), which rustls 0.23.49 deprecated
        // for naming no provider; it is the one whose provider this checks.
        #[allow(deprecated)]
        let mysql = rustls::ClientConfig::builder().with_root_certificates(rustls::RootCertStore::empty()).with_no_client_auth();
        assert_eq!(mysql.crypto_provider().kx_groups.first().map(|g| g.name()), Some(NamedGroup::X25519MLKEM768));
        for config in [super::verifying(None).unwrap(), super::unchecked().unwrap()] {
            assert_eq!(config.crypto_provider().kx_groups.first().map(|g| g.name()), Some(NamedGroup::X25519MLKEM768));
        }
    }

    /// The MySQL driver hands the trusted roots ([`super::roots_der`]) to `mysql_async` as one
    /// DER buffer each, which it reads as PEM first and takes whole when no PEM section is found:
    /// DER must read as no PEM at all, without an error.
    #[test]
    fn der_reads_as_no_pem() {
        let mut der = vec![0x30, 0x82, 0x01, 0x0a, b'\n', 0xff, 0xfe, b'-', b'\n', 0x00, b'\r', b'\n'];
        der.extend((0..=255u8).cycle().take(2000));
        let items: Vec<_> = SliceIter::<CertificateDer<'_>>::new(&der).collect();
        assert!(items.is_empty(), "{items:?}");
        if let Some(roots) = super::roots_der(None).unwrap() {
            for c in roots.iter().take(20) {
                assert_eq!(SliceIter::<CertificateDer<'_>>::new(c.as_ref()).count(), 0);
            }
        }
    }

    /// A throwaway self-signed X.509 v1 certificate and its key, the kind SQL Server makes for
    /// itself (`openssl req -x509 -x509v1` with no extensions configured).
    const V1_CERT: &str = "-----BEGIN CERTIFICATE-----
MIIBJDCBywIUF6DCyOmZrDU/EwhTzmZccHnhHn4wCgYIKoZIzj0EAwIwFDESMBAG
A1UEAwwJbG9jYWxob3N0MCAXDTI2MTExNDIwMTg1NloYDzIxMjYxMDIxMjAxODU2
WjAUMRIwEAYDVQQDDAlsb2NhbGhvc3QwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNC
AAQqTGWXLax34zTNwf9XFbYpZVvkSvnCURV4q1939GmZd4X+F53RD1ABc5YOSdmv
IL08/pUIebN1OQEg5vMg5t5kMAoGCCqGSM49BAMCA0gAMEUCIQDq9DSWpLvC6wdw
mdUV/1xsfUKoRpemqVGHpJ0m1Rob5wIgNj6RfWpnOoYBCZdxNaLviQGxj9YSrm9Z
ba3w6Ubheqc=
-----END CERTIFICATE-----
";
    const V1_KEY: &str = "-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgzH0FccV2Iugy3dWj
IHwKa36zaGqICp5RU3SqjCk8vQKhRANCAAQqTGWXLax34zTNwf9XFbYpZVvkSvnC
URV4q1939GmZd4X+F53RD1ABc5YOSdmvIL08/pUIebN1OQEg5vMg5t5k
-----END PRIVATE KEY-----
";

    /// `prefer` and `require` reach a server whose certificate is X.509 v1, which `rustls`'s own
    /// signature check refuses (`UnsupportedCertVersion`), and still hold it to its key.
    #[test]
    fn unchecked_takes_the_key_of_a_v1_certificate() {
        use rustls::SignatureScheme;
        use rustls::pki_types::PrivateKeyDer;

        let cert = CertificateDer::from_pem_slice(V1_CERT.as_bytes()).unwrap();
        let key = PrivateKeyDer::from_pem_slice(V1_KEY.as_bytes()).unwrap();
        let provider = super::provider();
        let scheme = SignatureScheme::ECDSA_NISTP256_SHA256;
        let signer = provider.key_provider.load_private_key(key).unwrap().choose_scheme(&[scheme]).unwrap();
        let message = b"server key exchange";
        let signature = signer.sign(message).unwrap();
        let algs = &provider.signature_verification_algorithms;

        assert!(super::verify_with_key(algs, message, &cert, scheme, &signature).is_ok());
        assert!(super::verify_with_key(algs, b"something else", &cert, scheme, &signature).is_err());
        let rsa = SignatureScheme::RSA_PSS_SHA256;
        assert!(super::verify_with_key(algs, message, &cert, rsa, &signature).is_err());
        assert!(super::verify_with_key(algs, message, &CertificateDer::from(&b"\x30\x03\x02\x01\x00"[..]), scheme, &signature).is_err());
    }

    /// A v3 certificate for the same key, with an extension.
    const V3_CERT: &str = "-----BEGIN CERTIFICATE-----
MIIBTDCB86ADAgECAhRSI6DTyWvyAqyCSBHxzlCDdFZ5KDAKBggqhkjOPQQDAjAU
MRIwEAYDVQQDDAlsb2NhbGhvc3QwIBcNMjYxMTE0MjAxODQ5WhgPMjEyNjEwMjEy
MDE4NDlaMBQxEjAQBgNVBAMMCWxvY2FsaG9zdDBZMBMGByqGSM49AgEGCCqGSM49
AwEHA0IABCpMZZctrHfjNM3B/1cVtillW+RK+cJRFXirX3f0aZl3hf4XndEPUAFz
lg5J2a8gvTz+lQh5s3U5ASDm8yDm3mSjITAfMB0GA1UdDgQWBBR1DCXjsZLnFRpq
VjTfcKyp+TLoUjAKBggqhkjOPQQDAgNIADBFAiA3RAyb0rylY+X09MDefSz2lQ3+
jWy1MwcvKlUUbiGM9QIhAPuMuojdeQiJ1baiZFcYu60lof1wEEHldv911609stHW
-----END CERTIFICATE-----
";

    /// The key of a v3 certificate is found past the version tag, and is the one `rustls` sees.
    #[test]
    fn public_key_of_a_v3_certificate() {
        let v1 = CertificateDer::from_pem_slice(V1_CERT.as_bytes()).unwrap();
        let v3 = CertificateDer::from_pem_slice(V3_CERT.as_bytes()).unwrap();
        assert_eq!(super::public_key(v1.as_ref()), super::public_key(v3.as_ref()));
        let (alg, key) = super::public_key(v3.as_ref()).unwrap();
        assert_eq!(alg, rustls::pki_types::alg_id::ECDSA_P256.as_ref());
        assert_eq!(key.len(), 65);
    }

    /// A certificate section that holds no certificate.
    const NOT_A_CERT: &str = "-----BEGIN CERTIFICATE-----\nMAMCAQA=\n-----END CERTIFICATE-----\n";

    /// Writes `pem` to the file `name` in `dir`; its path as a profile names it.
    fn ca_file(dir: &tempfile::TempDir, name: &str, pem: &str) -> String {
        let path = dir.path().join(name);
        std::fs::write(&path, pem).unwrap();
        path.display().to_string()
    }

    /// The profile's CA file is trusted alone, its certificates in the file's order, without
    /// what cannot be a root; without one the system's roots are, and the built-in ones only
    /// where the system has none.
    #[test]
    fn the_ca_file_then_the_system_then_the_built_in_roots() {
        let dir = tempfile::tempdir().unwrap();
        let f = ca_file(&dir, "ca.pem", &format!("{V3_CERT}{NOT_A_CERT}{V1_KEY}{V1_CERT}"));
        let v1 = CertificateDer::from_pem_slice(V1_CERT.as_bytes()).unwrap();
        let v3 = CertificateDer::from_pem_slice(V3_CERT.as_bytes()).unwrap();
        assert_eq!(super::roots_der(Some(&f)).unwrap(), Some(vec![v3, v1.clone()]));
        assert_eq!(super::roots(Some(&f)).unwrap().len(), 2);

        let system = super::system_roots();
        assert_eq!(super::roots_der(None).unwrap(), system);
        let built_in = webpki_roots::TLS_SERVER_ROOTS.len();
        assert_eq!(super::roots(None).unwrap().len(), system.map_or(built_in, |s| s.len()));
        assert_eq!(super::store(None).len(), built_in);
        assert_eq!(super::store(Some(vec![v1])).len(), 1);
    }

    /// A CA file that cannot be read, is no PEM, or holds no certificate is refused before
    /// anything is sent, naming the file, in the same words for `rustls` (every engine's
    /// `verify`; MySQL's through [`super::roots_der`]) and for outdated TLS through OpenSSL. Only
    /// `verify` reads it.
    #[test]
    fn ca_file_errors_read_the_same_everywhere() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.pem").display().to_string();
        let broken = ca_file(&dir, "broken.pem", "-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n");
        let empty = ca_file(&dir, "empty.pem", "");
        let key = ca_file(&dir, "key.pem", V1_KEY);
        let none = ca_file(&dir, "none.pem", NOT_A_CERT);
        let cases = [
            (&missing, format!("cannot read the CA file {missing}: ")),
            (&broken, format!("cannot read the CA file {broken}: ")),
            (&empty, format!("no CA certificate in {empty}")),
            (&key, format!("no CA certificate in {key}")),
            (&none, format!("no CA certificate in {none}")),
        ];
        for (f, says) in cases {
            let e = super::roots_der(Some(f)).unwrap_err();
            assert!(e.stage == Stage::Tls && e.message.starts_with(&says), "{f}: {e:?}");
            assert_eq!(super::verifying(Some(f)).unwrap_err().message, e.message);
            assert_eq!(super::for_mode(TlsMode::Verify, Some(f)).unwrap_err().message, e.message);
            // OpenSSL reads the file there: what it says of a broken one comes after the same
            // words, and a certificate section it cannot read is an unreadable file to it, where
            // `rustls` passes the section over.
            #[cfg(feature = "legacy-tls")]
            {
                let legacy = super::legacy_connector(true, Some(f)).err().unwrap();
                let unreadable = format!("cannot read the CA file {f}: ");
                assert!(legacy.stage == Stage::Tls && (legacy.message.starts_with(&says) || legacy.message.starts_with(&unreadable)), "{f}: {legacy:?}");
            }
        }
        assert!(super::for_mode(TlsMode::Require, Some(&missing)).unwrap().is_some());
        assert!(super::for_mode(TlsMode::Prefer, Some(&missing)).unwrap().is_some());
        assert!(super::for_mode(TlsMode::Off, Some(&missing)).unwrap().is_none());
        #[cfg(feature = "legacy-tls")]
        {
            assert!(super::legacy_connector(false, Some(&missing)).is_ok());
            assert!(super::legacy_connector(true, Some(&ca_file(&dir, "ca.pem", V3_CERT))).is_ok());
        }
    }

    /// Outdated TLS is for old servers, whose CA file may be old too: OpenSSL reads it itself
    /// there, so it trusts what it always did, such as a certificate under the old
    /// `X509 CERTIFICATE` heading, which `rustls`'s reader passes over, and the v1 certificate
    /// SQL Server makes for itself.
    #[test]
    #[cfg(feature = "legacy-tls")]
    fn outdated_tls_trusts_a_ca_file_as_openssl_reads_it() {
        let dir = tempfile::tempdir().unwrap();
        let old_heading = V3_CERT.replace("BEGIN CERTIFICATE", "BEGIN X509 CERTIFICATE").replace("END CERTIFICATE", "END X509 CERTIFICATE");
        for f in [ca_file(&dir, "old.pem", &old_heading), ca_file(&dir, "v1.pem", V1_CERT)] {
            let made = super::legacy_connector(true, Some(&f));
            assert!(made.is_ok(), "{f}: {:?}", made.err());
        }
    }
}
