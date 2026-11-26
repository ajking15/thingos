//! QR codes for the onboarding screen (setup page URL).

use qrcodegen::{QrCode, QrCodeEcc};
use slint::{Rgb8Pixel, SharedPixelBuffer};

/// Light modules around the symbol; scanners need at least 4.
const QUIET_ZONE: i32 = 4;

/// Module matrix (row-major, `true` = dark) including the quiet zone, and its side length.
pub fn matrix(text: &str) -> Option<(usize, Vec<bool>)> {
    let qr = QrCode::encode_text(text, QrCodeEcc::Medium).ok()?;
    let n = qr.size() + 2 * QUIET_ZONE;
    let mut cells = Vec::with_capacity((n * n) as usize);
    for y in 0..n {
        for x in 0..n {
            cells.push(qr.get_module(x - QUIET_ZONE, y - QUIET_ZONE));
        }
    }
    Some((n as usize, cells))
}

/// Black-on-white image with each module `scale` pixels wide (crisp when shown at that size).
pub fn image(text: &str, scale: u32) -> Option<slint::Image> {
    let (n, cells) = matrix(text)?;
    let side = n as u32 * scale;
    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(side, side);
    let px = buf.make_mut_slice();
    for y in 0..side {
        for x in 0..side {
            let dark = cells[(y / scale) as usize * n + (x / scale) as usize];
            let v = if dark { 0 } else { 255 };
            px[(y * side + x) as usize] = Rgb8Pixel { r: v, g: v, b: v };
        }
    }
    Some(slint::Image::from_rgb8(buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_url_encodes_with_quiet_zone_and_finders() {
        let url = "http://172.20.10.2:8891/setup?code=ABC234";
        let (n, cells) = matrix(url).unwrap();
        let q = QUIET_ZONE as usize;
        let at = |x: usize, y: usize| cells[y * n + x];
        // Quiet zone is light on every edge.
        assert!((0..n).all(|i| !at(i, 0) && !at(0, i) && !at(i, n - 1) && !at(n - 1, i)));
        // Finder patterns: dark 7x7 ring corners at top-left, top-right, bottom-left.
        let size = n - 2 * q;
        for (fx, fy) in [(q, q), (q + size - 7, q), (q, q + size - 7)] {
            assert!(at(fx, fy) && at(fx + 6, fy) && at(fx, fy + 6) && at(fx + 6, fy + 6));
            assert!(!at(fx + 1, fy + 1), "finder ring has a light inner border");
            assert!(at(fx + 3, fy + 3), "finder centre is dark");
        }
    }

    #[test]
    fn image_is_scaled_square() {
        let img = image("http://thingos.local:8891/setup?code=ABC234", 5).unwrap();
        let size = img.size();
        assert_eq!(size.width, size.height);
        assert_eq!(size.width % 5, 0);
    }
}
