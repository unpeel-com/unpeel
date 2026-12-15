//! Compact Browser Live frames for viewers on a slow path (Link/Relay).
//!
//! The engine encodes one stream per browser at the viewport's size and a
//! fixed JPEG quality, so the Host re-encodes for relay viewers: downscale to
//! fit `MAX_DIM` and re-encode at `QUALITY`. Each frame is compacted once and
//! shared by every compact viewer. The response keeps reporting the page's
//! own `width`/`height`, so Controllers keep mapping input in page space and
//! simply draw the smaller image scaled up.

use base64::Engine as _;

/// Longest edge of a compact frame, in pixels.
pub(super) const MAX_DIM: usize = 960;
/// JPEG quality of a compact frame.
pub(super) const QUALITY: u8 = 55;
/// A compact frame must stay well inside the Relay's 512 KiB sealed frame
/// with JSON and base64 overhead; above this it is re-encoded smaller.
pub(super) const MAX_BASE64_BYTES: usize = 300 * 1024;

/// Compact a base64 JPEG. `None` if it cannot be decoded or encoded; the
/// caller then falls back to the original frame, which was validated
/// (`validate_jpeg`) when it arrived.
pub(super) fn compact_base64(jpeg_base64: &str) -> Option<String> {
    let engine = base64::engine::general_purpose::STANDARD;
    let jpeg = engine.decode(jpeg_base64).ok()?;
    let (rgb, width, height) = decode_rgb(&jpeg)?;
    let mut max_dim = MAX_DIM;
    let mut quality = QUALITY;
    loop {
        let (scaled, w, h) = downscale(&rgb, width, height, max_dim);
        let encoded = encode_rgb(&scaled, w, h, quality)?;
        let out = engine.encode(encoded);
        if out.len() <= MAX_BASE64_BYTES || max_dim <= 320 {
            return Some(out);
        }
        max_dim = max_dim * 3 / 4;
        quality = quality.saturating_sub(10).max(30);
    }
}

/// Largest frame edge the Host accepts, in pixels.
pub(super) const MAX_EDGE: usize = 8_192;
/// Largest frame area the Host accepts, in pixels.
pub(super) const MAX_PIXELS: usize = 16_000_000;
/// Ceiling on the decoder's output buffer (RGB of `MAX_PIXELS` is ~48 MB).
const MAX_DECODE_BUFFER: usize = 64 * 1024 * 1024;

fn dimensions_ok(width: usize, height: usize) -> bool {
    width > 0
        && height > 0
        && width <= MAX_EDGE
        && height <= MAX_EDGE
        && width.saturating_mul(height) <= MAX_PIXELS
}

/// Header-only check of an engine frame before any viewer sees it: JPEG
/// magic, a parseable header, and bounded dimensions. Never decodes pixels.
/// Returns the image's (width, height).
pub(super) fn validate_jpeg(jpeg: &[u8]) -> Option<(usize, usize)> {
    if jpeg.len() < 4 || jpeg[..3] != [0xFF, 0xD8, 0xFF] {
        return None;
    }
    let mut decoder = jpeg_decoder::Decoder::new(jpeg);
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    let (width, height) = (usize::from(info.width), usize::from(info.height));
    dimensions_ok(width, height).then_some((width, height))
}

fn decode_rgb(jpeg: &[u8]) -> Option<(Vec<u8>, usize, usize)> {
    // Read the header first: a small file may declare an enormous image,
    // and decoding that would abort the whole worker on allocation.
    let (width, height) = validate_jpeg(jpeg)?;
    let mut decoder = jpeg_decoder::Decoder::new(jpeg);
    decoder.set_max_decoding_buffer_size(MAX_DECODE_BUFFER);
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    if (usize::from(info.width), usize::from(info.height)) != (width, height) {
        return None;
    }
    let pixels = decoder.decode().ok()?;
    let rgb = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => pixels,
        jpeg_decoder::PixelFormat::L8 => pixels.iter().flat_map(|&v| [v, v, v]).collect(),
        _ => return None,
    };
    (rgb.len() >= width * height * 3).then_some((rgb, width, height))
}

/// Box-filter downscale so the longest edge fits `max_dim`. Returns the
/// input unchanged (copied) when it already fits.
fn downscale(rgb: &[u8], width: usize, height: usize, max_dim: usize) -> (Vec<u8>, usize, usize) {
    let longest = width.max(height);
    if longest <= max_dim {
        return (rgb[..width * height * 3].to_vec(), width, height);
    }
    let out_w = (width * max_dim / longest).max(1);
    let out_h = (height * max_dim / longest).max(1);
    let mut out = vec![0u8; out_w * out_h * 3];
    for oy in 0..out_h {
        let y0 = oy * height / out_h;
        let y1 = ((oy + 1) * height / out_h).max(y0 + 1).min(height);
        for ox in 0..out_w {
            let x0 = ox * width / out_w;
            let x1 = ((ox + 1) * width / out_w).max(x0 + 1).min(width);
            let mut sum = [0u32; 3];
            for y in y0..y1 {
                let row = y * width;
                for x in x0..x1 {
                    let i = (row + x) * 3;
                    sum[0] += u32::from(rgb[i]);
                    sum[1] += u32::from(rgb[i + 1]);
                    sum[2] += u32::from(rgb[i + 2]);
                }
            }
            let count = ((y1 - y0) * (x1 - x0)) as u32;
            let o = (oy * out_w + ox) * 3;
            for c in 0..3 {
                out[o + c] = (sum[c] / count) as u8;
            }
        }
    }
    (out, out_w, out_h)
}

