//! Home screen wallpapers and the frosted copy used for the glass look.
//!
//! Built-in wallpapers are rendered procedurally (ports of the prototype's four CSS
//! gradient scenes), so the image ships no artwork files and nothing needs licensing.
//! Users can add JPEG/PNG photos to a wallpaper directory.
//!
//! "Glass" without live blur: for the current wallpaper we make one small, heavily blurred
//! copy (quarter resolution). Cards, the dock and panels draw their slice of that copy
//! behind a tint (see `GlassFill` in `ui/main.slint`), which is far cheaper on the Mali-G31
//! than a real backdrop blur.

use std::path::{Path, PathBuf};

use slint::{Rgb8Pixel, Rgba8Pixel, SharedPixelBuffer};

pub const SCREEN_W: u32 = 800;
pub const SCREEN_H: u32 = 480;
/// Frosted copy resolution (scaled up 4x by the GPU when drawn).
pub const BLUR_W: u32 = 200;
pub const BLUR_H: u32 = 120;

/// A radial colour blob: centre and fade-out radius as fractions, like CSS
/// `radial-gradient(circle at X Y, color 0%, transparent R%)` (R of the farthest corner).
#[derive(Clone, Copy)]
struct Blob {
    cx: f32,
    cy: f32,
    fade: f32,
    rgb: u32,
}

#[derive(Clone, Copy)]
struct Scene {
    name: &'static str,
    /// CSS linear-gradient angle in degrees (0 = towards the top, 90 = towards the right).
    angle: f32,
    /// (position 0..1, colour)
    stops: [(f32, u32); 3],
    /// Drawn bottom to top: the last blob is on top (CSS lists the top layer first).
    blobs: [Blob; 2],
}

const SCENES: [Scene; 4] = [
    Scene {
        name: "Big Sur Dusk",
        angle: 135.0,
        stops: [(0.0, 0x0b132b), (0.48, 0x1c2541), (1.0, 0x3a506b)],
        blobs: [
            Blob { cx: 0.80, cy: 0.75, fade: 0.55, rgb: 0x0e7490 },
            Blob { cx: 0.20, cy: 0.20, fade: 0.55, rgb: 0x1e3a8a },
        ],
    },
    Scene {
        name: "Sonoma Horizon",
        angle: 155.0,
        stops: [(0.0, 0x17153b), (0.52, 0x2e236c), (1.0, 0x433d8b)],
        blobs: [
            Blob { cx: 0.25, cy: 0.80, fade: 0.58, rgb: 0x1e40af },
            Blob { cx: 0.75, cy: 0.25, fade: 0.50, rgb: 0xc2410c },
        ],
    },
    Scene {
        name: "Aurora Borealis",
        angle: 140.0,
        stops: [(0.0, 0x041c2c), (0.55, 0x06283d), (1.0, 0x132043)],
        blobs: [
            Blob { cx: 0.75, cy: 0.65, fade: 0.55, rgb: 0x4f46e5 },
            Blob { cx: 0.30, cy: 0.30, fade: 0.50, rgb: 0x059669 },
        ],
    },
    Scene {
        name: "Mojave Midnight",
        angle: 145.0,
        stops: [(0.0, 0x0f172a), (0.55, 0x1e1b4b), (1.0, 0x31103f)],
        blobs: [
            Blob { cx: 0.20, cy: 0.78, fade: 0.55, rgb: 0xbe185d },
            Blob { cx: 0.65, cy: 0.22, fade: 0.52, rgb: 0x7c3aed },
        ],
    },
];

/// Something the user can pick as a wallpaper.
#[derive(Debug, Clone, PartialEq)]
pub enum Wallpaper {
    Builtin(usize),
    File(PathBuf),
}

impl Wallpaper {
    /// Stable identifier for persisting the choice: `builtin:<name>` or the photo's path.
    pub fn key(&self) -> String {
        match self {
            Wallpaper::Builtin(i) => format!("builtin:{}", SCENES[*i % SCENES.len()].name),
            Wallpaper::File(p) => p.display().to_string(),
        }
    }

    pub fn name(&self) -> String {
        match self {
            Wallpaper::Builtin(i) => SCENES[*i % SCENES.len()].name.to_string(),
            Wallpaper::File(p) => p
                .file_stem()
                .map(|s| s.to_string_lossy().replace(['-', '_'], " "))
                .unwrap_or_else(|| "Photo".into()),
        }
    }
}

