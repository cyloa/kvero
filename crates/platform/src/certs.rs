//! The system's trusted root certificates where they are not files: on Windows the "ROOT"
//! certificate store, read through crypt32. Where the roots are PEM files (Linux),
//! [`crate::paths::ca_bundles`] names them and this gives none.

/// The certificates (DER) the system trusts as roots for verifying TLS servers, from its
/// certificate store. On Windows that is the user's "ROOT" store, which also shows the
/// machine's and those a policy adds; a certificate the store limits to other uses (code
/// signing, say) is left out. Windows fetches a root it lacks from Windows Update while it
/// verifies a chain itself, which reading the store cannot do: such a root is not here until
/// something on the machine has verified with it once. Empty on other systems.
pub fn system_roots() -> Vec<Vec<u8>> {
    #[cfg(windows)]
    {
        windows::roots()
    }
    #[cfg(not(windows))]
    Vec::new()
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::Foundation::{CRYPT_E_NOT_FOUND, GetLastError};
    use windows_sys::Win32::Security::Cryptography::{
        CERT_CONTEXT, CTL_USAGE, CertCloseStore, CertEnumCertificatesInStore, CertGetEnhancedKeyUsage, CertOpenSystemStoreW,
    };

    /// The object identifier of TLS server authentication (`szOID_PKIX_KP_SERVER_AUTH`).
    const SERVER_AUTH: &[u8] = b"1.3.6.1.5.5.7.3.1";

    pub(super) fn roots() -> Vec<Vec<u8>> {
        let name: Vec<u16> = "ROOT".encode_utf16().chain(Some(0)).collect();
        // SAFETY: no provider handle (0) is the documented default; `name` is NUL-terminated.
        let store = unsafe { CertOpenSystemStoreW(0, name.as_ptr()) };
        if store.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut cert: *mut CERT_CONTEXT = std::ptr::null_mut();
        loop {
            // SAFETY: `cert` is null or the context the previous call gave, which this call
            // frees; the store stays open until the loop ends.
            cert = unsafe { CertEnumCertificatesInStore(store, cert) };
            if cert.is_null() {
                break;
            }
            // SAFETY: a context from the store points to its encoded certificate.
            let c = unsafe { &*cert };
            if for_servers(cert) && !c.pbCertEncoded.is_null() {
                // SAFETY: the certificate's bytes are `cbCertEncoded` long and live as long as
                // the context.
                out.push(unsafe { std::slice::from_raw_parts(c.pbCertEncoded, c.cbCertEncoded as usize) }.to_vec());
            }
        }
        // SAFETY: the store was opened above; the enumeration has freed its last context.
        unsafe { CertCloseStore(store, 0) };
        out
    }

    /// Whether the store lets `cert` vouch for TLS servers: it names no uses at all (any use),
    /// or server authentication among them.
    fn for_servers(cert: *const CERT_CONTEXT) -> bool {
        let mut size = 0u32;
        // SAFETY: a first call with no buffer only reports the size needed.
        if unsafe { CertGetEnhancedKeyUsage(cert, 0, std::ptr::null_mut(), &mut size) } == 0 {
            // SAFETY: reads the error of the call just made.
            return unsafe { GetLastError() } == CRYPT_E_NOT_FOUND as u32;
        }
        let mut buf = vec![0u64; (size as usize).div_ceil(8).max(1)];
        let usage = buf.as_mut_ptr().cast::<CTL_USAGE>();
        // SAFETY: `buf` holds `size` bytes, aligned for the CTL_USAGE written into it.
        if unsafe { CertGetEnhancedKeyUsage(cert, 0, usage, &mut size) } == 0 {
            return false;
        }
        // SAFETY: the call filled the struct; its list points into `buf`.
        let usage = unsafe { &*usage };
        if usage.cUsageIdentifier == 0 {
            // No list: valid for every use, unless the call says the certificate has none.
            // SAFETY: reads the error of the call just made.
            return unsafe { GetLastError() } == CRYPT_E_NOT_FOUND as u32;
        }
        // SAFETY: the list holds `cUsageIdentifier` NUL-terminated strings.
        let ids = unsafe { std::slice::from_raw_parts(usage.rgpszUsageIdentifier, usage.cUsageIdentifier as usize) };
        // SAFETY: each is a NUL-terminated string inside `buf`.
        ids.iter().any(|&id| !id.is_null() && unsafe { std::ffi::CStr::from_ptr(id.cast()) }.to_bytes() == SERVER_AUTH)
    }
}

#[cfg(test)]
mod tests {
    /// On Windows the store has roots (Wine shows those of the container's system), each a
    /// DER certificate; elsewhere there are none, as the bundles hold them.
    #[test]
    fn the_store_has_roots_on_windows() {
        let roots = super::system_roots();
        if cfg!(windows) {
            assert!(!roots.is_empty(), "no root certificate in the store");
            for r in &roots {
                assert_eq!(r.first(), Some(&0x30), "a DER SEQUENCE");
            }
        } else {
            assert!(roots.is_empty());
        }
    }
}
