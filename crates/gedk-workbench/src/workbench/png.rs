//! A minimal PNG encoder for preview snapshots: one IHDR, stored (uncompressed) deflate in
//! IDAT, and IEND, with CRC-32 and Adler-32 written by hand, so no image crate is needed.

/// The eight bytes every PNG file starts with.
pub const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];

/// The largest payload one stored deflate block carries.
const STORED_BLOCK_MAX: usize = 65_535;

/// Slicing-by-8 CRC-32 tables for the PNG polynomial (0xEDB88320, reflected), built at compile time.
const CRC_TABLES: [[u32; 256]; 8] = {
    let mut tables = [[0u32; 256]; 8];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        tables[0][n] = c;
        n += 1;
    }
    let mut t = 1;
    while t < 8 {
        let mut i = 0;
        while i < 256 {
            let prev = tables[t - 1][i];
            tables[t][i] = tables[0][(prev & 0xFF) as usize] ^ (prev >> 8);
            i += 1;
        }
        t += 1;
    }
    tables
};

/// Returns the CRC-32 of `bytes`, as PNG chunks carry it.
pub fn crc32(bytes: &[u8]) -> u32 {
    crc32_update(0xFFFF_FFFF, bytes) ^ 0xFFFF_FFFF
}

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    let (chunks, rem) = bytes.as_chunks::<8>();
    for &chunk in chunks {
        let lo = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) ^ crc;
        let hi = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        crc = CRC_TABLES[7][(lo & 0xFF) as usize]
            ^ CRC_TABLES[6][((lo >> 8) & 0xFF) as usize]
            ^ CRC_TABLES[5][((lo >> 16) & 0xFF) as usize]
            ^ CRC_TABLES[4][((lo >> 24) & 0xFF) as usize]
            ^ CRC_TABLES[3][(hi & 0xFF) as usize]
            ^ CRC_TABLES[2][((hi >> 8) & 0xFF) as usize]
            ^ CRC_TABLES[1][((hi >> 16) & 0xFF) as usize]
            ^ CRC_TABLES[0][((hi >> 24) & 0xFF) as usize];
    }
    for &b in rem {
        crc = CRC_TABLES[0][((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

/// Returns the Adler-32 checksum of `bytes`, as a zlib stream ends with it.
pub fn adler32(bytes: &[u8]) -> u32 {
    let mut adler = Adler::new();
    adler.feed(bytes);
    adler.finish()
}

/// Streams Adler-32 over bytes fed in pieces using chunked NMAX reduction and unrolled inner loops.
struct Adler {
    a: u32,
    b: u32,
    pending: usize,
}

impl Adler {
    const NMAX: usize = 5552;
    const MOD: u32 = 65_521;

    fn new() -> Self {
        Self {
            a: 1,
            b: 0,
            pending: 0,
        }
    }

    #[inline]
    fn feed(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let room = Self::NMAX - self.pending;
            let take = room.min(bytes.len());
            let (chunk, rest) = bytes.split_at(take);
            bytes = rest;

            let mut a = self.a;
            let mut b = self.b;
            let (blocks, tail) = chunk.as_chunks::<16>();
            for blk in blocks {
                for &x in blk {
                    a += x as u32;
                    b += a;
                }
            }
            for &x in tail {
                a += x as u32;
                b += a;
            }
            self.pending += take;
            if self.pending == Self::NMAX {
                self.a = a % Self::MOD;
                self.b = b % Self::MOD;
                self.pending = 0;
            } else {
                self.a = a;
                self.b = b;
            }
        }
    }

    fn finish(self) -> u32 {
        ((self.b % Self::MOD) << 16) | (self.a % Self::MOD)
    }
}

fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Encodes `width`×`height` straight RGBA8, top-down, as an 8-bit RGBA PNG. `rgba` must hold
/// exactly `width*height*4` bytes; the function panics otherwise. Each scanline uses filter 0
/// and stored deflate blocks of at most 65535 bytes.
pub fn encode_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let row = width as usize * 4;
    assert_eq!(
        rgba.len(),
        row * height as usize,
        "encode_rgba needs width*height*4 bytes"
    );
    // The filtered image: one filter byte ahead of every scanline.
    let raw_len = (row + 1) * height as usize;
    let blocks = raw_len.div_ceil(STORED_BLOCK_MAX).max(1);
    let zlib_len = 2 + raw_len + blocks * 5 + 4;

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    // Bit depth 8, colour type 6 (RGBA), deflate, adaptive filtering, no interlace.
    ihdr[8..13].copy_from_slice(&[8, 6, 0, 0, 0]);

    // Write directly into the final PNG buffer (zero intermediate `zlib` or `block` Vec copies).
    let mut out = Vec::with_capacity(8 + 25 + 12 + zlib_len + 12);
    out.extend_from_slice(&SIGNATURE);
    push_chunk(&mut out, b"IHDR", &ihdr);

    // Begin IDAT chunk directly in `out`.
    out.extend_from_slice(&(zlib_len as u32).to_be_bytes());
    let idat_crc_start = out.len();
    out.extend_from_slice(b"IDAT");
    // CMF 0x78: deflate with a 32 KiB window. FLG 0x01 makes the pair a multiple of 31.
    out.extend_from_slice(&[0x78, 0x01]);

    let mut adler = Adler::new();
    let mut remaining_raw = raw_len;
    let mut block_rem = 0usize;

    let emit_block_header = |out: &mut Vec<u8>, rem: usize| -> usize {
        let blen = rem.min(STORED_BLOCK_MAX);
        let last = blen == rem;
        let len16 = blen as u16;
        out.push(u8::from(last));
        out.extend_from_slice(&len16.to_le_bytes());
        out.extend_from_slice(&(!len16).to_le_bytes());
        blen
    };

    if raw_len == 0 {
        emit_block_header(&mut out, 0);
    } else {
        let zero_byte = [0u8; 1];
        for line in 0..height as usize {
            let scan = &rgba[line * row..(line + 1) * row];
            for mut piece in [&zero_byte[..], scan] {
                while !piece.is_empty() {
                    if block_rem == 0 {
                        block_rem = emit_block_header(&mut out, remaining_raw);
                    }
                    let take = block_rem.min(piece.len());
                    let (head, tail) = piece.split_at(take);
                    out.extend_from_slice(head);
                    adler.feed(head);
                    piece = tail;
                    block_rem -= take;
                    remaining_raw -= take;
                }
            }
        }
    }
    out.extend_from_slice(&adler.finish().to_be_bytes());
    let idat_crc = crc32(&out[idat_crc_start..]);
    out.extend_from_slice(&idat_crc.to_be_bytes());

    push_chunk(&mut out, b"IEND", &[]);
    out
}

/// The largest PNG side [`decode_rgba`] accepts, matching the module frame cap.
const MAX_DECODE_SIDE: u32 = 4096;

/// Decodes an 8-bit non-interlaced RGBA PNG into `(width, height, rgba)`. Used to restore
/// cached Workbench frame pictures across restarts.
pub fn decode_rgba(png: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if png.len() < 8 || png[..8] != SIGNATURE {
        return Err("not a PNG file".to_owned());
    }
    let mut at = 8usize;
    let mut dims: Option<(u32, u32)> = None;
    let mut idat_single: Option<&[u8]> = None;
    let mut idat_multi: Vec<u8> = Vec::new();
    let mut saw_iend = false;

    while at + 12 <= png.len() {
        let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = png[at + 4..at + 8].try_into().unwrap();
        let data_end = at
            .checked_add(8)
            .and_then(|s| s.checked_add(len))
            .ok_or_else(|| "PNG chunk length overflow".to_owned())?;
        let crc_end = data_end
            .checked_add(4)
            .ok_or_else(|| "PNG chunk length overflow".to_owned())?;
        if crc_end > png.len() {
            return Err("truncated PNG chunk".to_owned());
        }
        let data = &png[at + 8..data_end];
        let want_crc = u32::from_be_bytes(png[data_end..crc_end].try_into().unwrap());
        if crc32(&png[at + 4..data_end]) != want_crc {
            return Err("corrupt PNG chunk checksum".to_owned());
        }
        at = crc_end;

        match &kind {
            b"IHDR" => {
                if data.len() != 13 {
                    return Err("invalid IHDR chunk".to_owned());
                }
                let w = u32::from_be_bytes(data[0..4].try_into().unwrap());
                let h = u32::from_be_bytes(data[4..8].try_into().unwrap());
                if w == 0 || h == 0 || w > MAX_DECODE_SIDE || h > MAX_DECODE_SIDE {
                    return Err("unsupported PNG dimensions".to_owned());
                }
                if data[8..13] != [8, 6, 0, 0, 0] {
                    return Err("only 8-bit non-interlaced RGBA PNGs are supported".to_owned());
                }
                dims = Some((w, h));
            }
            b"IDAT" => {
                if idat_multi.is_empty() {
                    if let Some(first) = idat_single.take() {
                        idat_multi.reserve(first.len() + data.len());
                        idat_multi.extend_from_slice(first);
                        idat_multi.extend_from_slice(data);
                    } else {
                        idat_single = Some(data);
                    }
                } else {
                    idat_multi.extend_from_slice(data);
                }
            }
            b"IEND" => {
                saw_iend = true;
                break;
            }
            _ => {}
        }
    }

    let (w, h) = dims.ok_or_else(|| "PNG missing IHDR".to_owned())?;
    let idat: &[u8] = if let Some(single) = idat_single {
        single
    } else {
        &idat_multi
    };
    if !saw_iend || idat.is_empty() {
        return Err("incomplete PNG stream".to_owned());
    }
    let row = w as usize * 4;
    let expected = (row + 1)
        .checked_mul(h as usize)
        .ok_or_else(|| "PNG size overflow".to_owned())?;
    let mut decoder = zune_inflate::DeflateDecoder::new_with_options(
        idat,
        zune_inflate::DeflateOptions::default().set_limit(expected),
    );
    let raw = decoder
        .decode_zlib()
        .map_err(|e| format!("PNG inflate failed: {e}"))?;
    if raw.len() != expected {
        return Err("PNG scanline length mismatch".to_owned());
    }

    let mut out = vec![0u8; row * h as usize];
    for y in 0..h as usize {
        let src = &raw[y * (row + 1)..(y + 1) * (row + 1)];
        let filter = src[0];
        let scan = &src[1..];
        let dst_start = y * row;
        match filter {
            0 => out[dst_start..dst_start + row].copy_from_slice(scan),
            1 => {
                let dst = &mut out[dst_start..dst_start + row];
                dst[..4.min(row)].copy_from_slice(&scan[..4.min(row)]);
                for x in 4..row {
                    dst[x] = scan[x].wrapping_add(dst[x - 4]);
                }
            }
            2 => {
                if y == 0 {
                    out[dst_start..dst_start + row].copy_from_slice(scan);
                } else {
                    let (prev_all, curr_all) = out.split_at_mut(dst_start);
                    let prev = &prev_all[dst_start - row..dst_start];
                    let dst = &mut curr_all[..row];
                    for ((d, &s), &b) in dst.iter_mut().zip(scan).zip(prev) {
                        *d = s.wrapping_add(b);
                    }
                }
            }
            3 => {
                for x in 0..row {
                    let a = if x >= 4 { out[dst_start + x - 4] } else { 0 };
                    let b = if y > 0 { out[dst_start - row + x] } else { 0 };
                    out[dst_start + x] = scan[x].wrapping_add(((a as u16 + b as u16) >> 1) as u8);
                }
            }
            4 => {
                for x in 0..row {
                    let a = if x >= 4 { out[dst_start + x - 4] } else { 0 };
                    let b = if y > 0 { out[dst_start - row + x] } else { 0 };
                    let c = if y > 0 && x >= 4 {
                        out[dst_start - row + x - 4]
                    } else {
                        0
                    };
                    out[dst_start + x] = scan[x].wrapping_add(paeth(a, b, c));
                }
            }
            _ => return Err(format!("unsupported PNG filter {filter}")),
        }
    }
    Ok((w, h, out))
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a, b, c) = (a as i32, b as i32, c as i32);
    let p = a + b - c;
    let pa = (p - a).abs();
    let pb = (p - b).abs();
    let pc = (p - c).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One parsed chunk: its type and data, after its CRC was checked.
    fn chunks(png: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
        assert_eq!(&png[..8], &SIGNATURE);
        let mut at = 8;
        let mut out = Vec::new();
        while at < png.len() {
            let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = png[at + 4..at + 8].try_into().unwrap();
            let data = png[at + 8..at + 8 + len].to_vec();
            let crc = u32::from_be_bytes(png[at + 8 + len..at + 12 + len].try_into().unwrap());
            assert_eq!(
                crc,
                crc32(&png[at + 4..at + 8 + len]),
                "bad CRC on {kind:?}"
            );
            out.push((kind, data));
            at += 12 + len;
        }
        out
    }

    /// Inflates a zlib stream made only of stored blocks and checks its Adler-32.
    fn inflate_stored(zlib: &[u8]) -> Vec<u8> {
        assert_eq!(zlib[0], 0x78);
        assert_eq!(((zlib[0] as u16) << 8 | zlib[1] as u16) % 31, 0);
        let mut at = 2;
        let mut out = Vec::new();
        loop {
            let header = zlib[at];
            assert_eq!(header & 0b110, 0, "only stored blocks are expected");
            let len = u16::from_le_bytes([zlib[at + 1], zlib[at + 2]]);
            let nlen = u16::from_le_bytes([zlib[at + 3], zlib[at + 4]]);
            assert_eq!(len, !nlen);
            at += 5;
            out.extend_from_slice(&zlib[at..at + len as usize]);
            at += len as usize;
            if header & 1 == 1 {
                break;
            }
        }
        let adler = u32::from_be_bytes(zlib[at..at + 4].try_into().unwrap());
        assert_eq!(adler, adler32(&out));
        assert_eq!(at + 4, zlib.len());
        out
    }

    fn decode(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let chunks = chunks(png);
        assert_eq!(&chunks[0].0, b"IHDR");
        assert_eq!(&chunks.last().unwrap().0, b"IEND");
        let ihdr = &chunks[0].1;
        let w = u32::from_be_bytes(ihdr[0..4].try_into().unwrap());
        let h = u32::from_be_bytes(ihdr[4..8].try_into().unwrap());
        assert_eq!(&ihdr[8..], &[8, 6, 0, 0, 0]);
        let idat: Vec<u8> = chunks
            .iter()
            .filter(|c| &c.0 == b"IDAT")
            .flat_map(|c| c.1.clone())
            .collect();
        let raw = inflate_stored(&idat);
        let row = w as usize * 4;
        assert_eq!(raw.len(), (row + 1) * h as usize);
        let mut pixels = Vec::new();
        for line in raw.chunks(row + 1) {
            assert_eq!(line[0], 0, "every scanline uses filter 0");
            pixels.extend_from_slice(&line[1..]);
        }
        (w, h, pixels)
    }

    #[test]
    fn crc32_matches_the_reference_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
    }

    #[test]
    fn adler32_matches_known_values() {
        assert_eq!(adler32(b""), 1);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        let big = vec![0xFFu8; 100_000];
        let mut streamed = Adler::new();
        streamed.feed(&big[..33_333]);
        streamed.feed(&big[33_333..]);
        assert_eq!(streamed.finish(), adler32(&big));
    }

    #[test]
    fn a_small_image_round_trips_with_valid_chunks() {
        let pixels: Vec<u8> = (0..3 * 2 * 4).map(|i| i as u8 * 7).collect();
        let png = encode_rgba(3, 2, &pixels);
        assert_eq!(&png[..8], &SIGNATURE);
        assert_eq!(
            &png[png.len() - 12..],
            &[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]
        );
        assert_eq!(decode(&png), (3, 2, pixels));
    }

    #[test]
    fn rows_wider_than_one_stored_block_split_across_blocks() {
        // 20000 px wide is 80000 bytes a row, so each row spans two blocks.
        let (w, h) = (20_000u32, 3u32);
        let pixels: Vec<u8> = (0..w as usize * h as usize * 4)
            .map(|i| (i % 251) as u8)
            .collect();
        let png = encode_rgba(w, h, &pixels);
        assert_eq!(decode(&png), (w, h, pixels));
    }

    #[test]
    fn a_raw_stream_of_exactly_one_block_ends_in_one_final_block() {
        // 65535 = 255 * 257, and a 64 px row is 257 bytes with its filter byte.
        let (w, h) = (64u32, 255u32);
        let pixels = vec![9u8; w as usize * h as usize * 4];
        let png = encode_rgba(w, h, &pixels);
        let idat = &chunks(&png)[1].1;
        // Header, one block header, the payload and the checksum.
        assert_eq!(idat.len(), 2 + 5 + 65_535 + 4);
        assert_eq!(decode(&png), (w, h, pixels));
    }

    #[test]
    #[should_panic(expected = "width*height*4")]
    fn a_short_buffer_panics() {
        encode_rgba(2, 2, &[0; 15]);
    }

    #[test]
    fn decode_rgba_round_trips_encoded_png_and_rejects_corrupt_bytes() {
        let pixels: Vec<u8> = (0..17 * 9 * 4).map(|i| (i * 13 % 256) as u8).collect();
        let png = encode_rgba(17, 9, &pixels);
        assert_eq!(decode_rgba(&png).unwrap(), (17, 9, pixels));
        assert!(decode_rgba(b"not a png").is_err());
        let mut corrupt = png.clone();
        corrupt[20] ^= 0xFF;
        assert!(decode_rgba(&corrupt).is_err());
    }
}
