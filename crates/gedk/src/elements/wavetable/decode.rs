//! Reads WAV, AIFF and WT files.

pub(super) struct Audio {
    /// Interleaved, full scale at 1.
    pub samples: Vec<f32>,
    pub channels: usize,
    pub rate: f64,
    /// Samples in one frame of a wavetable, if the file says so.
    pub frame: Option<usize>,
}

pub(super) fn decode(b: &[u8]) -> Result<Audio, String> {
    match (b.get(..4), b.get(8..12)) {
        (Some(b"RIFF"), _) => wav(b),
        (Some(b"vawt"), _) => wt(b),
        (Some(b"FORM"), Some(b"AIFF" | b"AIFC")) => aiff(b),
        _ => Err("This is not a WAV, AIFF or WT file.".into()),
    }
}

/// The samples of every encoding, by format and size.
enum Encoding {
    Int(u16),
    Float,
}

/// Exact power-of-two PCM full-scale reciprocals (`2^-15` for 16-bit, `2^-31` for left-aligned
/// 24-bit and 32-bit signed integers).
///
/// Derivation (0 ULP bit-exact with `i32::from_le_bytes(left_aligned) as f32 / 2_147_483_648.0`):
/// - 16-bit: every `i16` in `[-32768, 32767]` fits exactly in binary32's 24-bit significand, so
///   `((s as i32) << 16) as f32 / 2^31 == (s as f32) * 2^-15` with zero rounding and no subnormals.
/// - 24-bit: every left-aligned 24-bit integer in `[-2^23, 2^23 - 1] * 2^8` fits exactly in
///   binary32 and multiplying by exact `2^-31` shifts only the exponent (no subnormals).
/// - 32-bit: `s as f32` performs the identical nearest-even rounding and `* 2^-31` shifts only
///   the exponent, matching `/ 2_147_483_648.0` bit-for-bit across all `2^32` `i32` values.
const INV_I16_SCALE: f32 = 1.0 / 32_768.0;
const INV_I32_SCALE: f32 = 1.0 / 2_147_483_648.0;

fn samples(data: &[u8], encoding: Encoding, big_endian: bool) -> Result<Vec<f32>, String> {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: `avx2` support was just verified at runtime.
        return match (encoding, big_endian) {
            (Encoding::Int(16), false) => Ok(unsafe { decode_i16_avx2::<false>(data) }),
            (Encoding::Int(16), true) => Ok(unsafe { decode_i16_avx2::<true>(data) }),
            (Encoding::Int(24), false) => Ok(unsafe { decode_i24_avx2::<false>(data) }),
            (Encoding::Int(24), true) => Ok(unsafe { decode_i24_avx2::<true>(data) }),
            (Encoding::Int(32), false) => Ok(unsafe { decode_i32_avx2::<false>(data) }),
            (Encoding::Int(32), true) => Ok(unsafe { decode_i32_avx2::<true>(data) }),
            (Encoding::Float, false) => Ok(decode_f32_le_portable(data)),
            (Encoding::Float, true) => Ok(unsafe { decode_f32_be_avx2(data) }),
            (Encoding::Int(bits), _) => Err(format!("{bits}-bit samples are not supported.")),
        };
    }
    samples_portable(data, encoding, big_endian)
}

