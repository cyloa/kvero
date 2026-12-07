//! Whether the tests run under Wine: the Windows build that `contrib/windows/cargo.sh` runs in
//! its container, which sets `KVERO_WINE`. Wine lacks a few things real Windows does (an ICMP
//! refusal of a UDP datagram, for one); a test of such a thing stops early there and says why,
//! and runs in full on Windows itself.

/// Whether this process runs under the container's Wine.
pub fn under_wine() -> bool {
    std::env::var_os("KVERO_WINE").is_some()
}

/// For the rest of a test whose subject Wine lacks: true under Wine, after saying on stderr
/// what is not checked there and why.
pub fn skip_under_wine(why: &str) -> bool {
    let skip = under_wine();
    if skip {
        eprintln!("not checked under Wine: {why}");
    }
    skip
}
