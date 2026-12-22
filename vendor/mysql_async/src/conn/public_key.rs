//! Kvero: checks the public key a server sends for `caching_sha2_password` before the password is
//! encrypted with it. `mysql_common`'s `crypto::encrypt` reads the key itself and panics where it is
//! not what it expects, or where the password does not fit it.

use crate::{DriverError, Result};

/// The most bytes of a modulus, of 16384 bits, and of an exponent: more than a server's key has,
/// few enough that encrypting takes no time to speak of.
const MAX_MODULUS: usize = 2048;
const MAX_EXPONENT: usize = 8;

/// What OAEP with SHA-1 adds to a message.
const PADDING: usize = 42;

/// The part of `key` that `crypto::encrypt` can encrypt a message of `len` bytes with: the first
/// RSA public key in PEM, in either of the two forms it reads.
pub(super) fn usable(key: &[u8], len: usize) -> Result<&[u8]> {
    let (pem, octets) = find(key).ok_or(DriverError::InvalidPublicKey)?;
    if len + PADDING > octets {
        return Err(DriverError::PasswordTooLong.into());
    }
    Ok(pem)
}

/// The first key of `key` with its markers, and the bytes of a block encrypted with it.
fn find(key: &[u8]) -> Option<(&[u8], usize)> {
    [("RSA PUBLIC KEY", false), ("PUBLIC KEY", true)]
        .into_iter()
        .find_map(|(label, wrapped)| {
            let begin = format!("-----BEGIN {label}-----");
            let end = format!("-----END {label}-----");
            let start = position(key, begin.as_bytes())?;
            let body = start + begin.len();
            let stop = body + key[body..].iter().position(|&b| b == b'-')?;
            let pem = key[start..].get(..stop - start + end.len())?;
            let der = base64(&key[body..stop])?;
            let octets = octets(if wrapped { unwrap(&der)? } else { &der })?;
            pem.ends_with(end.as_bytes()).then_some((pem, octets))
        })
}

fn position(text: &[u8], part: &[u8]) -> Option<usize> {
    text.windows(part.len()).position(|w| w == part)
}

/// Base64 with its padding, blanks between its digits ignored.
fn base64(text: &[u8]) -> Option<Vec<u8>> {
    let digits: Vec<u8> = text
        .iter()
        .copied()
        .filter(|b| !b" \n\t\r\x0b\x0c".contains(b))
        .collect();
    let padding = digits.iter().rev().take_while(|&&b| b == b'=').count();
    if digits.len() % 4 != 0 || padding > 2 {
        return None;
    }
    let (mut out, mut bits, mut held) = (Vec::with_capacity(digits.len() / 4 * 3), 0u32, 0);
    for &d in &digits[..digits.len() - padding] {
        let value = match d {
            b'A'..=b'Z' => d - b'A',
            b'a'..=b'z' => d - b'a' + 26,
            b'0'..=b'9' => d - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((bits >> held) as u8);
            bits &= (1 << held) - 1;
        }
    }
    (bits == 0).then_some(out)
}

/// The value of the DER element of type `tag` that `der` starts with, and what follows it.
fn element(der: &[u8], tag: u8) -> Option<(&[u8], &[u8])> {
    let (&found, der) = der.split_first()?;
    let (&first, der) = der.split_first()?;
    let (len, der) = match first {
        0..=0x7f => (usize::from(first), der),
        0x81..=0x84 => {
            let (len, der) = split(der, usize::from(first & 0x7f))?;
            (len.iter().fold(0, |n, &b| n << 8 | usize::from(b)), der)
        }
        _ => return None,
    };
    split(der, len).filter(|_| found == tag)
}

fn split(bytes: &[u8], at: usize) -> Option<(&[u8], &[u8])> {
    (at <= bytes.len()).then(|| bytes.split_at(at))
}

/// The RSA key within the form that names its algorithm.
fn unwrap(der: &[u8]) -> Option<&[u8]> {
    let (info, _) = element(der, 0x30)?;
    let (_algorithm, rest) = element(info, 0x30)?;
    // A bit string starts with the number of bits its last byte does not use.
    match element(rest, 0x03)?.0 {
        [0, key @ ..] => Some(key),
        _ => None,
    }
}

/// The bytes of a block encrypted with an RSA key (its modulus and exponent), as `mysql_common`
/// counts them.
fn octets(der: &[u8]) -> Option<usize> {
    let (key, _) = element(der, 0x30)?;
    let (modulus, rest) = element(key, 0x02)?;
    let (exponent, _) = element(rest, 0x02)?;
    let (modulus, exponent) = (number(modulus), number(exponent));
    let bits = modulus.len() * 8 - modulus.first()?.leading_zeros() as usize;
    (modulus.len() <= MAX_MODULUS && !exponent.is_empty() && exponent.len() <= MAX_EXPONENT)
        .then_some((bits + 6) >> 3)
}

/// A number's bytes without its leading zeros.
fn number(bytes: &[u8]) -> &[u8] {
    let zeros = bytes.iter().take_while(|&&b| b == 0).count();
    &bytes[zeros..]
}
