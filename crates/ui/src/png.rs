//! A PNG encoder for the canvas's pixels: a chart copied as a picture goes to the clipboard as
//! `image/png`, which every program that takes a picture reads. The pixels are opaque
//! `0x00RRGGBB`, so the image is 8-bit RGB without alpha; each row takes the filter that leaves
//! the smallest bytes (libpng's heuristic), and deflate is `miniz_oxide`'s, which the binary has
//! already for gzip. Nothing is read back here: decoding is the other program's business.

use miniz_oxide::deflate::compress_to_vec_zlib;

/// The eight bytes every PNG starts with.
pub const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

/// Deflate's level: 6 is zlib's default, and a chart's flat areas compress well at it.
const LEVEL: u8 = 6;

/// `w`x`h` pixels, row after row from the top, each `0x00RRGGBB`, as a PNG file. Pixels past
/// `w * h` are ignored; missing ones are black.
pub fn encode(w: u32, h: u32, pixels: &[u32]) -> Vec<u8> {
    let (w_px, h_px) = (w as usize, h as usize);
    let row_len = w_px * 3;
    // Each row: its filter's number, then its bytes filtered.
    let mut raw = Vec::with_capacity((row_len + 1) * h_px);
    let mut prev = vec![0u8; row_len];
    let mut row = vec![0u8; row_len];
    let mut tries: [Vec<u8>; 5] = std::array::from_fn(|_| vec![0u8; row_len]);
    for y in 0..h_px {
        for x in 0..w_px {
            let p = pixels.get(y * w_px + x).copied().unwrap_or(0);
            row[x * 3..x * 3 + 3].copy_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
        }
        let best = filter_row(&row, &prev, &mut tries);
        raw.push(best as u8);
        raw.extend_from_slice(&tries[best]);
        std::mem::swap(&mut prev, &mut row);
    }
    let mut out = Vec::with_capacity(raw.len() / 4 + 64);
    out.extend_from_slice(&SIGNATURE);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    // 8 bits a channel, truecolour (RGB), deflate, the five filters, not interlaced.
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &compress_to_vec_zlib(&raw, LEVEL));
    chunk(&mut out, b"IEND", &[]);
    out
}

/// Filters `row` (3 bytes a pixel) against the row above, `prev`, with each of the five
/// filters into `tries`; the number of the one whose bytes, taken as signed, add up to the
/// least: the one deflate does best with, as a rule.
fn filter_row(row: &[u8], prev: &[u8], tries: &mut [Vec<u8>; 5]) -> usize {
    const BPP: usize = 3;
    for i in 0..row.len() {
        let (x, up) = (row[i], prev[i]);
        let (left, corner) = if i >= BPP { (row[i - BPP], prev[i - BPP]) } else { (0, 0) };
        tries[0][i] = x;
        tries[1][i] = x.wrapping_sub(left);
        tries[2][i] = x.wrapping_sub(up);
        tries[3][i] = x.wrapping_sub(((left as u16 + up as u16) / 2) as u8);
        tries[4][i] = x.wrapping_sub(paeth(left, up, corner));
    }
    let cost = |bytes: &[u8]| bytes.iter().map(|&b| (b as i8).unsigned_abs() as u64).sum::<u64>();
    (0..5).min_by_key(|&k| cost(&tries[k])).unwrap_or(0)
}

/// The Paeth predictor: of the left, upper and upper-left bytes, the one nearest to
/// left + up - corner.
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = a as i16 + b as i16 - c as i16;
    let (pa, pb, pc) = ((p - a as i16).abs(), (p - b as i16).abs(), (p - c as i16).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Appends a chunk: its length, its type, its data and the CRC of type and data.
fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// The CRC-32 PNG takes (ISO 3309, as zlib's and gzip's), by a table made once.
pub fn crc32(bytes: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (n, e) in t.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *e = c;
        }
        t
    });
    !bytes.iter().fold(!0u32, |c, &b| table[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8))
}

#[cfg(test)]
mod tests {
    use super::*;
    use miniz_oxide::inflate::decompress_to_vec_zlib;

