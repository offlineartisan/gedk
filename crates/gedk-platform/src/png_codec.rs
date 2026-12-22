use std::io;

use zune_png::zune_core::bit_depth::BitDepth;
use zune_png::zune_core::bytestream::ZCursor;
use zune_png::zune_core::colorspace::ColorSpace;
use zune_png::zune_core::options::{DecoderOptions, EncoderOptions};

use crate::error::{PlatformError, Result};

const MAX_PNG_DIMENSION: usize = 16_384;

/// Decodes a PNG byte slice into top-down, straight-alpha 8-bit RGBA pixels.
///
/// Palette, grayscale, transparency (`tRNS`), 1/2/4-bit, 16-bit, and Adam7-interlaced PNGs are
/// expanded/stripped to 8-bit RGBA. Dimensions larger than 16,384 px are rejected.
pub fn decode_png_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let options = DecoderOptions::default()
        .png_set_strip_to_8bit(true)
        .png_set_add_alpha_channel(true)
        .set_max_width(MAX_PNG_DIMENSION)
        .set_max_height(MAX_PNG_DIMENSION);
    let mut decoder = zune_png::PngDecoder::new_with_options(ZCursor::new(bytes), options);
    let raw = decoder.decode_raw().map_err(|err| {
        PlatformError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{err:?}"),
        ))
    })?;
    let (width_usize, height_usize) = decoder.dimensions().ok_or_else(|| {
        PlatformError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing PNG dimensions after decode",
        ))
    })?;
    if width_usize == 0 || height_usize == 0 {
        return Err(PlatformError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG dimensions must be non-zero",
        )));
    }
    let width = u32::try_from(width_usize).map_err(|_| {
        PlatformError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG width exceeds u32",
        ))
    })?;
    let height = u32::try_from(height_usize).map_err(|_| {
        PlatformError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG height exceeds u32",
        ))
    })?;
    let colorspace = decoder.colorspace().ok_or_else(|| {
        PlatformError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing PNG colorspace after decode",
        ))
    })?;
    let pixel_count = width_usize.checked_mul(height_usize).ok_or_else(|| {
        PlatformError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "PNG pixel count overflow",
        ))
    })?;
    let expected_raw = pixel_count
        .checked_mul(colorspace.num_components())
        .ok_or_else(|| {
            PlatformError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "PNG buffer size overflow",
            ))
        })?;
    if raw.len() != expected_raw {
        return Err(PlatformError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "PNG decoded length mismatch: got {}, expected {}",
                raw.len(),
                expected_raw
            ),
        )));
    }

    let rgba = match colorspace {
        ColorSpace::RGBA => raw,
        ColorSpace::RGB => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for p in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[p[0], p[1], p[2], 255]);
            }
            out
        }
        ColorSpace::LumaA => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for p in raw.as_chunks::<2>().0 {
                out.extend_from_slice(&[p[0], p[0], p[0], p[1]]);
            }
            out
        }
        ColorSpace::Luma => {
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &y in &raw {
                out.extend_from_slice(&[y, y, y, 255]);
            }
            out
        }
        other => {
            return Err(PlatformError::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported PNG colorspace: {other:?}"),
            )));
        }
    };

    Ok((width, height, rgba))
}

/// Encodes a top-down 8-bit RGBA buffer into a PNG byte vector.
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    if width == 0 || height == 0 {
        return Err(PlatformError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            "PNG dimensions must be non-zero",
        )));
    }
    let width_usize = width as usize;
    let height_usize = height as usize;
    let expected = width_usize
        .checked_mul(height_usize)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| {
            PlatformError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "PNG RGBA buffer size overflow",
            ))
        })?;
    if rgba.len() != expected {
        return Err(PlatformError::Io(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "PNG RGBA buffer length mismatch: got {}, expected {}",
                rgba.len(),
                expected
            ),
        )));
    }

    let options = EncoderOptions::new(width_usize, height_usize, ColorSpace::RGBA, BitDepth::Eight);
    let mut encoder = zune_png::PngEncoder::new(rgba, options);
    let mut encoded = Vec::new();
    encoder
        .encode(&mut encoded)
        .map_err(|err| PlatformError::Io(io::Error::other(format!("{err:?}"))))?;
    Ok(encoded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_rgba_png() {
        let pixels = vec![
            255, 0, 0, 255, // red
            0, 255, 0, 128, // half-alpha green
            0, 0, 255, 255, // blue
            10, 20, 30, 0, // transparent
        ];
        let encoded = encode_rgba_png(2, 2, &pixels).expect("encode 2x2 RGBA PNG");
        assert!(encoded.starts_with(b"\x89PNG\r\n\x1a\n"));
        let (w, h, decoded) = decode_png_rgba(&encoded).expect("decode 2x2 RGBA PNG");
        assert_eq!((w, h), (2, 2));
        assert_eq!(decoded, pixels);
    }

    #[test]
    fn decodes_luma_and_rgb_png_to_rgba() {
        let luma = vec![0u8, 64, 192, 255];
        let luma_opts = EncoderOptions::new(2, 2, ColorSpace::Luma, BitDepth::Eight);
        let mut luma_bytes = Vec::new();
        zune_png::PngEncoder::new(&luma, luma_opts)
            .encode(&mut luma_bytes)
            .expect("encode luma png");
        let (w, h, rgba) = decode_png_rgba(&luma_bytes).expect("decode luma png");
        assert_eq!((w, h), (2, 2));
        assert_eq!(
            rgba,
            vec![
                0, 0, 0, 255, 64, 64, 64, 255, 192, 192, 192, 255, 255, 255, 255, 255
            ]
        );

        let rgb = vec![12u8, 34, 56, 78, 90, 123];
        let rgb_opts = EncoderOptions::new(2, 1, ColorSpace::RGB, BitDepth::Eight);
        let mut rgb_bytes = Vec::new();
        zune_png::PngEncoder::new(&rgb, rgb_opts)
            .encode(&mut rgb_bytes)
            .expect("encode rgb png");
        let (w, h, rgba) = decode_png_rgba(&rgb_bytes).expect("decode rgb png");
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, vec![12, 34, 56, 255, 78, 90, 123, 255]);
    }

    #[test]
    fn rejects_invalid_inputs() {
        assert!(encode_rgba_png(0, 1, &[]).is_err());
        assert!(encode_rgba_png(2, 2, &[0u8; 4]).is_err());
        assert!(decode_png_rgba(b"not a png").is_err());
    }
}
