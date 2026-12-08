//! SSPI's Negotiate package as the signed-in user: `AcquireCredentialsHandleW` once for the
//! user's own credentials, then `InitializeSecurityContextW` for each token. Negotiate wraps
//! the tokens in SPNEGO and takes Kerberos when the target's SPN gets a ticket, NTLM
//! otherwise (a server outside the domain, an SPN no account has, no domain at all).
//!
//! Delegation is not asked for: the server gets no ticket of the user's to pass on to other
//! servers (a linked server's "double hop"), which a query tool has no need for. Mutual
//! authentication is: with Kerberos the server proves who it is in its last token, and until
//! then the context says it waits for that proof (`ISC_RET_MUTUAL_AUTH` on a context that is
//! not complete), which the login checks.

use std::io;
use std::ptr;

use windows_sys::Win32::Foundation::{SEC_E_OK, SEC_I_COMPLETE_AND_CONTINUE, SEC_I_COMPLETE_NEEDED, SEC_I_CONTINUE_NEEDED};
use windows_sys::Win32::Security::Authentication::Identity::{
    AcquireCredentialsHandleW, CompleteAuthToken, DeleteSecurityContext, FreeContextBuffer, FreeCredentialsHandle, ISC_REQ_ALLOCATE_MEMORY,
    ISC_REQ_CONFIDENTIALITY, ISC_REQ_CONNECTION, ISC_REQ_FLAGS, ISC_REQ_INTEGRITY, ISC_REQ_MUTUAL_AUTH, ISC_REQ_REPLAY_DETECT, ISC_REQ_SEQUENCE_DETECT,
    ISC_RET_MUTUAL_AUTH, InitializeSecurityContextW, SECBUFFER_TOKEN, SECBUFFER_VERSION, SECPKG_CRED_OUTBOUND, SECURITY_NATIVE_DREP, SecBuffer, SecBufferDesc,
};
use windows_sys::Win32::Security::Credentials::SecHandle;
use windows_sys::core::HRESULT;

use super::Step;

pub(super) const AVAILABLE: bool = true;

/// What the context asks for. `ALLOCATE_MEMORY` has SSPI size each token, freed after it is
/// copied ([`Output`]).
const FLAGS: ISC_REQ_FLAGS = ISC_REQ_ALLOCATE_MEMORY
    | ISC_REQ_MUTUAL_AUTH
    | ISC_REQ_CONNECTION
    | ISC_REQ_INTEGRITY
    | ISC_REQ_CONFIDENTIALITY
    | ISC_REQ_REPLAY_DETECT
    | ISC_REQ_SEQUENCE_DETECT;

pub(super) struct Negotiate {
    /// The user's credentials for Negotiate, freed when dropped.
    credentials: SecHandle,
    /// The security context, from the first token on; deleted when dropped.
    context: Option<SecHandle>,
    /// The target's SPN, NUL-terminated; empty for none.
    target: Vec<u16>,
    /// The context is complete: a further token of the server's needs no answer.
    complete: bool,
}

impl Negotiate {
    pub(super) fn new(target: &str) -> io::Result<Negotiate> {
        let package = wide("Negotiate");
        let mut credentials = SecHandle::default();
        // SAFETY: the package name is NUL-terminated and outlives the call; no principal, logon
        // id or authentication data (the process's own user); `credentials` is written on
        // success and freed in `drop`.
        let status = unsafe {
            AcquireCredentialsHandleW(
                ptr::null(),
                package.as_ptr(),
                SECPKG_CRED_OUTBOUND,
                ptr::null(),
                ptr::null(),
                None,
                ptr::null(),
                &mut credentials,
                ptr::null_mut(),
            )
        };
        if status != SEC_E_OK {
            return Err(failed("Windows has no credentials of the signed-in user to log in with", status));
        }
        let target = if target.is_empty() { Vec::new() } else { wide(target) };
        Ok(Negotiate { credentials, context: None, target, complete: false })
    }