fn samples_portable(data: &[u8], encoding: Encoding, big_endian: bool) -> Result<Vec<f32>, String> {
    match (encoding, big_endian) {
        (Encoding::Int(16), false) => {
            let (chunks, _) = data.as_chunks::<2>();
            Ok(chunks
                .iter()
                .map(|&b| f32::from(i16::from_le_bytes(b)) * INV_I16_SCALE)
                .collect())
        }
        (Encoding::Int(16), true) => {
            let (chunks, _) = data.as_chunks::<2>();
            Ok(chunks
                .iter()
                .map(|&b| f32::from(i16::from_be_bytes(b)) * INV_I16_SCALE)
                .collect())
        }
        (Encoding::Int(24), false) => {
            let (chunks, _) = data.as_chunks::<3>();
            Ok(chunks
                .iter()
                .map(|&[b0, b1, b2]| i32::from_le_bytes([0, b0, b1, b2]) as f32 * INV_I32_SCALE)
                .collect())
        }
        (Encoding::Int(24), true) => {
            let (chunks, _) = data.as_chunks::<3>();
            Ok(chunks
                .iter()
                .map(|&[b0, b1, b2]| i32::from_le_bytes([0, b2, b1, b0]) as f32 * INV_I32_SCALE)
                .collect())
        }
        (Encoding::Int(32), false) => {
            let (chunks, _) = data.as_chunks::<4>();
            Ok(chunks
                .iter()
                .map(|&b| i32::from_le_bytes(b) as f32 * INV_I32_SCALE)
                .collect())
        }
        (Encoding::Int(32), true) => {
            let (chunks, _) = data.as_chunks::<4>();
            Ok(chunks
                .iter()
                .map(|&b| i32::from_be_bytes(b) as f32 * INV_I32_SCALE)
                .collect())
        }
        (Encoding::Float, false) => Ok(decode_f32_le_portable(data)),
        (Encoding::Float, true) => {
            let (chunks, _) = data.as_chunks::<4>();
            Ok(chunks.iter().map(|&b| f32::from_be_bytes(b)).collect())
        }
        (Encoding::Int(bits), _) => Err(format!("{bits}-bit samples are not supported.")),
    }
}