    /// A PNG read back as far as this encoder writes one: the chunks in order with their CRCs
    /// checked, the header's size and format, the data inflated by `miniz_oxide`'s inflater
    /// and unfiltered by the rules of the PNG specification (written here apart from the
    /// encoder, by the book). The pixels, `0x00RRGGBB`.
    fn decode(png: &[u8]) -> (u32, u32, Vec<u32>) {
        assert_eq!(&png[..8], &SIGNATURE);
        let mut at = 8;
        let mut chunks = Vec::new();
        while at < png.len() {
            let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
            let kind = &png[at + 4..at + 8];
            let data = &png[at + 8..at + 8 + len];
            let crc = u32::from_be_bytes(png[at + 8 + len..at + 12 + len].try_into().unwrap());
            assert_eq!(crc, bitwise_crc(&png[at + 4..at + 8 + len]), "the CRC of {}", String::from_utf8_lossy(kind));
            chunks.push((kind.to_vec(), data.to_vec()));
            at += 12 + len;
        }
        let kinds: Vec<&[u8]> = chunks.iter().map(|(k, _)| &k[..]).collect();
        assert_eq!(kinds, [&b"IHDR"[..], b"IDAT", b"IEND"]);
        let ihdr = &chunks[0].1;
        let w = u32::from_be_bytes(ihdr[0..4].try_into().unwrap());
        let h = u32::from_be_bytes(ihdr[4..8].try_into().unwrap());
        assert_eq!(&ihdr[8..], &[8, 2, 0, 0, 0], "8-bit RGB, deflate, filtered, not interlaced");
        let raw = decompress_to_vec_zlib(&chunks[1].1).expect("the data inflates");
        let stride = w as usize * 3;
        assert_eq!(raw.len(), (stride + 1) * h as usize);
        let mut out = Vec::new();
        let mut prev = vec![0u8; stride];
        for y in 0..h as usize {
            let line = &raw[y * (stride + 1)..(y + 1) * (stride + 1)];
            let (kind, bytes) = (line[0], &line[1..]);
            let mut cur = vec![0u8; stride];
            for i in 0..stride {
                let a = if i >= 3 { cur[i - 3] as i32 } else { 0 };
                let b = prev[i] as i32;
                let c = if i >= 3 { prev[i - 3] as i32 } else { 0 };
                let pred = match kind {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => (a + b) / 2,
                    4 => {
                        let p = a + b - c;
                        let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                        if pa <= pb && pa <= pc {
                            a
                        } else if pb <= pc {
                            b
                        } else {
                            c
                        }
                    }
                    k => panic!("filter {k}"),
                };
                cur[i] = (bytes[i] as i32 + pred) as u8;
            }
            out.extend(cur.chunks(3).map(|p| (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32));
            prev = cur;
        }
        (w, h, out)
    }

    /// CRC-32 bit by bit, as the PNG specification's sample code computes it.
    fn bitwise_crc(bytes: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for &b in bytes {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
            }
        }
        !c
    }

    /// The fixed parts byte for byte: the signature, a 2x1 image's header chunk with its CRC,
    /// and the end chunk every PNG ends with; and the CRC of a known text.
    #[test]
    fn the_fixed_bytes() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926, "the check value of CRC-32");
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
        let png = encode(2, 1, &[0xff0000, 0x0000ff]);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let ihdr = [0, 0, 0, 13, b'I', b'H', b'D', b'R', 0, 0, 0, 2, 0, 0, 0, 1, 8, 2, 0, 0, 0];
        assert_eq!(&png[8..29], &ihdr);
        assert_eq!(&png[29..33], &crc32(&ihdr[4..]).to_be_bytes());
        assert_eq!(&png[png.len() - 12..], &[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82]);
        assert_eq!(decode(&png), (2, 1, vec![0xff0000, 0x0000ff]));
    }

    /// Pictures come back pixel for pixel: flat areas, gradients, noise (every filter gets its
    /// turn), one pixel, one column, and a size whose rows are not a multiple of anything.
    #[test]
    fn pictures_round_trip() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 40) as u32 & 0xff_ffff
        };
        for (w, h) in [(1, 1), (1, 9), (7, 3), (64, 40), (131, 17)] {
            let flat = vec![0x1e1e2e; (w * h) as usize];
            let gradient: Vec<u32> = (0..w * h).map(|i| ((i % w) * 255 / w) << 16 | ((i / w) * 255 / h) << 8 | 0x40).collect();
            let noisy: Vec<u32> = (0..w * h).map(|_| noise()).collect();
            let lines: Vec<u32> = (0..w * h).map(|i| if (i / w) % 5 == 0 || (i % w) % 7 == 0 { 0x89b4fa } else { 0x1e1e2e }).collect();
            for pixels in [flat, gradient, noisy, lines] {
                assert_eq!(decode(&encode(w, h, &pixels)), (w, h, pixels.clone()), "{w}x{h}");
            }
        }
        // Few pixels given: the rest are black.
        assert_eq!(decode(&encode(2, 2, &[0xffffff])).2, [0xffffff, 0, 0, 0]);
    }

    /// A flat picture, as a chart's background mostly is, compresses to next to nothing.
    #[test]
    fn flat_pictures_are_small() {
        let png = encode(1000, 600, &vec![0x1e1e2e; 600_000]);
        assert!(png.len() < 4_000, "{} bytes", png.len());
    }
}
