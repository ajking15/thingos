//! Mic signal path for a voice session: the PDM array's 4-channel s32 LE 16 kHz capture
//! (meta-superbird's ALSA routing) -> mono -> anti-aliased 2:1 decimation -> s16 LE 8 kHz,
//! which is what a CVSD SCO link carries. All state is a few hundred bytes; buffers are
//! per-chunk and freed with the session.

use std::f32::consts::PI;

pub const IN_RATE: u32 = 16_000;
pub const OUT_RATE: u32 = 8_000;
/// FIR length for the 16 kHz -> 8 kHz low-pass (odd, linear phase).
const TAPS: usize = 31;
/// Pass band edge: telephone band. Above 4 kHz would alias after decimation.
const CUTOFF_HZ: f32 = 3_400.0;

/// Averages interleaved s32 LE frames of `channels` channels into mono f32 in [-1, 1].
/// A trailing partial frame is ignored.
pub fn downmix_s32le(bytes: &[u8], channels: usize) -> Vec<f32> {
    let frame = 4 * channels.max(1);
    bytes
        .chunks_exact(frame)
        .map(|f| {
            let sum: f64 = f
                .chunks_exact(4)
                .map(|s| i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f64)
                .sum();
            (sum / channels.max(1) as f64 / i32::MAX as f64) as f32
        })
        .collect()
}

/// Windowed-sinc (Hamming) low-pass + keep every 2nd sample. Keeps `TAPS - 1` samples of
/// history so chunk boundaries are seamless.
pub struct Decimator {
    taps: [f32; TAPS],
    history: Vec<f32>,
    phase: usize,
}

impl Default for Decimator {
    fn default() -> Self {
        Self::new()
    }
}

impl Decimator {
    pub fn new() -> Self {
        let mut taps = [0f32; TAPS];
        let fc = CUTOFF_HZ / IN_RATE as f32;
        let mid = (TAPS / 2) as f32;
        for (i, t) in taps.iter_mut().enumerate() {
            let n = i as f32 - mid;
            let sinc = if n == 0.0 { 2.0 * fc } else { (2.0 * PI * fc * n).sin() / (PI * n) };
            let window = 0.54 - 0.46 * (2.0 * PI * i as f32 / (TAPS - 1) as f32).cos();
            *t = sinc * window;
        }
        let sum: f32 = taps.iter().sum();
        taps.iter_mut().for_each(|t| *t /= sum); // unity gain at DC
        Self {
            taps,
            history: vec![0.0; TAPS - 1],
            phase: 0,
        }
    }

    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        let mut out = Vec::with_capacity(input.len() / 2 + 1);
        for &x in input {
            self.history.push(x);
            if self.phase == 0 {
                let window = &self.history[self.history.len() - TAPS..];
                out.push(window.iter().zip(self.taps.iter().rev()).map(|(a, b)| a * b).sum());
            }
            self.phase ^= 1;
            // Keep only what the next output needs.
            let excess = self.history.len() - (TAPS - 1);
            self.history.drain(..excess);
        }
        out
    }
}

/// f32 -> s16 LE with `gain`, clipping.
pub fn to_s16le(samples: &[f32], gain: f32) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|&s| (((s * gain).clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16).to_le_bytes())
        .collect()
}

/// Loudness for the on-screen meter: RMS mapped from -60..0 dBFS to 0..1.
pub fn level(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
    if rms <= 1e-6 {
        return 0.0;
    }
    ((20.0 * rms.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, n: usize) -> Vec<f32> {
        (0..n).map(|i| (2.0 * PI * freq * i as f32 / IN_RATE as f32).sin() * 0.5).collect()
    }

    fn amplitude(x: &[f32]) -> f32 {
        // Skip the filter warm-up.
        x[TAPS..].iter().fold(0f32, |m, v| m.max(v.abs()))
    }

    #[test]
    fn downmix_averages_channels() {
        let mut bytes = Vec::new();
        for v in [i32::MAX / 2, i32::MAX / 2, 0, 0] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        bytes.extend_from_slice(&[1, 2, 3]); // partial frame ignored
        let mono = downmix_s32le(&bytes, 4);
        assert_eq!(mono.len(), 1);
        assert!((mono[0] - 0.25).abs() < 1e-3);
    }

    #[test]
    fn decimator_keeps_speech_band_and_rejects_aliases() {
        let mut d = Decimator::new();
        let speech = d.process(&sine(1_000.0, 4_000));
        assert_eq!(speech.len() as u32, 4_000 * OUT_RATE / IN_RATE, "half the samples");
        let gain = amplitude(&speech) / 0.5;
        assert!((0.9..1.1).contains(&gain), "1 kHz passes, gain {gain}");

        let mut d = Decimator::new();
        let alias = d.process(&sine(6_000.0, 4_000));
        let leak = amplitude(&alias) / 0.5;
        assert!(leak < 0.05, "6 kHz would alias to 2 kHz; leak {leak}");
    }

    #[test]
    fn chunking_does_not_change_the_output() {
        let x = sine(700.0, 1_000);
        let whole = Decimator::new().process(&x);
        let mut d = Decimator::new();
        let mut parts = d.process(&x[..333]);
        parts.extend(d.process(&x[333..]));
        assert_eq!(whole.len(), parts.len());
        assert!(whole.iter().zip(&parts).all(|(a, b)| (a - b).abs() < 1e-6));
    }

    #[test]
    fn s16_conversion_and_level() {
        assert_eq!(to_s16le(&[0.0, 1.0, -2.0], 1.0), [0, 0, 0xff, 0x7f, 0x01, 0x80]);
        assert_eq!(level(&[0.0; 10]), 0.0);
        assert!((level(&[1.0; 10]) - 1.0).abs() < 1e-6);
        let quiet = level(&vec![0.01; 100]); // -40 dBFS
        assert!((quiet - 1.0 / 3.0).abs() < 0.01, "{quiet}");
    }
}
