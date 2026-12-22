//! Compile-time audio asset decoding (WAV & AIFF) and deterministic JSFX WAV staging.
//!
//! Decodes uncompressed PCM and IEEE-float audio assets into interleaved `f32` frames at compile
//! time so:
//! - Native targets embed the validated sample payload directly in `.rodata` (zero heap allocation
//!   and no external `ResourceProvider` needed when relocated).
//! - `--target jsfx` stages a normalized 32-bit IEEE float `.wav` into a deterministic sibling
//!   asset directory next to the emitted `.jsfx` file so both `ysfx` and REAPER load WAV and AIFF
//!   assets identically (including `truncate: true` bounds) even with an empty `REAPER/Data`.

use std::fmt;

use crate::sha256;

/// Decoded, validated compile-time audio asset payload.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedAudioAsset {
    /// Number of frames per channel (after optional `truncate`).
    pub frames: usize,
    /// Number of audio channels (`>= 1`).
    pub channels: usize,
    /// Source sample rate in Hz (`> 0`).
    pub sample_rate: u32,
    /// Channel-interleaved normalized `f32` samples (`frames * channels` elements).
    pub samples: Vec<f32>,
}

/// Failure while validating or decoding an audio asset at compile time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioAssetError {
    pub code: &'static str,
    pub message: String,
}

impl fmt::Display for AudioAssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// Decodes a WAV or AIFF byte buffer into interleaved `f32` samples and validates `max_frames`.
///
/// Supported formats:
/// - **WAV** (`RIFF`/`WAVE`): 16-bit, 24-bit, and 32-bit signed integer PCM (`format = 1` or
///   `WAVE_FORMAT_EXTENSIBLE` PCM) and 32-bit IEEE float (`format = 3` or
///   `WAVE_FORMAT_EXTENSIBLE` IEEE float).
/// - **AIFF** (`FORM`/`AIFF`): uncompressed 16-bit, 24-bit, and 32-bit big-endian signed PCM.
pub fn decode_audio_asset(
    bytes: &[u8],
    max_frames: Option<usize>,
    truncate: bool,
) -> Result<DecodedAudioAsset, AudioAssetError> {
    if bytes.len() < 12 {
        return Err(AudioAssetError {
            code: "audio-asset-corrupt",
            message: "audio asset is too small to contain a valid WAV or AIFF header".to_string(),
        });
    }

    let mut decoded = match (&bytes[0..4], &bytes[8..12]) {
        (b"RIFF", b"WAVE") => decode_wav(bytes)?,
        (b"FORM", b"AIFF") => decode_aiff(bytes)?,
        (b"FORM", b"AIFC") => {
            return Err(AudioAssetError {
                code: "audio-asset-unsupported-format",
                message: "compressed AIFF-C (`AIFC`) is not supported; use uncompressed WAV (16/24/32-bit PCM or 32-bit float) or AIFF (16/24/32-bit PCM)".to_string(),
            });
        }
        _ => {
            return Err(AudioAssetError {
                code: "audio-asset-unsupported-format",
                message: "unsupported audio asset format; expected WAV (16/24/32-bit PCM or 32-bit float) or AIFF (16/24/32-bit PCM)".to_string(),
            });
        }
    };

    if let Some(limit) = max_frames
        && decoded.frames > limit
    {
        if truncate {
            decoded.frames = limit;
            decoded.samples.truncate(limit.saturating_mul(decoded.channels));
        } else {
            return Err(AudioAssetError {
                code: "audio-asset-too-large",
                message: format!(
                    "audio asset has {} frames per channel, exceeding `maxFrames: {limit}` (pass `truncate: true` to truncate)",
                    decoded.frames
                ),
            });
        }
    }

    Ok(decoded)
}

