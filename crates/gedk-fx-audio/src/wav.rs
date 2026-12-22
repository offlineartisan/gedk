use std::fs;
use std::path::Path;

use crate::error::AudioError;

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// Pre-decoded stereo WAV audio clip stored as planar `f32` channels for lock-free looping.
#[derive(Debug, Clone)]
pub struct WavClip {
    pub sample_rate: u32,
    pub source_channels: usize,
    left: Vec<f32>,
    right: Vec<f32>,
}

impl WavClip {
    /// Loads and decodes a WAV file from disk off the audio thread.
    pub fn load_file(path: &Path) -> Result<Self, AudioError> {
        let bytes = fs::read(path).map_err(|e| {
            AudioError::InvalidWav(format!("failed to read {}: {e}", path.display()))
        })?;
        Self::decode_bytes(&bytes)
    }

    /// Decodes a RIFF/WAVE payload supporting PCM 8/16/24/32-bit and IEEE float 32/64-bit.
    pub fn decode_bytes(bytes: &[u8]) -> Result<Self, AudioError> {
        if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            return Err(AudioError::InvalidWav("missing RIFF/WAVE header".into()));
        }

        let mut fmt: Option<(u16, u16, u32, u16)> = None;
        let mut data_slice: Option<&[u8]> = None;

        let mut pos = 12usize;
        while pos + 8 <= bytes.len() {
            let chunk_id = &bytes[pos..pos + 4];
            let chunk_len = u32::from_le_bytes(
                bytes[pos + 4..pos + 8]
                    .try_into()
                    .map_err(|_| AudioError::InvalidWav("truncated chunk header".into()))?,
            ) as usize;
            let body_start = pos + 8;
            let body_end = body_start.saturating_add(chunk_len).min(bytes.len());
            let body = &bytes[body_start..body_end];

            if chunk_id == b"fmt " {
                if body.len() < 16 {
                    return Err(AudioError::InvalidWav("truncated fmt chunk".into()));
                }
                let mut format_tag = u16::from_le_bytes([body[0], body[1]]);
                let channels = u16::from_le_bytes([body[2], body[3]]);
                let sample_rate = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
                let bits_per_sample = u16::from_le_bytes([body[14], body[15]]);

                if format_tag == WAVE_FORMAT_EXTENSIBLE {
                    if body.len() < 40 {
                        return Err(AudioError::InvalidWav(
                            "truncated WAVE_FORMAT_EXTENSIBLE chunk".into(),
                        ));
                    }
                    format_tag = u16::from_le_bytes([body[24], body[25]]);
                }
                fmt = Some((format_tag, channels, sample_rate, bits_per_sample));
            } else if chunk_id == b"data" {
                data_slice = Some(body);
            }

            // RIFF chunks are word-aligned (padded by 1 byte when odd length).
            let padded = chunk_len.saturating_add(chunk_len & 1);
            pos = body_start.saturating_add(padded);
            if pos <= body_start && chunk_len > 0 {
                break;
            }
        }

        let (format_tag, channels, sample_rate, bits_per_sample) =
            fmt.ok_or_else(|| AudioError::InvalidWav("missing fmt chunk".into()))?;
        let data = data_slice.ok_or_else(|| AudioError::InvalidWav("missing data chunk".into()))?;

        if channels == 0 || sample_rate == 0 {
            return Err(AudioError::InvalidWav(
                "WAV header reports zero channels or sample rate".into(),
            ));
        }

        let bytes_per_sample = usize::from(bits_per_sample) / 8;
        if bytes_per_sample == 0 || !bits_per_sample.is_multiple_of(8) {
            return Err(AudioError::InvalidWav(format!(
                "unsupported bit depth {bits_per_sample}"
            )));
        }
        let ch_count = usize::from(channels);
        let frame_stride = ch_count * bytes_per_sample;
        let frame_count = data.len() / frame_stride;
        if frame_count == 0 {
            return Err(AudioError::InvalidWav(
                "WAV data chunk contains no frames".into(),
            ));
        }

