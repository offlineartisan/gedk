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

fn samples(data: &[u8], encoding: Encoding, big_endian: bool) -> Result<Vec<f32>, String> {
    let bytes = match encoding {
        Encoding::Int(bits @ (16 | 24 | 32)) => usize::from(bits / 8),
        Encoding::Float => 4,
        Encoding::Int(bits) => return Err(format!("{bits}-bit samples are not supported.")),
    };
    let read = |b: &[u8]| {
        // Left-aligned, so that every size of integer has the same full scale.
        let mut word = [0; 4];
        word[4 - bytes..].copy_from_slice(b);
        if big_endian {
            word[4 - bytes..].reverse();
        }
        match encoding {
            Encoding::Int(_) => i32::from_le_bytes(word) as f32 / 2_147_483_648.0,
            Encoding::Float => f32::from_le_bytes(word),
        }
    };
    Ok(data.chunks_exact(bytes).map(read).collect())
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