/// Encodes a [`DecodedAudioAsset`] as a standard 32-bit IEEE float WAV (with `fact` chunk)
/// for deterministic `--target jsfx` sibling asset staging.
pub fn encode_wav_f32(asset: &DecodedAudioAsset) -> Vec<u8> {
    let channels = asset.channels as u16;
    let sample_rate = asset.sample_rate;
    let bits_per_sample: u16 = 32;
    let block_align = channels.saturating_mul(4);
    let byte_rate = sample_rate.saturating_mul(block_align as u32);
    let data_bytes = (asset.samples.len() as u32).saturating_mul(4);
    // 4 ("WAVE") + (8 + 16) fmt + (8 + 4) fact + (8 + data_bytes) data
    let riff_size = 4u32
        .saturating_add(24)
        .saturating_add(12)
        .saturating_add(8)
        .saturating_add(data_bytes);

    let mut out = Vec::with_capacity(8 + riff_size as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");

    // `fmt ` chunk (16 bytes, IEEE float = 3)
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());

    // `fact` chunk (required by WAVEFORMATEX for IEEE float)
    out.extend_from_slice(b"fact");
    out.extend_from_slice(&4u32.to_le_bytes());
    out.extend_from_slice(&(asset.frames as u32).to_le_bytes());

    // `data` chunk
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in &asset.samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

/// Computes the deterministic effect-relative path for a staged JSFX audio asset:
/// `<entry_stem>_assets/<asset_stem>_<sha256_8hex>.wav`.
pub fn staged_relative_path(entry_id: &str, asset_id: &str, staged_wav_bytes: &[u8]) -> String {
    let entry_file = entry_id.rsplit('/').next().unwrap_or(entry_id);
    let entry_stem = entry_file.strip_suffix(".gedk").unwrap_or(entry_file);
    let safe_entry = sanitize_stem(entry_stem, "effect");

    let asset_file = asset_id.rsplit('/').next().unwrap_or(asset_id);
    let asset_stem = asset_file
        .rsplit_once('.')
        .map(|(s, _)| s)
        .unwrap_or(asset_file);
    let safe_asset = sanitize_stem(asset_stem, "asset");

    let digest = sha256(staged_wav_bytes);
    let hash8 = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    format!("{safe_entry}_assets/{safe_asset}_{hash8}.wav")
}

fn sanitize_stem(raw: &str, fallback: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    while s.starts_with('.') {
        s.remove(0);
    }
    if s.is_empty() {
        fallback.to_string()
    } else {
        s
    }
}

const KSDATAFORMAT_SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

#[derive(Clone, Copy)]
enum WavSampleEncoding {
    Pcm16,
    Pcm24,
    Pcm32,
    Float32,
}

fn decode_wav(bytes: &[u8]) -> Result<DecodedAudioAsset, AudioAssetError> {
    let mut pos = 12usize;
    let mut fmt_info: Option<(WavSampleEncoding, usize, u32, usize)> = None;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body_start = pos + 8;
        let Some(body_end) = body_start.checked_add(chunk_size) else {
            return Err(AudioAssetError {
                code: "audio-asset-corrupt",
                message: "corrupt WAV chunk size overflow".to_string(),
            });
        };
        if body_end > bytes.len() {
            return Err(AudioAssetError {
                code: "audio-asset-corrupt",
                message: format!(
                    "corrupt WAV: chunk `{}` extends past end of file",
                    String::from_utf8_lossy(chunk_id)
                ),
            });
        }
        let body = &bytes[body_start..body_end];

        if chunk_id == b"fmt " {
            if body.len() < 16 {
                return Err(AudioAssetError {
                    code: "audio-asset-corrupt",
                    message: "corrupt WAV: `fmt ` chunk is shorter than 16 bytes".to_string(),
                });
            }
            let audio_format = u16::from_le_bytes([body[0], body[1]]);
            let channels = u16::from_le_bytes([body[2], body[3]]) as usize;
            let sample_rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            let block_align = u16::from_le_bytes([body[12], body[13]]) as usize;
            let bits_per_sample = u16::from_le_bytes([body[14], body[15]]);

            if channels == 0 {
                return Err(AudioAssetError {
                    code: "audio-asset-corrupt",
                    message: "corrupt WAV: channel count must be at least 1".to_string(),
                });
            }
            if sample_rate == 0 {
                return Err(AudioAssetError {
                    code: "audio-asset-corrupt",
                    message: "corrupt WAV: sample rate must be positive".to_string(),
                });
            }

            let resolved_format = if audio_format == 0xFFFE {
                if body.len() < 40 {
                    return Err(AudioAssetError {
                        code: "audio-asset-corrupt",
                        message: "corrupt WAV: `WAVE_FORMAT_EXTENSIBLE` `fmt ` chunk is truncated"
                            .to_string(),
                    });
                }
                let subformat = &body[24..40];
                if subformat == KSDATAFORMAT_SUBTYPE_PCM {
                    1u16
                } else if subformat == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
                    3u16
                } else {
                    return Err(AudioAssetError {
                        code: "audio-asset-unsupported-format",
                        message: "unsupported `WAVE_FORMAT_EXTENSIBLE` WAV subformat; expected 16/24/32-bit PCM or 32-bit IEEE float".to_string(),
                    });
                }
            } else {
                audio_format
            };

            let encoding = match (resolved_format, bits_per_sample) {
                (1, 16) => WavSampleEncoding::Pcm16,
                (1, 24) => WavSampleEncoding::Pcm24,
                (1, 32) => WavSampleEncoding::Pcm32,
                (3, 32) => WavSampleEncoding::Float32,
                (1, bps) => {
                    return Err(AudioAssetError {
                        code: "audio-asset-unsupported-format",
                        message: format!(
                            "unsupported WAV PCM bit depth {bps}; supported depths are 16, 24, and 32-bit PCM and 32-bit IEEE float"
                        ),
                    });
                }
                (3, bps) => {
                    return Err(AudioAssetError {
                        code: "audio-asset-unsupported-format",
                        message: format!(
                            "unsupported WAV IEEE float bit depth {bps}; only 32-bit IEEE float is supported"
                        ),
                    });
                }
                (tag, _) => {
                    return Err(AudioAssetError {
                        code: "audio-asset-unsupported-format",
                        message: format!(
                            "unsupported WAV format tag {tag}; expected PCM (1) or 32-bit IEEE float (3)"
                        ),
                    });
                }
            };

            let bytes_per_sample = (bits_per_sample as usize) / 8;
            let expected_block_align = channels.saturating_mul(bytes_per_sample);
            if block_align != expected_block_align {
                return Err(AudioAssetError {
                    code: "audio-asset-corrupt",
                    message: format!(
                        "corrupt WAV: block align {block_align} does not match channels ({channels}) * bytes per sample ({bytes_per_sample})"
                    ),
                });
            }
            fmt_info = Some((encoding, channels, sample_rate, block_align));
        } else if chunk_id == b"data" {
            data_slice = Some(body);
        }

        // RIFF chunks are padded to an even byte boundary.
        pos = body_end.saturating_add(chunk_size & 1);
    }

    let Some((encoding, channels, sample_rate, block_align)) = fmt_info else {
        return Err(AudioAssetError {
            code: "audio-asset-corrupt",
            message: "corrupt WAV: missing `fmt ` chunk".to_string(),
        });
    };
    let Some(data) = data_slice else {
        return Err(AudioAssetError {
            code: "audio-asset-corrupt",
            message: "corrupt WAV: missing `data` chunk".to_string(),
        });
    };
    if data.len() % block_align != 0 {
        return Err(AudioAssetError {
            code: "audio-asset-corrupt",
            message: format!(
                "corrupt WAV: `data` chunk byte length ({}) is not a multiple of frame size ({block_align})",
                data.len()
            ),
        });
    }

    let frames = data.len() / block_align;
    let total_samples = frames.checked_mul(channels).ok_or_else(|| AudioAssetError {
        code: "audio-asset-corrupt",
        message: "corrupt WAV: sample count overflow".to_string(),
    })?;
    let mut samples = Vec::with_capacity(total_samples);

    match encoding {
        WavSampleEncoding::Pcm16 => {
            for c in data.chunks_exact(2) {
                let v = i16::from_le_bytes([c[0], c[1]]);
                samples.push((v as f32) / 32768.0_f32);
            }
        }
        WavSampleEncoding::Pcm24 => {
            for c in data.chunks_exact(3) {
                let raw = ((c[0] as u32) | ((c[1] as u32) << 8) | ((c[2] as u32) << 16)) << 8;
                let signed = (raw as i32) >> 8;
                samples.push((signed as f32) / 8_388_608.0_f32);
            }
        }
        WavSampleEncoding::Pcm32 => {
            for c in data.chunks_exact(4) {
                let v = i32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                samples.push(((v as f64) / 2_147_483_648.0_f64) as f32);
            }
        }
        WavSampleEncoding::Float32 => {
            for c in data.chunks_exact(4) {
                let v = f32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                samples.push(if v.is_finite() { v } else { 0.0_f32 });
            }
        }
    }

    Ok(DecodedAudioAsset {
        frames,
        channels,
        sample_rate,
        samples,
    })
}

