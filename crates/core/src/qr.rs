//! Encodes join addresses as crisp black-on-white QR code pixel buffers for the Machines page.

use qrcodegen::{QrCode, QrCodeEcc};

use crate::decode::Pixels;

/// Standard QR quiet zone on every side, in modules.
const QUIET_MODULES: usize = 4;
/// Target rendered size in pixels (scaled by an integer per module so edges stay sharp).
const TARGET_PX: usize = 240;

/// Encodes `text` into an RGBA QR code image with a white quiet zone, or `None` if `text` is
/// empty or exceeds QR code capacity.
#[must_use]
pub fn encode(text: &str) -> Option<Pixels> {
    if text.is_empty() {
        return None;
    }
    let qr = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
    let size = usize::try_from(qr.size()).ok()?;
    let total_modules = size.checked_add(QUIET_MODULES * 2)?;
    let scale = (TARGET_PX / total_modules).max(2);
    let dim = total_modules.checked_mul(scale)?;
    let dim_u32 = u32::try_from(dim).ok()?;
    let mut rgba = vec![255u8; dim.checked_mul(dim)?.checked_mul(4)?];

    for my in 0..size {
        let my_i32 = i32::try_from(my).ok()?;
        for mx in 0..size {
            let mx_i32 = i32::try_from(mx).ok()?;
            if !qr.get_module(mx_i32, my_i32) {
                continue;
            }
            let py0 = (my + QUIET_MODULES) * scale;
            let px0 = (mx + QUIET_MODULES) * scale;
            for dy in 0..scale {
                let row_start = (py0 + dy) * dim + px0;
                for dx in 0..scale {
                    let offset = (row_start + dx) * 4;
                    if let Some(pixel) = rgba.get_mut(offset..offset + 4) {
                        pixel.copy_from_slice(&[0, 0, 0, 255]);
                    }
                }
            }
        }
    }

    Some(Pixels {
        width_px: dim_u32,
        height_px: dim_u32,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_join_addresses_with_white_quiet_zone() {
        assert!(encode("").is_none());
        let url = "https://kibou:7878/#join=dff1d5cf1a975557897bcaf257a3a84a&fingerprint=121de57069748d4b280c7f465fb330e5a52eedcdf667e97ec18d608505593b1d";
        let pixels = encode(url).expect("join url encodes");
        assert_eq!(pixels.width_px, pixels.height_px);
        assert!(pixels.width_px >= 160);
        assert_eq!(
            pixels.rgba.len(),
            usize::try_from(pixels.width_px * pixels.height_px * 4).expect("size fits")
        );
        // Top-left corner is in the quiet zone (opaque white).
        assert_eq!(pixels.rgba.get(0..4), Some([255, 255, 255, 255].as_slice()));
        // Contains black modules.
        assert!(pixels.rgba.as_chunks::<4>().0.contains(&[0, 0, 0, 255]));
    }
}
