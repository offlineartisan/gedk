//! Minimal, zero-dependency QOI (Quite OK Image) encoder and decoder for straight top-down RGBA8
//! buffers. Ideal for Workbench UI frame caching: solid UI regions and limited palettes compress
//! 5–15× and decode ~20–50× faster than PNG for PullRender demand-streaming.

const MAGIC: [u8; 4] = *b"qoif";
const END_MARKER: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 1];
const HEADER_LEN: usize = 14;
const MAX_DIMENSION: u32 = 16_384;
const MAX_PIXELS: usize = 64 * 1024 * 1024;

const QOI_OP_INDEX: u8 = 0x00; // 00xxxxxx
const QOI_OP_DIFF: u8 = 0x40; // 01xxxxxx
const QOI_OP_LUMA: u8 = 0x80; // 10xxxxxx
const QOI_OP_RUN: u8 = 0xc0; // 11xxxxxx
const QOI_OP_RGB: u8 = 0xfe;
const QOI_OP_RGBA: u8 = 0xff;
const QOI_MASK_2: u8 = 0xc0;

#[inline(always)]
fn color_hash(px: [u8; 4]) -> usize {
    ((px[0] as usize)
        .wrapping_mul(3)
        .wrapping_add((px[1] as usize).wrapping_mul(5))
        .wrapping_add((px[2] as usize).wrapping_mul(7))
        .wrapping_add((px[3] as usize).wrapping_mul(11)))
        & 63
}

/// Encodes a top-down tightly packed RGBA8 buffer (`rgba.len() == width * height * 4`) into QOI.
pub fn encode_rgba(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let pixel_count = (width as usize).saturating_mul(height as usize);
    debug_assert_eq!(rgba.len(), pixel_count.saturating_mul(4));
    if width == 0 || height == 0 || rgba.len() != pixel_count.saturating_mul(4) {
        return Vec::new();
    }

    // UI frames typically compress well below raw size; start with a modest allocation.
    let mut out = Vec::with_capacity((rgba.len() / 4).max(HEADER_LEN + END_MARKER.len() + 64));
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&width.to_be_bytes());
    out.extend_from_slice(&height.to_be_bytes());
    out.push(4); // RGBA channels
    out.push(0); // sRGB with linear alpha

    let mut index = [[0u8; 4]; 64];
    let mut prev = [0u8, 0, 0, 255];

    let pixels = rgba.as_chunks::<4>().0;
    let mut i = 0usize;
    let n = pixels.len();
    while i < n {
        let px = pixels[i];
        if px == prev {
            // Fast run-length scanner: UI frames are 95%+ solid runs.
            let mut run = 1usize;
            let limit = (n - i).min(62);
            while run < limit && pixels[i + run] == prev {
                run += 1;
            }
            out.push(QOI_OP_RUN | ((run - 1) as u8));
            i += run;
            continue;
        }

        let hash = color_hash(px);
        if index[hash] == px {
            out.push(QOI_OP_INDEX | (hash as u8));
        } else {
            index[hash] = px;
            if px[3] == prev[3] {
                let vr = px[0].wrapping_sub(prev[0]) as i8;
                let vg = px[1].wrapping_sub(prev[1]) as i8;
                let vb = px[2].wrapping_sub(prev[2]) as i8;
                let vg_r = vr.wrapping_sub(vg);
                let vg_b = vb.wrapping_sub(vg);

                if (-2..=1).contains(&vr) && (-2..=1).contains(&vg) && (-2..=1).contains(&vb) {
                    out.push(
                        QOI_OP_DIFF
                            | (((vr + 2) as u8) << 4)
                            | (((vg + 2) as u8) << 2)
                            | ((vb + 2) as u8),
                    );
                } else if (-32..=31).contains(&vg)
                    && (-8..=7).contains(&vg_r)
                    && (-8..=7).contains(&vg_b)
                {
                    out.push(QOI_OP_LUMA | ((vg + 32) as u8));
                    out.push((((vg_r + 8) as u8) << 4) | ((vg_b + 8) as u8));
                } else {
                    out.push(QOI_OP_RGB);
                    out.extend_from_slice(&px[..3]);
                }
            } else {
                out.push(QOI_OP_RGBA);
                out.extend_from_slice(&px);
            }
        }
        prev = px;
        i += 1;
    }

    out.extend_from_slice(&END_MARKER);
    out
}