fn decode_aiff(bytes: &[u8]) -> Result<DecodedAudioAsset, AudioAssetError> {
    let mut pos = 12usize;
    let mut comm_info: Option<(usize, usize, u16, u32)> = None; // (channels, num_frames, bits, sample_rate)
    let mut ssnd_data: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_size = u32::from_be_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body_start = pos + 8;
        let Some(body_end) = body_start.checked_add(chunk_size) else {
            return Err(AudioAssetError {
                code: "audio-asset-corrupt",
                message: "corrupt AIFF chunk size overflow".to_string(),
            });
        };
        if body_end > bytes.len() {
            return Err(AudioAssetError {
                code: "audio-asset-corrupt",
                message: format!(
                    "corrupt AIFF: chunk `{}` extends past end of file",
                    String::from_utf8_lossy(chunk_id)
                ),
            });
        }
        let body = &bytes[body_start..body_end];

        if chunk_id == b"COMM" {
            if body.len() < 18 {
                return Err(AudioAssetError {
                    code: "audio-asset-corrupt",
                    message: "corrupt AIFF: `COMM` chunk is shorter than 18 bytes".to_string(),
                });
            }
            let channels = u16::from_be_bytes([body[0], body[1]]) as usize;
            let num_frames = u32::from_be_bytes([body[2], body[3], body[4], body[5]]) as usize;
            let sample_size = u16::from_be_bytes([body[6], body[7]]);
            let sr_f64 = decode_ieee80_be(&body[8..18]);

            if channels == 0 {
                return Err(AudioAssetError {
                    code: "audio-asset-corrupt",
                    message: "corrupt AIFF: channel count must be at least 1".to_string(),
                });
            }
            if !sr_f64.is_finite() || sr_f64 <= 0.0 || sr_f64 > (u32::MAX as f64) {
                return Err(AudioAssetError {
                    code: "audio-asset-corrupt",
                    message: "corrupt AIFF: invalid sample rate in `COMM` chunk".to_string(),
                });
            }
            if !matches!(sample_size, 16 | 24 | 32) {
                return Err(AudioAssetError {
                    code: "audio-asset-unsupported-format",
                    message: format!(
                        "unsupported AIFF PCM bit depth {sample_size}; supported depths are 16, 24, and 32-bit PCM"
                    ),
                });
            }
            comm_info = Some((channels, num_frames, sample_size, sr_f64.round() as u32));
        } else if chunk_id == b"SSND" {
            if body.len() < 8 {
                return Err(AudioAssetError {
                    code: "audio-asset-corrupt",
                    message: "corrupt AIFF: `SSND` chunk is shorter than 8 bytes".to_string(),
                });
            }
            let offset = u32::from_be_bytes([body[0], body[1], body[2], body[3]]) as usize;
            let data_start = 8usize.saturating_add(offset);
            if data_start > body.len() {
                return Err(AudioAssetError {
                    code: "audio-asset-corrupt",
                    message: "corrupt AIFF: `SSND` offset exceeds chunk length".to_string(),
                });
            }
            ssnd_data = Some(&body[data_start..]);
        }

        // IFF chunks are padded to an even byte boundary.
        pos = body_end.saturating_add(chunk_size & 1);
    }

    let Some((channels, num_frames, sample_size, sample_rate)) = comm_info else {
        return Err(AudioAssetError {
            code: "audio-asset-corrupt",
            message: "corrupt AIFF: missing `COMM` chunk".to_string(),
        });
    };

    let bytes_per_sample = (sample_size as usize) / 8;
    let total_samples = num_frames.checked_mul(channels).ok_or_else(|| AudioAssetError {
        code: "audio-asset-corrupt",
        message: "corrupt AIFF: sample count overflow".to_string(),
    })?;
    let expected_bytes = total_samples
        .checked_mul(bytes_per_sample)
        .ok_or_else(|| AudioAssetError {
            code: "audio-asset-corrupt",
            message: "corrupt AIFF: byte length overflow".to_string(),
        })?;

    if expected_bytes == 0 {
        return Ok(DecodedAudioAsset {
            frames: 0,
            channels,
            sample_rate,
            samples: Vec::new(),
        });
    }

    let Some(data) = ssnd_data else {
        return Err(AudioAssetError {
            code: "audio-asset-corrupt",
            message: "corrupt AIFF: missing `SSND` chunk".to_string(),
        });
    };
    if data.len() < expected_bytes {
        return Err(AudioAssetError {
            code: "audio-asset-corrupt",
            message: format!(
                "corrupt AIFF: `SSND` chunk has {} bytes, expected at least {expected_bytes}",
                data.len()
            ),
        });
    }
    let pcm = &data[..expected_bytes];
    let mut samples = Vec::with_capacity(total_samples);

    match sample_size {
        16 => {
            for c in pcm.chunks_exact(2) {
                let v = i16::from_be_bytes([c[0], c[1]]);
                samples.push((v as f32) / 32768.0_f32);
            }
        }
        24 => {
            for c in pcm.chunks_exact(3) {
                let raw = ((c[0] as u32) << 24) | ((c[1] as u32) << 16) | ((c[2] as u32) << 8);
                let signed = (raw as i32) >> 8;
                samples.push((signed as f32) / 8_388_608.0_f32);
            }
        }
        32 => {
            for c in pcm.chunks_exact(4) {
                let v = i32::from_be_bytes([c[0], c[1], c[2], c[3]]);
                samples.push(((v as f64) / 2_147_483_648.0_f64) as f32);
            }
        }
        _ => unreachable!(),
    }

    Ok(DecodedAudioAsset {
        frames: num_frames,
        channels,
        sample_rate,
        samples,
    })
}

