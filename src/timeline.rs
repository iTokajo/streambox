//! What the studio's timeline shows and does with each grabbed buffer:
//! a filmstrip (one thumbnail per keyframe), an audio waveform, and audio
//! matching for auto-sync. All media work goes through the bundled ffmpeg on
//! a worker thread; this module stays free of UI types so it can be tested.

use anyhow::{Result, anyhow, bail};
use std::path::Path;
use std::process::{Command, Stdio};

/// Audio loudness per 10 ms (log energy), the basis of waveform and sync.
pub const ENV_RATE: f64 = 100.0;

fn ffmpeg() -> Result<Command> {
    let path = crate::clip::ffmpeg_path().ok_or_else(|| anyhow!("ffmpeg is missing"))?;
    let mut cmd = Command::new(path);
    cmd.stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    Ok(cmd)
}

/// Decodes a file's audio to mono 8 kHz and returns its loudness envelope.
pub fn envelope(file: &Path) -> Result<Vec<f32>> {
    let out = ffmpeg()?
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(file)
        .args(["-vn", "-ac", "1", "-ar", "8000", "-f", "s16le", "-"])
        .stdout(Stdio::piped())
        .output()?;
    if !out.status.success() || out.stdout.len() < 160 {
        bail!("no audio");
    }
    let samples: Vec<i16> = out.stdout.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    Ok(envelope_of(&samples, 8000))
}

pub fn envelope_of(samples: &[i16], rate: usize) -> Vec<f32> {
    let win = (rate as f64 / ENV_RATE) as usize;
    samples
        .chunks(win.max(1))
        .map(|c| {
            let e: f64 = c.iter().map(|&s| (s as f64 / 32768.0).powi(2)).sum::<f64>() / c.len() as f64;
            (10.0 * (e + 1e-9).log10()) as f32
        })
        .collect()
}