fn encode_rgb(rgb: &[u8], width: usize, height: usize, quality: u8) -> Option<Vec<u8>> {
    let w = u16::try_from(width).ok()?;
    let h = u16::try_from(height).ok()?;
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, quality)
        .encode(rgb, w, h, jpeg_encoder::ColorType::Rgb)
        .ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_jpeg(width: usize, height: usize) -> String {
        let mut rgb = vec![0u8; width * height * 3];
        for y in 0..height {
            for x in 0..width {
                let i = (y * width + x) * 3;
                rgb[i] = (x * 255 / width) as u8;
                rgb[i + 1] = (y * 255 / height) as u8;
                rgb[i + 2] = ((x ^ y) & 0xff) as u8;
            }
        }
        let jpeg = encode_rgb(&rgb, width, height, 90).expect("encode");
        base64::engine::general_purpose::STANDARD.encode(jpeg)
    }

    #[test]
    fn compacts_a_large_frame_to_fit_the_limits() {
        let original = sample_jpeg(1920, 1080);
        let compact = compact_base64(&original).expect("compact");
        assert!(
            compact.len() < original.len(),
            "{} !< {}",
            compact.len(),
            original.len()
        );
        assert!(compact.len() <= MAX_BASE64_BYTES);
        let jpeg = base64::engine::general_purpose::STANDARD
            .decode(&compact)
            .unwrap();
        let (_, w, h) = decode_rgb(&jpeg).expect("decodes");
        assert_eq!((w, h), (MAX_DIM, MAX_DIM * 1080 / 1920));
    }

    #[test]
    fn a_small_frame_keeps_its_size() {
        let compact = compact_base64(&sample_jpeg(400, 300)).expect("compact");
        let jpeg = base64::engine::general_purpose::STANDARD
            .decode(&compact)
            .unwrap();
        let (_, w, h) = decode_rgb(&jpeg).expect("decodes");
        assert_eq!((w, h), (400, 300));
    }

    /// A minimal baseline JPEG header (SOI, DQT, SOF0, DHT, SOS) that
    /// declares `width`x`height` but carries almost no scan data.
    fn header_only_jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        // DQT: one 8-bit table, all ones.
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, 0x00]);
        out.extend_from_slice(&[1u8; 64]);
        // SOF0: 8-bit, one component.
        out.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        out.extend_from_slice(&height.to_be_bytes());
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
        // DHT: DC table 0 with one 1-bit code.
        out.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x00, 0x01]);
        out.extend_from_slice(&[0u8; 15]);
        out.push(0x00);
        // DHT: AC table 0 with one 1-bit code (EOB).
        out.extend_from_slice(&[0xFF, 0xC4, 0x00, 0x14, 0x10, 0x01]);
        out.extend_from_slice(&[0u8; 15]);
        out.push(0x00);
        // SOS, then a little scan data and EOI.
        out.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00]);
        out.extend_from_slice(&[0x00; 16]);
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }

    #[test]
    fn a_decode_bomb_is_rejected_from_its_header() {
        let bomb = header_only_jpeg(65_535, 65_535);
        assert!(bomb.len() < 1024);
        assert_eq!(validate_jpeg(&bomb), None);
        assert!(decode_rgb(&bomb).is_none());
        let encoded = base64::engine::general_purpose::STANDARD.encode(&bomb);
        assert!(compact_base64(&encoded).is_none());
        // One edge over the cap, or the area over the cap, is refused too.
        assert_eq!(validate_jpeg(&header_only_jpeg(8_193, 16)), None);
        assert_eq!(validate_jpeg(&header_only_jpeg(8_000, 2_100)), None);
        assert_eq!(
            validate_jpeg(&header_only_jpeg(4_000, 4_000)),
            Some((4_000, 4_000))
        );
    }

    #[test]
    fn validation_requires_jpeg_magic() {
        let jpeg = base64::engine::general_purpose::STANDARD
            .decode(sample_jpeg(64, 48))
            .unwrap();
        assert_eq!(validate_jpeg(&jpeg), Some((64, 48)));
        assert_eq!(validate_jpeg(b"\x89PNG\r\n\x1a\n...."), None);
        assert_eq!(validate_jpeg(&[0xFF, 0xD8]), None);
        assert_eq!(validate_jpeg(&jpeg[..20]), None);
    }

    #[test]
    fn garbage_is_rejected_not_panicked_on() {
        assert!(compact_base64("not base64!").is_none());
        assert!(compact_base64("aGVsbG8=").is_none());
    }
}