/// Built-ins first, then JPEG/PNG files from `dir` (sorted by name).
pub fn discover(dir: Option<&Path>) -> Vec<Wallpaper> {
    let mut list: Vec<Wallpaper> = (0..SCENES.len()).map(Wallpaper::Builtin).collect();
    if let Some(entries) = dir.and_then(|d| std::fs::read_dir(d).ok()) {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png"))
            })
            .collect();
        files.sort();
        list.extend(files.into_iter().map(Wallpaper::File));
    }
    list
}

/// Full-screen image plus its frosted copy, ready for the UI.
pub struct Loaded {
    pub image: slint::Image,
    pub frosted: slint::Image,
}

/// Renders or loads `wp`. Returns `None` if a photo cannot be decoded.
pub fn load(wp: &Wallpaper) -> Option<Loaded> {
    match wp {
        Wallpaper::Builtin(i) => {
            let pixels = render_scene(&SCENES[*i % SCENES.len()], SCREEN_W, SCREEN_H);
            let frosted = frost(&pixels);
            Some(Loaded {
                image: slint::Image::from_rgba8(pixels),
                frosted: slint::Image::from_rgb8(frosted),
            })
        }
        Wallpaper::File(path) => {
            let image = slint::Image::load_from_path(path).ok()?;
            let pixels = image.to_rgba8()?;
            Some(Loaded {
                frosted: slint::Image::from_rgb8(frost(&pixels)),
                image,
            })
        }
    }
}

fn rgb(c: u32) -> [f32; 3] {
    [((c >> 16) & 0xff) as f32, ((c >> 8) & 0xff) as f32, (c & 0xff) as f32]
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Cheap per-pixel hash in [-1, 1) used to dither gradients (avoids 8-bit banding).
fn dither(x: u32, y: u32) -> f32 {
    let mut h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    (h & 0xffff) as f32 / 32768.0 - 1.0
}

fn render_scene(scene: &Scene, w: u32, h: u32) -> SharedPixelBuffer<Rgba8Pixel> {
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    let (wf, hf) = (w as f32, h as f32);
    let theta = scene.angle.to_radians();
    let (dx, dy) = (theta.sin(), -theta.cos());
    let line_len = (wf * dx).abs() + (hf * dy).abs();
    let stops: Vec<(f32, [f32; 3])> = scene.stops.iter().map(|&(p, c)| (p, rgb(c))).collect();
    let blobs: Vec<(f32, f32, f32, [f32; 3])> = scene
        .blobs
        .iter()
        .map(|b| {
            let (cx, cy) = (b.cx * wf, b.cy * hf);
            // CSS default circle size: distance to the farthest corner.
            let far = [(0.0, 0.0), (wf, 0.0), (0.0, hf), (wf, hf)]
                .iter()
                .map(|(x, y)| ((x - cx).powi(2) + (y - cy).powi(2)).sqrt())
                .fold(0.0_f32, f32::max);
            (cx, cy, (b.fade * far).max(1.0), rgb(b.rgb))
        })
        .collect();

    for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = ((i as u32 % w) as f32 + 0.5, (i as u32 / w) as f32 + 0.5);
        let t = (((x - wf / 2.0) * dx + (y - hf / 2.0) * dy) / line_len + 0.5).clamp(0.0, 1.0);
        let mut c = stops[0].1;
        for pair in stops.windows(2) {
            let ((p0, c0), (p1, c1)) = (pair[0], pair[1]);
            if t >= p0 && t <= p1 {
                c = lerp3(c0, c1, if p1 > p0 { (t - p0) / (p1 - p0) } else { 0.0 });
            }
        }
        if t > stops[stops.len() - 1].0 {
            c = stops[stops.len() - 1].1;
        }
        for &(cx, cy, radius, bc) in &blobs {
            let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
            let a = (1.0 - d / radius).clamp(0.0, 1.0);
            c = lerp3(c, bc, a);
        }
        let n = dither(i as u32 % w, i as u32 / w) * 1.2;
        *px = Rgba8Pixel {
            r: (c[0] + n).round().clamp(0.0, 255.0) as u8,
            g: (c[1] + n).round().clamp(0.0, 255.0) as u8,
            b: (c[2] + n).round().clamp(0.0, 255.0) as u8,
            a: 255,
        };
    }
    buf
}