/// One frame per keyframe, scaled to `h` px tall, joined left to right.
pub fn filmstrip(file: &Path, h: u32) -> Result<image::RgbaImage> {
    let w = (h * 16 / 9).max(2);
    let out = ffmpeg()?
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-skip_frame", "nokey", "-i"])
        .arg(file)
        .args(["-fps_mode", "vfr", "-vf", &format!("scale={w}:{h}"), "-an", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .stdout(Stdio::piped())
        .output()?;
    let frame = (w * h * 4) as usize;
    let n = out.stdout.len() / frame;
    if n == 0 {
        bail!("no frames");
    }
    let mut strip = image::RgbaImage::new(w * n as u32, h);
    for k in 0..n {
        let f = image::RgbaImage::from_raw(w, h, out.stdout[k * frame..(k + 1) * frame].to_vec()).ok_or_else(|| anyhow!("bad frame"))?;
        image::imageops::replace(&mut strip, &f, (k as u32 * w) as i64, 0);
    }
    Ok(strip)
}

/// A waveform picture of an envelope (`width` columns, mirrored bars).
pub fn waveform(env: &[f32], width: u32, height: u32, rgb: [u8; 3]) -> image::RgbaImage {
    let mut img = image::RgbaImage::new(width.max(1), height.max(2));
    if env.is_empty() {
        return img;
    }
    let floor = -60.0f32;
    let mid = height as f32 / 2.0;
    for x in 0..width {
        let a = (x as usize * env.len()) / width as usize;
        let b = (((x + 1) as usize * env.len()) / width as usize).max(a + 1).min(env.len());
        let peak = env[a..b].iter().copied().fold(floor, f32::max);
        let v = ((peak - floor) / -floor).clamp(0.0, 1.0);
        let half = (v * mid).max(0.5);
        let (y0, y1) = ((mid - half).floor() as u32, ((mid + half).ceil() as u32).min(height));
        for y in y0..y1 {
            img.put_pixel(x, y, image::Rgba([rgb[0], rgb[1], rgb[2], 220]));
        }
    }
    img
}

/// How far `b` must shift (in seconds) to line up with `a`, searching
/// `guess ± range` seconds, where `guess` says that b's time is a's time plus
/// `guess`. Returns None when the sound doesn't match well enough (two
/// streamers' own voices rarely do; shared game or caster audio does).
pub fn best_lag(a: &[f32], b: &[f32], guess: f64, range: f64) -> Option<(f64, f32)> {
    let to_i = |s: f64| (s * ENV_RATE).round() as i64;
    let (g, r) = (to_i(guess), to_i(range));
    // Changes in loudness match better than raw loudness.
    let diff = |v: &[f32]| -> Vec<f32> { v.windows(2).map(|w| (w[1] - w[0]).clamp(-20.0, 20.0)).collect() };
    let (da, db) = (diff(a), diff(b));
    let mut scores: Vec<(i64, f32)> = Vec::new();
    for lag in (g - r)..=(g + r) {
        // Pairs (i, i + lag) inside both.
        let i0 = 0.max(-lag) as usize;
        let i1 = (da.len() as i64).min(db.len() as i64 - lag);
        if i1 - (i0 as i64) < (ENV_RATE as i64) * 8 {
            continue; // need 8 s of overlap
        }
        let (mut sa, mut sb, mut sab, mut saa, mut sbb, mut n) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
        for i in i0..i1 as usize {
            let (x, y) = (da[i] as f64, db[(i as i64 + lag) as usize] as f64);
            sa += x;
            sb += y;
            sab += x * y;
            saa += x * x;
            sbb += y * y;
            n += 1.0;
        }
        let cov = sab / n - (sa / n) * (sb / n);
        let va = saa / n - (sa / n).powi(2);
        let vb = sbb / n - (sb / n).powi(2);
        if va <= 1e-9 || vb <= 1e-9 {
            continue;
        }
        scores.push((lag, (cov / (va * vb).sqrt()) as f32));
    }
    let &(best, peak) = scores.iter().max_by(|x, y| x.1.total_cmp(&y.1))?;
    // The best match elsewhere (away from the peak) must be clearly lower.
    let runner = scores.iter().filter(|s| (s.0 - best).abs() > (ENV_RATE as i64) / 2).map(|s| s.1).fold(f32::MIN, f32::max);
    let confident = peak >= 0.25 && (runner <= 0.0 || peak >= runner * 1.35);
    confident.then_some((best as f64 / ENV_RATE, peak))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A loudness track with irregular events (speech-like).
    fn signal(n: usize, seed: u64) -> Vec<f32> {
        let mut x = seed;
        let mut v = Vec::with_capacity(n);
        let mut level = -40.0f32;
        for _ in 0..n {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let r = ((x >> 33) as f32) / (u32::MAX >> 1) as f32;
            if r > 0.97 {
                level = -10.0 - 20.0 * r;
            }
            level = (level - 0.4).max(-55.0);
            v.push(level + r * 2.0);
        }
        v
    }

    #[test]
    fn finds_known_offset_with_sign() {
        let base = signal(6000, 7); // 60 s
        // b = the same sound starting 3.2 s later in its own file: b[t + 3.2] = a[t].
        let mut b = signal(320, 99);
        b.extend_from_slice(&base[..5000]);
        let (lag, score) = best_lag(&base, &b, 0.0, 5.0).expect("match");
        assert!((lag - 3.2).abs() < 0.02, "lag {lag}");
        assert!(score > 0.8);
        // With a guess close by.
        let (lag, _) = best_lag(&base, &b, 2.5, 2.0).expect("match");
        assert!((lag - 3.2).abs() < 0.02, "lag {lag}");
    }

    #[test]
    fn refuses_unrelated_sound() {
        let a = signal(6000, 1);
        let b = signal(6000, 2);
        assert!(best_lag(&a, &b, 0.0, 5.0).is_none());
    }

    #[test]
    fn envelope_and_waveform_sizes() {
        let tone: Vec<i16> = (0..16000).map(|i| ((i as f32 * 0.3).sin() * 8000.0) as i16).collect();
        let env = envelope_of(&tone, 8000);
        assert_eq!(env.len(), 200); // 2 s at 100/s
        let img = waveform(&env, 120, 30, [255, 255, 255]);
        assert_eq!((img.width(), img.height()), (120, 30));
    }
}