        let mut left = Vec::with_capacity(frame_count);
        let mut right = Vec::with_capacity(frame_count);

        for frame_idx in 0..frame_count {
            let base = frame_idx * frame_stride;
            let l = decode_sample(
                format_tag,
                bits_per_sample,
                &data[base..base + bytes_per_sample],
            )?;
            let r = if ch_count > 1 {
                let off = base + bytes_per_sample;
                decode_sample(
                    format_tag,
                    bits_per_sample,
                    &data[off..off + bytes_per_sample],
                )?
            } else {
                l
            };
            left.push(l);
            right.push(r);
        }

        Ok(Self {
            sample_rate,
            source_channels: ch_count,
            left,
            right,
        })
    }

    pub fn frames(&self) -> usize {
        self.left.len()
    }

    pub fn is_empty(&self) -> bool {
        self.left.is_empty()
    }

    pub fn sample(&self, channel: usize, frame: usize) -> f32 {
        let buf = if channel == 0 {
            &self.left
        } else {
            &self.right
        };
        buf.get(frame).copied().unwrap_or(0.0)
    }

    pub fn left(&self) -> &[f32] {
        &self.left
    }

    pub fn right(&self) -> &[f32] {
        &self.right
    }

    /// Resamples the clip to `target_sample_rate` off the audio thread using linear interpolation.
    pub fn resample_to(&self, target_sample_rate: f64) -> Self {
        let target_sr = target_sample_rate.round().max(1.0) as u32;
        if self.sample_rate == target_sr || self.left.is_empty() {
            return self.clone();
        }
        let ratio = f64::from(self.sample_rate) / target_sample_rate.max(1.0);
        let out_frames = ((self.left.len() as f64) / ratio).round().max(1.0) as usize;
        let mut left = Vec::with_capacity(out_frames);
        let mut right = Vec::with_capacity(out_frames);
        let last = self.left.len() - 1;

        for i in 0..out_frames {
            let pos = (i as f64) * ratio;
            let idx = (pos.floor() as usize).min(last);
            let next = (idx + 1).min(last);
            let frac = (pos - idx as f64) as f32;
            left.push(self.left[idx] + (self.left[next] - self.left[idx]) * frac);
            right.push(self.right[idx] + (self.right[next] - self.right[idx]) * frac);
        }

        Self {
            sample_rate: target_sr,
            source_channels: self.source_channels,
            left,
            right,
        }
    }
}

fn decode_sample(format_tag: u16, bits_per_sample: u16, raw: &[u8]) -> Result<f32, AudioError> {
    match (format_tag, bits_per_sample) {
        (WAVE_FORMAT_PCM, 8) => Ok((f32::from(raw[0]) - 128.0) / 128.0),
        (WAVE_FORMAT_PCM, 16) => {
            let s = i16::from_le_bytes([raw[0], raw[1]]);
            Ok(f32::from(s) / 32768.0)
        }
        (WAVE_FORMAT_PCM, 24) => {
            let sign = if raw[2] & 0x80 != 0 { 0xFF } else { 0x00 };
            let s = i32::from_le_bytes([raw[0], raw[1], raw[2], sign]);
            Ok((s as f32) / 8_388_608.0)
        }
        (WAVE_FORMAT_PCM, 32) => {
            let s = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            Ok((s as f64 / 2_147_483_648.0) as f32)
        }
        (WAVE_FORMAT_IEEE_FLOAT, 32) => Ok(f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]])),
        (WAVE_FORMAT_IEEE_FLOAT, 64) => {
            let v = f64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]);
            Ok(v as f32)
        }
        _ => Err(AudioError::InvalidWav(format!(
            "unsupported WAV format tag {format_tag} with {bits_per_sample}-bit samples"
        ))),
    }
}