/// Source rectangle (x, y, w, h) that crops `src_w` x `src_h` to the screen's 5:3 aspect,
/// centred, like CSS `background-size: cover`.
fn cover_crop(src_w: u32, src_h: u32) -> (u32, u32, u32, u32) {
    let target = SCREEN_W as f64 / SCREEN_H as f64;
    let src = src_w as f64 / src_h as f64;
    if src > target {
        let w = (src_h as f64 * target).round() as u32;
        ((src_w - w) / 2, 0, w.max(1), src_h)
    } else {
        let h = (src_w as f64 / target).round() as u32;
        (0, (src_h - h) / 2, src_w, h.max(1))
    }
}

/// Downsamples (area average, cover-cropped) to BLUR_W x BLUR_H and applies three passes
/// of a separable box blur, which approximates a large Gaussian.
pub fn frost(src: &SharedPixelBuffer<Rgba8Pixel>) -> SharedPixelBuffer<Rgb8Pixel> {
    let (sw, sh) = (src.width(), src.height());
    let pixels = src.as_slice();
    let (ox, oy, cw, ch) = cover_crop(sw.max(1), sh.max(1));
    let (bw, bh) = (BLUR_W as usize, BLUR_H as usize);
    let mut acc = vec![[0f32; 3]; bw * bh];

    for by in 0..bh {
        let y0 = oy + (by as u32 * ch) / BLUR_H;
        let y1 = (oy + ((by as u32 + 1) * ch) / BLUR_H).max(y0 + 1).min(sh);
        for bx in 0..bw {
            let x0 = ox + (bx as u32 * cw) / BLUR_W;
            let x1 = (ox + ((bx as u32 + 1) * cw) / BLUR_W).max(x0 + 1).min(sw);
            let mut sum = [0f32; 3];
            let mut n = 0f32;
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = pixels[(y * sw + x) as usize];
                    sum[0] += p.r as f32;
                    sum[1] += p.g as f32;
                    sum[2] += p.b as f32;
                    n += 1.0;
                }
            }
            let n = n.max(1.0);
            acc[by * bw + bx] = [sum[0] / n, sum[1] / n, sum[2] / n];
        }
    }

    const RADIUS: isize = 4;
    for _ in 0..3 {
        box_pass(&mut acc, bw, bh, RADIUS, true);
        box_pass(&mut acc, bw, bh, RADIUS, false);
    }

    let mut out = SharedPixelBuffer::<Rgb8Pixel>::new(BLUR_W, BLUR_H);
    for (i, (o, c)) in out.make_mut_slice().iter_mut().zip(&acc).enumerate() {
        // Same darkening the UI's scrim applies over the sharp wallpaper, so glass
        // elements match their surroundings.
        let keep = 1.0 - scrim_alpha(((i / bw) as f32 + 0.5) / BLUR_H as f32);
        *o = Rgb8Pixel {
            r: (c[0] * keep).round().clamp(0.0, 255.0) as u8,
            g: (c[1] * keep).round().clamp(0.0, 255.0) as u8,
            b: (c[2] * keep).round().clamp(0.0, 255.0) as u8,
        };
    }
    out
}

/// Black overlay alpha at vertical position `t` (0 = top, 1 = bottom). Mirrors the scrim in
/// `ui/main.slint`: #00000038 at 0%, #0000000f at 45%, #00000057 at 100%.
pub fn scrim_alpha(t: f32) -> f32 {
    let (a0, a1, a2) = (0x38 as f32 / 255.0, 0x0f as f32 / 255.0, 0x57 as f32 / 255.0);
    let t = t.clamp(0.0, 1.0);
    if t <= 0.45 {
        a0 + (a1 - a0) * (t / 0.45)
    } else {
        a1 + (a2 - a1) * ((t - 0.45) / 0.55)
    }
}