/// Decodes an 80-bit big-endian IEEE 754 extended-precision float (AIFF `COMM` sample rate).
fn decode_ieee80_be(b: &[u8]) -> f64 {
    let exp_raw = u16::from_be_bytes([b[0], b[1]]);
    let sign = if (exp_raw & 0x8000) != 0 { -1.0_f64 } else { 1.0_f64 };
    let exp = (exp_raw & 0x7FFF) as i32;
    let mant = u64::from_be_bytes([b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9]]);
    if exp == 0 && mant == 0 {
        return 0.0;
    }
    if exp == 0x7FFF {
        return if mant == 0 {
            sign * f64::INFINITY
        } else {
            f64::NAN
        };
    }
    // Value is sign * mant * 2^(exp - 16383 - 63)
    let shift = exp - 16383 - 63;
    sign * (mant as f64) * 2.0_f64.powi(shift)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_wav(format: u16, channels: u16, sample_rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let block_align = channels * (bits / 8);
        let byte_rate = sample_rate * (block_align as u32);
        let riff_size = 4 + 24 + 8 + (data.len() as u32) + ((data.len() as u32) & 1);
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&format.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        if data.len() & 1 == 1 {
            out.push(0);
        }
        out
    }

    fn encode_ieee80_be_u32(sr: u32) -> [u8; 10] {
        let mut out = [0u8; 10];
        if sr == 0 {
            return out;
        }
        let lz = sr.leading_zeros();
        let exp = (16383 + 31 - lz) as u16;
        let mant = (sr as u64) << (32 + lz);
        out[0..2].copy_from_slice(&exp.to_be_bytes());
        out[2..10].copy_from_slice(&mant.to_be_bytes());
        out
    }

    fn make_aiff(channels: u16, num_frames: u32, bits: u16, sr: u32, pcm: &[u8]) -> Vec<u8> {
        let ssnd_body_len = 8 + pcm.len() as u32;
        let ssnd_pad = ssnd_body_len & 1;
        let form_size = 4 + (8 + 18) + (8 + ssnd_body_len + ssnd_pad);
        let mut out = Vec::new();
        out.extend_from_slice(b"FORM");
        out.extend_from_slice(&form_size.to_be_bytes());
        out.extend_from_slice(b"AIFF");
        out.extend_from_slice(b"COMM");
        out.extend_from_slice(&18u32.to_be_bytes());
        out.extend_from_slice(&channels.to_be_bytes());
        out.extend_from_slice(&num_frames.to_be_bytes());
        out.extend_from_slice(&bits.to_be_bytes());
        out.extend_from_slice(&encode_ieee80_be_u32(sr));
        out.extend_from_slice(b"SSND");
        out.extend_from_slice(&ssnd_body_len.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(pcm);
        if ssnd_pad == 1 {
            out.push(0);
        }
        out
    }

    #[test]
    fn decodes_wav_16_24_32_and_f32() {
        // 16-bit stereo
        let mut d16 = Vec::new();
        for s in [16384i16, -16384i16, 0, -32768] {
            d16.extend_from_slice(&s.to_le_bytes());
        }
        let w16 = decode_audio_asset(&make_wav(1, 2, 48000, 16, &d16), None, false).unwrap();
        assert_eq!((w16.frames, w16.channels, w16.sample_rate), (2, 2, 48000));
        assert_eq!(w16.samples, vec![0.5, -0.5, 0.0, -1.0]);

        // 24-bit mono
        let mut d24 = Vec::new();
        for s in [4_194_304i32, -4_194_304i32] {
            let b = s.to_le_bytes();
            d24.extend_from_slice(&b[0..3]);
        }
        let w24 = decode_audio_asset(&make_wav(1, 1, 44100, 24, &d24), None, false).unwrap();
        assert_eq!((w24.frames, w24.channels, w24.sample_rate), (2, 1, 44100));
        assert_eq!(w24.samples, vec![0.5, -0.5]);

        // 32-bit PCM mono
        let mut d32 = Vec::new();
        for s in [1_073_741_824i32, -1_073_741_824i32] {
            d32.extend_from_slice(&s.to_le_bytes());
        }
        let w32 = decode_audio_asset(&make_wav(1, 1, 96000, 32, &d32), None, false).unwrap();
        assert_eq!(w32.samples, vec![0.5, -0.5]);

        // 32-bit IEEE float stereo + round-trip through encode_wav_f32
        let mut df32 = Vec::new();
        for s in [0.25f32, -0.75, 0.125, 0.9] {
            df32.extend_from_slice(&s.to_le_bytes());
        }
        let wf32 = decode_audio_asset(&make_wav(3, 2, 48000, 32, &df32), None, false).unwrap();
        assert_eq!(wf32.samples, vec![0.25, -0.75, 0.125, 0.9]);
        let staged = encode_wav_f32(&wf32);
        let rt = decode_audio_asset(&staged, None, false).unwrap();
        assert_eq!(rt, wf32);
    }

    #[test]
    fn decodes_aiff_16_24_32_be() {
        let mut d16 = Vec::new();
        for s in [16384i16, -16384, 0, -32768] {
            d16.extend_from_slice(&s.to_be_bytes());
        }
        let a16 = decode_audio_asset(&make_aiff(2, 2, 16, 48000, &d16), None, false).unwrap();
        assert_eq!((a16.frames, a16.channels, a16.sample_rate), (2, 2, 48000));
        assert_eq!(a16.samples, vec![0.5, -0.5, 0.0, -1.0]);

        let mut d24 = Vec::new();
        for s in [4_194_304i32, -4_194_304] {
            let b = s.to_be_bytes();
            d24.extend_from_slice(&b[1..4]);
        }
        let a24 = decode_audio_asset(&make_aiff(1, 2, 24, 44100, &d24), None, false).unwrap();
        assert_eq!((a24.frames, a24.channels, a24.sample_rate), (2, 1, 44100));
        assert_eq!(a24.samples, vec![0.5, -0.5]);

        let mut d32 = Vec::new();
        for s in [1_073_741_824i32, -1_073_741_824] {
            d32.extend_from_slice(&s.to_be_bytes());
        }
        let a32 = decode_audio_asset(&make_aiff(1, 2, 32, 96000, &d32), None, false).unwrap();
        assert_eq!((a32.frames, a32.channels, a32.sample_rate), (2, 1, 96000));
        assert_eq!(a32.samples, vec![0.5, -0.5]);
    }

    #[test]
    fn enforces_max_frames_and_truncate_and_rejects_corrupt() {
        let mut d16 = Vec::new();
        for s in [16384i16, -16384, 8192, -8192, 4096, -4096] {
            d16.extend_from_slice(&s.to_le_bytes());
        }
        let wav = make_wav(1, 2, 48000, 16, &d16);
        let err = decode_audio_asset(&wav, Some(2), false).unwrap_err();
        assert_eq!(err.code, "audio-asset-too-large");

        let trunc = decode_audio_asset(&wav, Some(2), true).unwrap();
        assert_eq!(trunc.frames, 2);
        assert_eq!(trunc.samples.len(), 4);
        assert_eq!(trunc.samples, vec![0.5, -0.5, 0.25, -0.25]);

        assert_eq!(
            decode_audio_asset(b"not audio at all", None, false)
                .unwrap_err()
                .code,
            "audio-asset-unsupported-format"
        );
        assert_eq!(
            decode_audio_asset(b"RIFF\x10\x00\x00\x00WAVEfmt ", None, false)
                .unwrap_err()
                .code,
            "audio-asset-corrupt"
        );
    }
}