fn decode_f32_le_portable(data: &[u8]) -> Vec<f32> {
    let (chunks, _) = data.as_chunks::<4>();
    chunks.iter().map(|&b| f32::from_le_bytes(b)).collect()
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn decode_i16_avx2<const BIG_ENDIAN: bool>(data: &[u8]) -> Vec<f32> {
    use std::arch::x86_64::{
        __m128i, _mm_loadu_si128, _mm_setr_epi8, _mm_shuffle_epi8, _mm256_cvtepi16_epi32,
        _mm256_cvtepi32_ps, _mm256_mul_ps, _mm256_set1_ps, _mm256_storeu_ps,
    };
    let n = data.len() / 2;
    let mut out = Vec::<f32>::with_capacity(n);
    let src = data.as_ptr();
    let dst = out.as_mut_ptr();
    let scale = _mm256_set1_ps(INV_I16_SCALE);
    let bswap16 = _mm_setr_epi8(1, 0, 3, 2, 5, 4, 7, 6, 9, 8, 11, 10, 13, 12, 15, 14);

    let mut i = 0;
    while i + 8 <= n {
        // SAFETY: `i + 8 <= n`, so `2 * i + 16 <= data.len()` and `i + 8 <= out.capacity()`.
        unsafe {
            let mut v = _mm_loadu_si128(src.add(i * 2).cast::<__m128i>());
            if BIG_ENDIAN {
                v = _mm_shuffle_epi8(v, bswap16);
            }
            let f = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_cvtepi16_epi32(v)), scale);
            _mm256_storeu_ps(dst.add(i), f);
        }
        i += 8;
    }
    while i < n {
        let b = [data[i * 2], data[i * 2 + 1]];
        let s = if BIG_ENDIAN {
            i16::from_be_bytes(b)
        } else {
            i16::from_le_bytes(b)
        };
        // SAFETY: `i < n == out.capacity()`.
        unsafe { dst.add(i).write(f32::from(s) * INV_I16_SCALE) };
        i += 1;
    }
    // SAFETY: every element `0..n` has been initialized above.
    unsafe { out.set_len(n) };
    out
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn decode_i24_avx2<const BIG_ENDIAN: bool>(data: &[u8]) -> Vec<f32> {
    use std::arch::x86_64::{
        __m128i, _mm_loadu_si128, _mm256_cvtepi32_ps, _mm256_mul_ps, _mm256_set_m128i,
        _mm256_set1_ps, _mm256_setr_epi8, _mm256_shuffle_epi8, _mm256_storeu_ps,
    };
    let n = data.len() / 3;
    let mut out = Vec::<f32>::with_capacity(n);
    let src = data.as_ptr();
    let dst = out.as_mut_ptr();
    let scale = _mm256_set1_ps(INV_I32_SCALE);
    let shuf = if BIG_ENDIAN {
        _mm256_setr_epi8(
            -1, 2, 1, 0, -1, 5, 4, 3, -1, 8, 7, 6, -1, 11, 10, 9, -1, 2, 1, 0, -1, 5, 4, 3, -1, 8,
            7, 6, -1, 11, 10, 9,
        )
    } else {
        _mm256_setr_epi8(
            -1, 0, 1, 2, -1, 3, 4, 5, -1, 6, 7, 8, -1, 9, 10, 11, -1, 0, 1, 2, -1, 3, 4, 5, -1, 6,
            7, 8, -1, 9, 10, 11,
        )
    };

    // Each iteration reads `src[3*i .. 3*i + 28]` (two 16-byte loads at offsets +0 and +12)
    // to decode 8 24-bit samples (`24` bytes), leaving a 4-byte read-overhang guard for the tail.
    let mut i = 0;
    while i * 3 + 28 <= data.len() {
        // SAFETY: `i * 3 + 28 <= data.len()` and `i + 8 <= n == out.capacity()`.
        unsafe {
            let p = src.add(i * 3);
            let lo = _mm_loadu_si128(p.cast::<__m128i>());
            let hi = _mm_loadu_si128(p.add(12).cast::<__m128i>());
            let packed = _mm256_set_m128i(hi, lo);
            let ints = _mm256_shuffle_epi8(packed, shuf);
            let f = _mm256_mul_ps(_mm256_cvtepi32_ps(ints), scale);
            _mm256_storeu_ps(dst.add(i), f);
        }
        i += 8;
    }
    while i < n {
        let off = i * 3;
        let s = if BIG_ENDIAN {
            i32::from_le_bytes([0, data[off + 2], data[off + 1], data[off]])
        } else {
            i32::from_le_bytes([0, data[off], data[off + 1], data[off + 2]])
        };
        // SAFETY: `i < n == out.capacity()`.
        unsafe { dst.add(i).write(s as f32 * INV_I32_SCALE) };
        i += 1;
    }
    // SAFETY: every element `0..n` has been initialized above.
    unsafe { out.set_len(n) };
    out
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn decode_i32_avx2<const BIG_ENDIAN: bool>(data: &[u8]) -> Vec<f32> {
    use std::arch::x86_64::{
        __m256i, _mm256_cvtepi32_ps, _mm256_loadu_si256, _mm256_mul_ps, _mm256_set1_ps,
        _mm256_setr_epi8, _mm256_shuffle_epi8, _mm256_storeu_ps,
    };
    let n = data.len() / 4;
    let mut out = Vec::<f32>::with_capacity(n);
    let src = data.as_ptr();
    let dst = out.as_mut_ptr();
    let scale = _mm256_set1_ps(INV_I32_SCALE);
    let bswap32 = _mm256_setr_epi8(
        3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8, 15, 14, 13, 12, 3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8,
        15, 14, 13, 12,
    );

    let mut i = 0;
    while i + 8 <= n {
        // SAFETY: `i + 8 <= n`, so `4 * i + 32 <= data.len()` and `i + 8 <= out.capacity()`.
        unsafe {
            let mut v = _mm256_loadu_si256(src.add(i * 4).cast::<__m256i>());
            if BIG_ENDIAN {
                v = _mm256_shuffle_epi8(v, bswap32);
            }
            let f = _mm256_mul_ps(_mm256_cvtepi32_ps(v), scale);
            _mm256_storeu_ps(dst.add(i), f);
        }
        i += 8;
    }
    while i < n {
        let off = i * 4;
        let b = [data[off], data[off + 1], data[off + 2], data[off + 3]];
        let s = if BIG_ENDIAN {
            i32::from_be_bytes(b)
        } else {
            i32::from_le_bytes(b)
        };
        // SAFETY: `i < n == out.capacity()`.
        unsafe { dst.add(i).write(s as f32 * INV_I32_SCALE) };
        i += 1;
    }
    // SAFETY: every element `0..n` has been initialized above.
    unsafe { out.set_len(n) };
    out
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn decode_f32_be_avx2(data: &[u8]) -> Vec<f32> {
    use std::arch::x86_64::{
        __m256i, _mm256_loadu_si256, _mm256_setr_epi8, _mm256_shuffle_epi8, _mm256_storeu_si256,
    };
    let n = data.len() / 4;
    let mut out = Vec::<f32>::with_capacity(n);
    let src = data.as_ptr();
    let dst = out.as_mut_ptr();
    let bswap32 = _mm256_setr_epi8(
        3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8, 15, 14, 13, 12, 3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8,
        15, 14, 13, 12,
    );

    let mut i = 0;
    while i + 8 <= n {
        // SAFETY: `i + 8 <= n`, so `4 * i + 32 <= data.len()` and `i + 8 <= out.capacity()`.
        unsafe {
            let v = _mm256_loadu_si256(src.add(i * 4).cast::<__m256i>());
            let swapped = _mm256_shuffle_epi8(v, bswap32);
            _mm256_storeu_si256(dst.add(i).cast::<__m256i>(), swapped);
        }
        i += 8;
    }
    while i < n {
        let off = i * 4;
        let b = [data[off], data[off + 1], data[off + 2], data[off + 3]];
        // SAFETY: `i < n == out.capacity()`.
        unsafe { dst.add(i).write(f32::from_be_bytes(b)) };
        i += 1;
    }
    // SAFETY: every element `0..n` has been initialized above.
    unsafe { out.set_len(n) };
    out
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The chunks of a RIFF or IFF file. Some writers leave the size of the last one wrong, so it
/// ends with the file.
fn chunks(b: &[u8], big_endian: bool) -> impl Iterator<Item = (&[u8], &[u8])> {
    let mut at = 12;
    std::iter::from_fn(move || {
        let (id, size) = (b.get(at..at + 4)?, u32_at(b, at + 4)?);
        let size = if big_endian { size.swap_bytes() } else { size } as usize;
        let from = at + 8;
        let to = from.saturating_add(size).min(b.len());
        at = to + (size & 1);
        Some((id, &b[from..to]))
    })
}

fn wt(b: &[u8]) -> Result<Audio, String> {
    const INT16: u16 = 4;
    let head = (u32_at(b, 4), u16_at(b, 8), u16_at(b, 10));
    let (Some(len), Some(count), Some(flags)) = head else {
        return Err("This WT file is cut short.".into());
    };
    let (len, count) = (len as usize, usize::from(count));
    let (width, encoding) = if flags & INT16 != 0 {
        (2, Encoding::Int(16))
    } else {
        (4, Encoding::Float)
    };
    let data = len
        .checked_mul(count)
        .and_then(|n| n.checked_mul(width))
        .and_then(|n| b.get(12..)?.get(..n))
        .ok_or("This WT file is cut short.")?;
    Ok(Audio {
        samples: samples(data, encoding, false)?,
        channels: 1,
        rate: 48_000.0,
        frame: Some(len),
    })
}

fn wav(b: &[u8]) -> Result<Audio, String> {
    let (mut format, mut data) = (None, None);
    // The loop of a sampler chunk is one frame, but the wavetable chunks say it outright.
    let (mut stated, mut looped) = (None, None);
    for (id, body) in chunks(b, false) {
        match id {
            b"fmt " => format = Some(body),
            b"data" => data = Some(body),
            b"clm " => {
                stated = body.strip_prefix(b"<!>").and_then(|text| {
                    let digits = text.iter().take_while(|c| c.is_ascii_digit()).count();
                    std::str::from_utf8(&text[..digits]).ok()?.parse().ok()
                });
            }
            b"srge" => stated = u32_at(body, 4).map(|n| n as usize),
            b"uhWT" => stated = stated.or(Some(2048)),
            b"smpl" if u32_at(body, 28).is_some_and(|loops| loops > 0) => {
                looped = u32_at(body, 44)
                    .zip(u32_at(body, 48))
                    .and_then(|(a, z)| (z.checked_sub(a)? as usize).checked_add(1));
            }
            _ => {}
        }
    }
    let (Some(format), Some(data)) = (format, data) else {
        return Err("This WAV file has no audio.".into());
    };
    let field = |at| u16_at(format, at).ok_or("This WAV file is cut short.");
    let (mut tag, channels, bits) = (field(0)?, usize::from(field(2)?).max(1), field(14)?);
    if tag == 0xfffe {
        tag = field(24)?;
    }
    let encoding = match (tag, bits) {
        (1, bits) => Encoding::Int(bits),
        (3, 32) => Encoding::Float,
        _ => {
            return Err(format!(
                "WAV format {tag} with {bits} bits is not supported."
            ));
        }
    };
    let samples = samples(data, encoding, false)?;
    let length = samples.len() / channels;
    // A loop much longer than any frame is only a loop.
    let looped = looped.filter(|n| *n <= 16_384);
    let fits = |n: &usize| (2..=length).contains(n);
    Ok(Audio {
        samples,
        channels,
        rate: f64::from(u32_at(format, 4).unwrap_or(0)),
        frame: stated.filter(fits).or(looped.filter(fits)),
    })
}

fn aiff(b: &[u8]) -> Result<Audio, String> {
    let (mut format, mut data) = (None, None);
    for (id, body) in chunks(b, true) {
        match id {
            b"COMM" => format = body.get(..18).map(|head| (head, body.get(18..22))),
            b"SSND" => data = body.get(8..),
            _ => {}
        }
    }
    let (Some((format, packing)), Some(data)) = (format, data) else {
        return Err("This AIFF file has no audio.".into());
    };
    let short = |at: usize| u16::from_be_bytes([format[at], format[at + 1]]);
    let (encoding, big_endian) = match packing {
        None | Some(b"NONE" | b"twos") => (Encoding::Int(short(6)), true),
        Some(b"sowt") => (Encoding::Int(short(6)), false),
        Some(b"fl32" | b"FL32") => (Encoding::Float, true),
        Some(_) => return Err("Compressed AIFF files are not supported.".into()),
    };
    // The rate is an 80-bit float: 16 bits of exponent, then the mantissa.
    let mantissa = u64::from_be_bytes(format[10..18].try_into().expect("eight bytes"));
    let exponent = i32::from(short(8) & 0x7fff) - 16_383 - 63;
    Ok(Audio {
        samples: samples(data, encoding, big_endian)?,
        channels: usize::from(short(0)).max(1),
        rate: mantissa as f64 * 2_f64.powi(exponent),
        frame: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ref_samples(data: &[u8], encoding: Encoding, big_endian: bool) -> Result<Vec<f32>, String> {
        let width = match encoding {
            Encoding::Int(16) => 2,
            Encoding::Int(24) => 3,
            Encoding::Int(32) | Encoding::Float => 4,
            Encoding::Int(bits) => return Err(format!("{bits}-bit samples are not supported.")),
        };
        let mut bytes = [0_u8; 4];
        Ok(data
            .chunks_exact(width)
            .map(|sample| {
                bytes = [0; 4];
                bytes[4 - width..].copy_from_slice(sample);
                if big_endian {
                    bytes[4 - width..].reverse();
                }
                match encoding {
                    Encoding::Float => f32::from_le_bytes(bytes),
                    Encoding::Int(_) => i32::from_le_bytes(bytes) as f32 / 2_147_483_648.0,
                }
            })
            .collect())
    }

    fn assert_bits_eq(label: &str, got: &[f32], expected: &[f32]) {
        assert_eq!(got.len(), expected.len(), "{label}: length mismatch");
        for (i, (&g, &e)) in got.iter().zip(expected.iter()).enumerate() {
            assert_eq!(
                g.to_bits(),
                e.to_bits(),
                "{label}[{i}]: got={g:?} (0x{:08x}) expected={e:?} (0x{:08x})",
                g.to_bits(),
                e.to_bits()
            );
        }
    }

    #[test]
    fn samples_exhaustive_i16_le_and_be_match_reference() {
        let mut all_le = Vec::with_capacity(65_536 * 2);
        let mut all_be = Vec::with_capacity(65_536 * 2);
        for v in i16::MIN..=i16::MAX {
            all_le.extend_from_slice(&v.to_le_bytes());
            all_be.extend_from_slice(&v.to_be_bytes());
        }
        for (be, bytes) in [(false, &all_le), (true, &all_be)] {
            let expected = ref_samples(bytes, Encoding::Int(16), be).unwrap();
            assert_bits_eq(
                "i16 portable all",
                &samples_portable(bytes, Encoding::Int(16), be).unwrap(),
                &expected,
            );
            assert_bits_eq(
                "i16 dispatch all",
                &samples(bytes, Encoding::Int(16), be).unwrap(),
                &expected,
            );
            for n in [0usize, 1, 7, 8, 9, 15, 16, 17] {
                let slice = &bytes[..n * 2 + 1]; // include 1 trailing truncated byte
                let exp_n = ref_samples(slice, Encoding::Int(16), be).unwrap();
                assert_bits_eq(
                    "i16 portable tail",
                    &samples_portable(slice, Encoding::Int(16), be).unwrap(),
                    &exp_n,
                );
                assert_bits_eq(
                    "i16 dispatch tail",
                    &samples(slice, Encoding::Int(16), be).unwrap(),
                    &exp_n,
                );
            }
        }
    }

    #[test]
    fn samples_i24_le_and_be_boundary_and_tails_match_reference() {
        let values: Vec<i32> = [
            -(1 << 23),
            (1 << 23) - 1,
            0,
            -1,
            1,
            0x01_02_03,
            -0x01_02_03,
            0x7f_00_01,
            -0x7f_00_01,
            0x12_34_56,
            -0x65_43_21,
        ]
        .into_iter()
        .chain((0..64_i32).map(|k| (k.wrapping_mul(265_443_576)) >> 8))
        .collect();

        let mut le = Vec::with_capacity(values.len() * 3 + 2);
        let mut be = Vec::with_capacity(values.len() * 3 + 2);
        for &v in &values {
            let b = v.to_le_bytes();
            le.extend_from_slice(&[b[0], b[1], b[2]]);
            be.extend_from_slice(&[b[2], b[1], b[0]]);
        }
        // Trailing incomplete sample bytes that must be ignored.
        le.extend_from_slice(&[0xaa, 0xbb]);
        be.extend_from_slice(&[0xaa, 0xbb]);

        for (is_be, buf) in [(false, &le), (true, &be)] {
            // Cover exact AVX2 28-byte overhang boundary (`n=9` -> 27B scalar, `n=10` -> 30B SIMD+tail,
            // `n=17` -> 51B 1xSIMD+9tail, `n=18` -> 54B 2xSIMD+2tail) plus truncated tail bytes.
            for n in [
                0usize,
                1,
                2,
                7,
                8,
                9,
                10,
                11,
                16,
                17,
                18,
                25,
                37,
                values.len(),
            ] {
                for extra in [0usize, 1, 2] {
                    let len = (n * 3 + extra).min(buf.len());
                    let slice = &buf[..len];
                    let expected = ref_samples(slice, Encoding::Int(24), is_be).unwrap();
                    assert_bits_eq(
                        "i24 portable",
                        &samples_portable(slice, Encoding::Int(24), is_be).unwrap(),
                        &expected,
                    );
                    assert_bits_eq(
                        "i24 dispatch",
                        &samples(slice, Encoding::Int(24), is_be).unwrap(),
                        &expected,
                    );
                }
            }
        }
    }

    #[test]
    fn samples_i32_and_f32_le_and_be_match_reference() {
        let ints: [i32; 19] = [
            i32::MIN,
            i32::MAX,
            0,
            -1,
            1,
            (1 << 24) + 1,
            -(1 << 24) - 1,
            0x1234_5678,
            -0x1234_5678,
            0x7fff_ff00,
            -0x7fff_ff00,
            0x0000_0081,
            -0x0000_0081,
            0x4000_0001,
            -0x4000_0001,
            0x2345_6789,
            -0x2345_6789,
            0x55aa_33cc,
            -0x55aa_33cc,
        ];
        let mut i32_le = Vec::new();
        let mut i32_be = Vec::new();
        for v in ints {
            i32_le.extend_from_slice(&v.to_le_bytes());
            i32_be.extend_from_slice(&v.to_be_bytes());
        }
        i32_le.extend_from_slice(&[0x11, 0x22, 0x33]);
        i32_be.extend_from_slice(&[0x11, 0x22, 0x33]);

        for (is_be, buf) in [(false, &i32_le), (true, &i32_be)] {
            for n in [0usize, 1, 7, 8, 9, 16, 17, ints.len()] {
                let slice = &buf[..n * 4 + 3];
                let expected = ref_samples(slice, Encoding::Int(32), is_be).unwrap();
                assert_bits_eq(
                    "i32 portable",
                    &samples_portable(slice, Encoding::Int(32), is_be).unwrap(),
                    &expected,
                );
                assert_bits_eq(
                    "i32 dispatch",
                    &samples(slice, Encoding::Int(32), is_be).unwrap(),
                    &expected,
                );
            }
        }

        let floats: [f32; 17] = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            0.5,
            -0.25,
            f32::MIN_POSITIVE,
            1.0e-40,
            -1.0e-40,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::from_bits(0x7fc0_0001),
            f32::from_bits(0xffc0_1234),
            123.456,
            -987.654,
            std::f32::consts::PI,
            -std::f32::consts::E,
        ];
        let mut f32_le = Vec::new();
        let mut f32_be = Vec::new();
        for v in floats {
            f32_le.extend_from_slice(&v.to_le_bytes());
            f32_be.extend_from_slice(&v.to_be_bytes());
        }
        f32_le.push(0x99);
        f32_be.push(0x99);

        for (is_be, buf) in [(false, &f32_le), (true, &f32_be)] {
            for n in [0usize, 1, 7, 8, 9, 16, floats.len()] {
                let slice = &buf[..n * 4 + 1];
                let expected = ref_samples(slice, Encoding::Float, is_be).unwrap();
                assert_bits_eq(
                    "f32 portable",
                    &samples_portable(slice, Encoding::Float, is_be).unwrap(),
                    &expected,
                );
                assert_bits_eq(
                    "f32 dispatch",
                    &samples(slice, Encoding::Float, is_be).unwrap(),
                    &expected,
                );
            }
        }
    }

    #[test]
    fn samples_unsupported_bit_depth_returns_err() {
        assert!(samples(&[0; 16], Encoding::Int(8), false).is_err());
        assert!(samples(&[0; 16], Encoding::Int(8), true).is_err());
        assert!(samples_portable(&[0; 16], Encoding::Int(8), false).is_err());
    }
}