    pub(super) fn step(&mut self, input: Option<&[u8]>) -> io::Result<Step> {
        // SPNEGO lets the server close with a token of its own after the client's last one
        // (its accept-completed, with the mechanism list's MIC); a complete context has
        // nothing to say to it.
        if self.complete {
            return Ok(Step::default());
        }
        let mut input_buffer = SecBuffer {
            cbBuffer: input.map_or(0, |i| i.len() as u32),
            BufferType: SECBUFFER_TOKEN,
            // SSPI reads an input token and does not write it.
            pvBuffer: input.map_or(ptr::null_mut(), |i| i.as_ptr().cast_mut().cast()),
        };
        let input_desc = SecBufferDesc { ulVersion: SECBUFFER_VERSION, cBuffers: 1, pBuffers: &mut input_buffer };
        let mut output = Output(SecBuffer { cbBuffer: 0, BufferType: SECBUFFER_TOKEN, pvBuffer: ptr::null_mut() });
        let mut output_desc = SecBufferDesc { ulVersion: SECBUFFER_VERSION, cBuffers: 1, pBuffers: &mut output.0 };
        let target = if self.target.is_empty() { ptr::null() } else { self.target.as_ptr() };
        // The first call makes the context into `fresh`; later ones update it in place, which
        // SSPI allows by passing the same handle as old and new.
        let mut fresh = SecHandle::default();
        let (old, new): (*const SecHandle, *mut SecHandle) = match &mut self.context {
            Some(context) => {
                let context: *mut SecHandle = context;
                (context, context)
            }
            None => (ptr::null(), &raw mut fresh),
        };
        let mut attributes = 0u32;
        // SAFETY: the credentials are live; `old` is null or the live context, `new` the
        // context or `fresh`, both outliving the call; the input buffer points at `input`,
        // which outlives the call; the output buffer is allocated by SSPI (`ALLOCATE_MEMORY`)
        // and freed by `output`'s drop.
        let status = unsafe {
            InitializeSecurityContextW(
                &self.credentials,
                old,
                target,
                FLAGS,
                0,
                SECURITY_NATIVE_DREP,
                if input.is_some() { &raw const input_desc } else { ptr::null() },
                0,
                new,
                &mut output_desc,
                &mut attributes,
                ptr::null_mut(),
            )
        };
        let made = matches!(status, SEC_E_OK | SEC_I_CONTINUE_NEEDED | SEC_I_COMPLETE_NEEDED | SEC_I_COMPLETE_AND_CONTINUE);
        if made && self.context.is_none() {
            self.context = Some(fresh);
        }
        if !made {
            return Err(failed("Windows could not make the login's security token", status));
        }
        if matches!(status, SEC_I_COMPLETE_NEEDED | SEC_I_COMPLETE_AND_CONTINUE) {
            let context = self.context.as_ref().expect("made above");
            // SAFETY: the context is live, and the descriptor holds the token just made.
            let done = unsafe { CompleteAuthToken(context, &output_desc) };
            if done != SEC_E_OK {
                return Err(failed("Windows could not complete the login's security token", done));
            }
        }
        self.complete = matches!(status, SEC_E_OK | SEC_I_COMPLETE_NEEDED);
        Ok(Step { token: output.bytes(), awaits_proof: !self.complete && attributes & ISC_RET_MUTUAL_AUTH != 0 })
    }
}

impl Drop for Negotiate {
    fn drop(&mut self) {
        // SAFETY: both handles were made by SSPI (`new`, `step`) and are released once, here.
        unsafe {
            if let Some(context) = &self.context {
                DeleteSecurityContext(context);
            }
            FreeCredentialsHandle(&self.credentials);
        }
    }
}

/// A token SSPI allocated, freed when dropped.
struct Output(SecBuffer);

impl Output {
    fn bytes(&self) -> Vec<u8> {
        if self.0.pvBuffer.is_null() {
            return Vec::new();
        }
        // SAFETY: SSPI wrote `cbBuffer` bytes at `pvBuffer`, which stay until `drop`.
        unsafe { std::slice::from_raw_parts(self.0.pvBuffer.cast::<u8>(), self.0.cbBuffer as usize) }.to_vec()
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        if !self.0.pvBuffer.is_null() {
            // SAFETY: SSPI allocated the buffer (`ISC_REQ_ALLOCATE_MEMORY`); freed once, here.
            unsafe { FreeContextBuffer(self.0.pvBuffer) };
        }
    }
}