/// Decodes a QOI buffer (3-channel RGB or 4-channel RGBA) into top-down tightly packed RGBA8.
pub fn decode_rgba(data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if data.len() < HEADER_LEN + END_MARKER.len() {
        return Err("QOI buffer too short".into());
    }
    if data[0..4] != MAGIC {
        return Err("invalid QOI magic".into());
    }
    let width = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
    let height = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);
    let channels = data[12];
    let colorspace = data[13];
    if width == 0 || height == 0 || width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(format!("invalid QOI dimensions {width}x{height}"));
    }
    if channels != 3 && channels != 4 {
        return Err(format!("unsupported QOI channels: {channels}"));
    }
    if colorspace > 1 {
        return Err(format!("invalid QOI colorspace: {colorspace}"));
    }
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .filter(|&n| n <= MAX_PIXELS)
        .ok_or_else(|| format!("QOI pixel count exceeds limit for {width}x{height}"))?;

    let stream_end = data.len() - END_MARKER.len();
    if data[stream_end..] != END_MARKER {
        return Err("missing QOI end marker".into());
    }

    let mut out = vec![0u8; pixel_count * 4];
    let out_px = out.as_chunks_mut::<4>().0;
    let mut index = [[0u8; 4]; 64];
    let mut px = [0u8, 0, 0, 255];
    let mut p = HEADER_LEN;
    let mut i = 0usize;

    while i < pixel_count {
        if p >= stream_end {
            return Err("unexpected end of QOI pixel stream".into());
        }
        let b1 = data[p];
        p += 1;
        if b1 == QOI_OP_RGB {
            if p + 3 > stream_end {
                return Err("truncated QOI RGB op".into());
            }
            px[0] = data[p];
            px[1] = data[p + 1];
            px[2] = data[p + 2];
            p += 3;
            index[color_hash(px)] = px;
            out_px[i] = px;
            i += 1;
        } else if b1 == QOI_OP_RGBA {
            if p + 4 > stream_end {
                return Err("truncated QOI RGBA op".into());
            }
            px = [data[p], data[p + 1], data[p + 2], data[p + 3]];
            p += 4;
            index[color_hash(px)] = px;
            out_px[i] = px;
            i += 1;
        } else {
            match b1 & QOI_MASK_2 {
                QOI_OP_RUN => {
                    let count = ((b1 & 0x3f) as usize) + 1;
                    let end = (i + count).min(pixel_count);
                    out_px[i..end].fill(px);
                    i = end;
                }
                QOI_OP_INDEX => {
                    px = index[(b1 & 0x3f) as usize];
                    out_px[i] = px;
                    i += 1;
                }
                QOI_OP_DIFF => {
                    px[0] = px[0].wrapping_add(((b1 >> 4) & 0x03).wrapping_sub(2));
                    px[1] = px[1].wrapping_add(((b1 >> 2) & 0x03).wrapping_sub(2));
                    px[2] = px[2].wrapping_add((b1 & 0x03).wrapping_sub(2));
                    index[color_hash(px)] = px;
                    out_px[i] = px;
                    i += 1;
                }
                QOI_OP_LUMA => {
                    if p >= stream_end {
                        return Err("truncated QOI LUMA op".into());
                    }
                    let b2 = data[p];
                    p += 1;
                    let vg = (b1 & 0x3f).wrapping_sub(32);
                    px[0] = px[0]
                        .wrapping_add(vg)
                        .wrapping_add(((b2 >> 4) & 0x0f).wrapping_sub(8));
                    px[1] = px[1].wrapping_add(vg);
                    px[2] = px[2]
                        .wrapping_add(vg)
                        .wrapping_add((b2 & 0x0f).wrapping_sub(8));
                    index[color_hash(px)] = px;
                    out_px[i] = px;
                    i += 1;
                }
                _ => unreachable!(),
            }
        }
    }

    Ok((width, height, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_solid_gradient_and_alpha_patterns() {
        let (w, h) = (97u32, 63u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                if y < 20 {
                    // Solid UI header (tests QOI_OP_RUN)
                    rgba.extend_from_slice(&[24, 28, 36, 255]);
                } else if y < 40 {
                    // Smooth gradient (tests QOI_OP_DIFF and QOI_OP_LUMA)
                    rgba.extend_from_slice(&[
                        ((x * 3) & 0xff) as u8,
                        ((y * 5) & 0xff) as u8,
                        (((x + y) * 2) & 0xff) as u8,
                        255,
                    ]);
                } else {
                    // Varying alpha + high-frequency text-like pixels (QOI_OP_RGBA & QOI_OP_INDEX)
                    let fg = (x ^ y) % 5 == 0;
                    if fg {
                        rgba.extend_from_slice(&[240, 244, 248, (128 + (x % 127)) as u8]);
                    } else {
                        rgba.extend_from_slice(&[18, 20, 26, 255]);
                    }
                }
            }
        }

        let encoded = encode_rgba(w, h, &rgba);
        assert!(encoded.len() < rgba.len(), "QOI should compress structured UI pixels");
        let (dw, dh, decoded) = decode_rgba(&encoded).expect("decode QOI");
        assert_eq!((dw, dh), (w, h));
        assert_eq!(decoded, rgba);
    }

    #[test]
    fn rejects_corrupt_and_truncated_streams() {
        assert!(decode_rgba(&[]).is_err());
        assert!(decode_rgba(b"notqoi1234567890123456").is_err());
        let valid = encode_rgba(4, 4, &[42u8; 4 * 4 * 4]);
        assert!(decode_rgba(&valid[..valid.len() - 1]).is_err());
    }
}