/// One horizontal or vertical box-blur pass with clamped edges.
fn box_pass(buf: &mut [[f32; 3]], w: usize, h: usize, r: isize, horizontal: bool) {
    let (len, lines) = if horizontal { (w, h) } else { (h, w) };
    let idx = |line: usize, i: usize| if horizontal { line * w + i } else { i * w + line };
    let mut tmp = vec![[0f32; 3]; len];
    for line in 0..lines {
        for (i, t) in tmp.iter_mut().enumerate() {
            let mut sum = [0f32; 3];
            for k in -r..=r {
                let j = (i as isize + k).clamp(0, len as isize - 1) as usize;
                let p = buf[idx(line, j)];
                sum[0] += p[0];
                sum[1] += p[1];
                sum[2] += p[2];
            }
            let n = (2 * r + 1) as f32;
            *t = [sum[0] / n, sum[1] / n, sum[2] / n];
        }
        for (i, t) in tmp.iter().enumerate() {
            buf[idx(line, i)] = *t;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_scenes_render_full_screen_gradients() {
        for scene in &SCENES {
            let buf = render_scene(scene, SCREEN_W, SCREEN_H);
            assert_eq!((buf.width(), buf.height()), (SCREEN_W, SCREEN_H));
            let px = buf.as_slice();
            let tl = px[0];
            let br = px[px.len() - 1];
            assert_ne!((tl.r, tl.g, tl.b), (br.r, br.g, br.b), "{} is not flat", scene.name);
            assert!(px.iter().all(|p| p.a == 255));
        }
    }

    #[test]
    fn frost_smooths_detail() {
        // Checkerboard: maximal pixel-to-pixel contrast before blurring.
        let mut src = SharedPixelBuffer::<Rgba8Pixel>::new(400, 240);
        for (i, p) in src.make_mut_slice().iter_mut().enumerate() {
            let on = ((i % 400) / 4 + (i / 400) / 4) % 2 == 0;
            let v = if on { 255 } else { 0 };
            *p = Rgba8Pixel { r: v, g: v, b: v, a: 255 };
        }
        let out = frost(&src);
        assert_eq!((out.width(), out.height()), (BLUR_W, BLUR_H));
        // Compare within one row: the baked-in scrim darkens rows differently by design.
        let row = &out.as_slice()[60 * BLUR_W as usize..61 * BLUR_W as usize];
        let (min, max) = row.iter().fold((255u8, 0u8), |(lo, hi), p| (lo.min(p.r), hi.max(p.r)));
        assert!(max - min < 40, "blurred contrast {min}..{max}");
    }

    #[test]
    fn scrim_matches_ui_gradient_stops() {
        assert!((scrim_alpha(0.0) - 0x38 as f32 / 255.0).abs() < 1e-6);
        assert!((scrim_alpha(0.45) - 0x0f as f32 / 255.0).abs() < 1e-6);
        assert!((scrim_alpha(1.0) - 0x57 as f32 / 255.0).abs() < 1e-6);
        let slint = include_str!("../ui/main.slint");
        assert!(slint.contains("#00000038 0%, #0000000f 45%, #00000057 100%"), "UI scrim changed");
    }

    #[test]
    fn cover_crop_keeps_screen_aspect() {
        assert_eq!(cover_crop(800, 480), (0, 0, 800, 480));
        // 16:9 photo: trims the sides.
        let (x, y, w, h) = cover_crop(1920, 1080);
        assert_eq!((y, h), (0, 1080));
        assert_eq!(w, 1800);
        assert_eq!(x, 60);
        // Portrait photo: trims top and bottom.
        let (_, y, w, h) = cover_crop(1080, 1920);
        assert_eq!(w, 1080);
        assert_eq!(h, 648);
        assert_eq!(y, (1920 - 648) / 2);
    }

    #[test]
    fn keys_are_stable_and_distinct() {
        let list = discover(None);
        let keys: Vec<String> = list.iter().map(Wallpaper::key).collect();
        assert_eq!(keys[0], "builtin:Big Sur Dusk");
        let mut dedup = keys.clone();
        dedup.dedup();
        assert_eq!(dedup.len(), keys.len());
        assert_eq!(Wallpaper::File("/w/lake.jpg".into()).key(), "/w/lake.jpg");
    }

    #[test]
    fn discover_lists_builtins_then_photos() {
        let dir = std::env::temp_dir().join(format!("thingos-wp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["b-lake.JPG", "a_desert.png", "notes.txt"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let list = discover(Some(&dir));
        assert_eq!(list.len(), SCENES.len() + 2);
        assert_eq!(list[0], Wallpaper::Builtin(0));
        assert_eq!(list[SCENES.len()].name(), "a desert");
        assert_eq!(list[SCENES.len() + 1].name(), "b lake");
        assert_eq!(discover(None).len(), SCENES.len());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