/// `s` as a NUL-terminated wide string.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// `what`, with the system's words for `status` and the code in hex, as SSPI's `SEC_E_…` codes
/// are written and looked up (`0x8009030E`, no credentials).
fn failed(what: &str, status: HRESULT) -> io::Error {
    io::Error::other(format!("{what} (0x{:08X}): {}", status as u32, io::Error::from_raw_os_error(status)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::Authentication::Identity::{ASC_REQ_ALLOCATE_MEMORY, ASC_REQ_CONNECTION, AcceptSecurityContext, SECPKG_CRED_INBOUND};

    /// The server's side of a login, as SQL Server runs it: `AcceptSecurityContext` with
    /// Negotiate, for the test alone.
    struct Server {
        credentials: SecHandle,
        context: Option<SecHandle>,
    }

    impl Server {
        fn new() -> Server {
            let package = wide("Negotiate");
            let mut credentials = SecHandle::default();
            // SAFETY: as in `Negotiate::new`, for the inbound side.
            let status = unsafe {
                AcquireCredentialsHandleW(
                    ptr::null(),
                    package.as_ptr(),
                    SECPKG_CRED_INBOUND,
                    ptr::null(),
                    ptr::null(),
                    None,
                    ptr::null(),
                    &mut credentials,
                    ptr::null_mut(),
                )
            };
            assert_eq!(status, SEC_E_OK, "{}", io::Error::from_raw_os_error(status));
            Server { credentials, context: None }
        }

        /// Answers `token`: the server's token, and whether the server is done.
        fn accept(&mut self, token: &[u8]) -> (Vec<u8>, bool) {
            let mut input_buffer = SecBuffer { cbBuffer: token.len() as u32, BufferType: SECBUFFER_TOKEN, pvBuffer: token.as_ptr().cast_mut().cast() };
            let input_desc = SecBufferDesc { ulVersion: SECBUFFER_VERSION, cBuffers: 1, pBuffers: &mut input_buffer };
            let mut output = Output(SecBuffer { cbBuffer: 0, BufferType: SECBUFFER_TOKEN, pvBuffer: ptr::null_mut() });
            let mut output_desc = SecBufferDesc { ulVersion: SECBUFFER_VERSION, cBuffers: 1, pBuffers: &mut output.0 };
            let mut fresh = SecHandle::default();
            let (old, new): (*const SecHandle, *mut SecHandle) = match &mut self.context {
                Some(context) => {
                    let context: *mut SecHandle = context;
                    (context, context)
                }
                None => (ptr::null(), &raw mut fresh),
            };
            let mut attributes = 0u32;
            // SAFETY: as in `Negotiate::step`, for the accepting side.
            let status = unsafe {
                AcceptSecurityContext(
                    &self.credentials,
                    old,
                    &input_desc,
                    ASC_REQ_ALLOCATE_MEMORY | ASC_REQ_CONNECTION,
                    SECURITY_NATIVE_DREP,
                    new,
                    &mut output_desc,
                    &mut attributes,
                    ptr::null_mut(),
                )
            };
            assert!(matches!(status, SEC_E_OK | SEC_I_CONTINUE_NEEDED), "{}", io::Error::from_raw_os_error(status));
            if self.context.is_none() {
                self.context = Some(fresh);
            }
            (output.bytes(), status == SEC_E_OK)
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            // SAFETY: made by SSPI above, released once.
            unsafe {
                if let Some(context) = &self.context {
                    DeleteSecurityContext(context);
                }
                FreeCredentialsHandle(&self.credentials);
            }
        }
    }

    /// The signed-in user logs in to a server of its own on this machine (NTLM, as no SPN is
    /// given), token by token as with SQL Server, until both sides are complete. NTLM has no
    /// proof of the server's to wait for, and a token after the end is taken without an answer.
    #[test]
    fn logs_in_to_itself() {
        if kvero_testkit::skip_under_wine("Wine has no Negotiate credentials without Samba's ntlm_auth, which the container lacks") {
            return;
        }
        let mut client = Negotiate::new("").unwrap();
        let mut server = Server::new();
        let mut step = client.step(None).unwrap();
        assert!(!step.token.is_empty());
        let mut rounds = 0;
        loop {
            rounds += 1;
            assert!(rounds < 10, "the login does not end");
            let (answer, server_done) = server.accept(&step.token);
            if answer.is_empty() {
                assert!(server_done, "the server has nothing to send but is not done");
                break;
            }
            step = client.step(Some(&answer)).unwrap();
            if step.token.is_empty() {
                assert!(server_done, "the client is done before the server");
                break;
            }
        }
        assert!(client.complete, "the client's context is complete");
        assert!(!step.awaits_proof);
        assert_eq!(client.step(Some(&[0])).unwrap(), Step::default());
    }
}
