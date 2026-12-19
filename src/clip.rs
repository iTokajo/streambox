//! Clip export with the bundled ffmpeg: trims, re-frames (16:9, 9:16, 1:1),
//! scales, changes speed, combines two channels (multi-POV) and writes MP4,
//! WebM, GIF or audio. Twitch's own clip service is never used: clips are
//! cut locally from the replay buffer or a past broadcast.

use anyhow::{Result, anyhow, bail};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Mp4,
    WebM,
    Gif,
    Audio,
}

/// A rectangle as fractions (0–1) of a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const FULL: Rect = Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 };
}

/// One layer of a composed clip: an area of a source, shown in an area of
/// the output. The same numbers drive the studio's preview.
#[derive(Clone, Debug)]
pub struct Layer {
    pub source: String,
    /// Where this layer's source is at the clip's in point (seconds in its file).
    pub start: f64,
    pub crop: Rect,
    pub dest: Rect,
}

/// The output canvas and its layers (bottom first).
#[derive(Clone, Debug)]
pub struct Compose {
    pub width: u32,
    pub height: u32,
    pub layers: Vec<Layer>,
    /// Which layer's audio the clip has.
    pub audio: usize,
}

#[derive(Clone, Debug)]
pub struct Spec {
    /// The main source: a local file or an HLS URL.
    pub source: String,
    pub start: f64,
    pub end: f64,
    pub format: Format,
    /// Copy the streams without re-encoding (cuts land on keyframes).
    pub fast: bool,
    /// Short side of the output in pixels (0 = 1080).
    pub size: u32,
    pub speed: f64,
    /// Several ranges joined into one clip, in order: (source, start, end),
    /// each framed by the layout's first layer.
    pub parts: Vec<(String, f64, f64)>,
    /// The layout (layers on a canvas). None = the source as it is.
    pub compose: Option<Compose>,
    pub out: PathBuf,
}

impl Spec {
    pub fn duration(&self) -> f64 {
        if self.parts.is_empty() {
            (self.end - self.start).max(0.0)
        } else {
            self.parts.iter().map(|p| (p.2 - p.1).max(0.0)).sum()
        }
    }

    /// Fast (stream copy) is only possible for a plain MP4 cut.
    pub fn can_copy(&self) -> bool {
        self.format == Format::Mp4
            && self.size == 0
            && (self.speed - 1.0).abs() < 1e-6
            && self.parts.is_empty()
            && self.compose.is_none()
    }

    /// The layout to render: the given one, or the source filling a 16:9 frame.
    fn layout(&self) -> Compose {
        self.compose.clone().unwrap_or_else(|| {
            let short = if self.size > 0 { self.size } else { 1080 };
            Compose {
                width: short * 16 / 9,
                height: short,
                layers: vec![Layer { source: self.source.clone(), start: self.start, crop: Rect::FULL, dest: Rect::FULL }],
                audio: 0,
            }
        })
    }

    pub fn extension(&self) -> &'static str {
        match self.format {
            Format::Mp4 => "mp4",
            Format::WebM => "webm",
            Format::Gif => "gif",
            Format::Audio => "m4a",
        }
    }
}

/// ffmpeg arguments for `spec` (without the program name).
pub fn args(spec: &Spec) -> Result<Vec<String>> {
    if spec.parts.is_empty() && spec.compose.is_none() && spec.fast && spec.can_copy() {
        if spec.duration() < 0.1 {
            bail!("Set an out point after the in point");
        }
        let mut a: Vec<String> = vec!["-hide_banner".into(), "-y".into(), "-nostdin".into(), "-loglevel".into(), "error".into()];
        a.extend(["-progress".into(), "pipe:1".into(), "-nostats".into()]);
        a.extend(["-ss".into(), format!("{:.3}", spec.start.max(0.0)), "-t".into(), format!("{:.3}", spec.duration()), "-i".into(), spec.source.clone()]);
        a.extend(["-map", "0:v:0?", "-map", "0:a:0?", "-c", "copy", "-avoid_negative_ts", "make_zero", "-movflags", "+faststart"].map(String::from));
        a.push(spec.out.to_string_lossy().into_owned());
        return Ok(a);
    }
    compose_args(spec, &spec.layout())
}

/// Video chain for one layer: crop its area, fill its region (cover), keep pixels square.
fn layer_chain(input: usize, l: &Layer, cw: u32, ch: u32, label: &str) -> (String, u32, u32) {
    let dx = even((l.dest.x * cw as f32).round() as u32);
    let dy = even((l.dest.y * ch as f32).round() as u32);
    let dw = even((l.dest.w * cw as f32).round() as u32).max(2);
    let dh = even((l.dest.h * ch as f32).round() as u32).max(2);
    let c = l.crop;
    (
        format!(
            "[{input}:v]crop=trunc(iw*{:.5}/2)*2:trunc(ih*{:.5}/2)*2:trunc(iw*{:.5}):trunc(ih*{:.5}),scale={dw}:{dh}:force_original_aspect_ratio=increase,crop={dw}:{dh},setsar=1[{label}]",
            c.w, c.h, c.x, c.y
        ),
        dx,
        dy,
    )
}

/// Encoder settings and the output file, shared by the composed paths.
fn finish(a: &mut Vec<String>, spec: &Spec, graph: String, video: &str, audio: &str) {
    if spec.format == Format::Gif {
        let g = format!(
            "{graph};[{video}]fps=12,scale='if(gte(iw\\,ih)\\,min(480\\,iw)\\,-2)':'if(gte(iw\\,ih)\\,-2\\,min(480\\,ih))':flags=lanczos,split[g1][g2];[g1]palettegen=stats_mode=diff[p];[g2][p]paletteuse=dither=bayer:bayer_scale=4[vg]"
        );
        a.extend(["-filter_complex".into(), g, "-map".into(), "[vg]".into(), "-loop".into(), "0".into()]);
    } else if spec.format == Format::Audio {
        a.extend(["-filter_complex".into(), graph, "-map".into(), format!("[{audio}]")]);
        a.extend(["-c:a", "aac", "-b:a", "192k"].map(String::from));
    } else {
        a.extend(["-filter_complex".into(), graph, "-map".into(), format!("[{video}]"), "-map".into(), format!("[{audio}]")]);
        if spec.format == Format::WebM {
            a.extend(
                ["-c:v", "libvpx-vp9", "-crf", "32", "-b:v", "0", "-row-mt", "1", "-deadline", "good", "-cpu-used", "4", "-c:a", "libopus", "-b:a", "128k"]
                    .map(String::from),
            );
        } else {
            a.extend(
                ["-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "160k", "-movflags", "+faststart"]
                    .map(String::from),
            );
        }
    }
    a.push(spec.out.to_string_lossy().into_owned());
}

/// Layers on a canvas (one range), or joined parts framed by the first layer.
fn compose_args(spec: &Spec, c: &Compose) -> Result<Vec<String>> {
    if c.layers.is_empty() {
        bail!("Nothing to export");
    }
    let (cw, ch) = (even(c.width).max(2), even(c.height).max(2));
    let tempo = (spec.speed - 1.0).abs() > 1e-6;
    let speed_v = if tempo { format!(",setpts=PTS/{:.4}", spec.speed) } else { String::new() };
    let speed_a = if tempo { atempo(spec.speed) } else { "anull".into() };
    let mut a: Vec<String> = vec!["-hide_banner".into(), "-y".into(), "-nostdin".into(), "-loglevel".into(), "error".into()];
    a.extend(["-progress".into(), "pipe:1".into(), "-nostats".into()]);
    let mut graph = String::new();
    if spec.parts.is_empty() {
        let dur = spec.duration();
        if dur < 0.1 {
            bail!("Set an out point after the in point");
        }
        for l in &c.layers {
            a.extend(["-ss".into(), format!("{:.3}", l.start.max(0.0)), "-t".into(), format!("{dur:.3}"), "-i".into(), l.source.clone()]);
        }
        let n = c.layers.len();
        let au = c.audio.min(n - 1);
        if spec.format == Format::Audio {
            graph.push_str(&format!("[{au}:a]{speed_a}[aout]"));
        } else {
            graph.push_str(&format!("color=c=black:s={cw}x{ch}:r=60:d={dur:.3}[b0]"));
            for (i, l) in c.layers.iter().enumerate() {
                let (chain, dx, dy) = layer_chain(i, l, cw, ch, &format!("l{i}"));
                graph.push_str(&format!(";{chain};[b{i}][l{i}]overlay={dx}:{dy}:eof_action=pass[b{}]", i + 1));
            }
            graph.push_str(&format!(";[b{n}]null{speed_v}[vout];[{au}:a]{speed_a}[aout]"));
        }
    } else {
        if spec.parts.iter().any(|p| p.2 - p.1 < 0.1) {
            bail!("Every segment needs an out point after its in point");
        }
        let l0 = &c.layers[0];
        let n = spec.parts.len();
        for (src, start, end) in &spec.parts {
            a.extend(["-ss".into(), format!("{:.3}", start.max(0.0)), "-t".into(), format!("{:.3}", end - start), "-i".into(), src.clone()]);
        }
        let video = spec.format != Format::Audio;
        for (i, (_, start, end)) in spec.parts.iter().enumerate() {
            if i > 0 {
                graph.push(';');
            }
            if video {
                let l = Layer { source: String::new(), start: 0.0, crop: l0.crop, dest: l0.dest };
                let (chain, dx, dy) = layer_chain(i, &l, cw, ch, &format!("l{i}"));
                graph.push_str(&format!(
                    "color=c=black:s={cw}x{ch}:r=60:d={:.3}[c{i}];{chain};[c{i}][l{i}]overlay={dx}:{dy}:eof_action=pass,fps=60[v{i}];",
                    end - start
                ));
            }
            graph.push_str(&format!("[{i}:a]aresample=48000,aformat=channel_layouts=stereo[a{i}]"));
        }
        graph.push(';');
        for i in 0..n {
            if video {
                graph.push_str(&format!("[v{i}]"));
            }
            graph.push_str(&format!("[a{i}]"));
        }
        if video {
            graph.push_str(&format!("concat=n={n}:v=1:a=1[vc][ac];[vc]null{speed_v}[vout];[ac]{speed_a}[aout]"));
        } else {
            graph.push_str(&format!("concat=n={n}:v=0:a=1[ac];[ac]{speed_a}[aout]"));
        }
    }
    finish(&mut a, spec, graph, "vout", "aout");
    Ok(a)
}

fn even(x: u32) -> u32 {
    x / 2 * 2
}

/// atempo accepts 0.5–2.0 per stage; chain stages for anything else.
fn atempo(speed: f64) -> String {
    let mut s = speed;
    let mut parts = Vec::new();
    while s > 2.0 {
        parts.push("atempo=2.0".to_string());
        s /= 2.0;
    }
    while s < 0.5 {
        parts.push("atempo=0.5".to_string());
        s /= 0.5;
    }
    parts.push(format!("atempo={s:.4}"));
    parts.join(",")
}

// ------------------------------------------------------------ running

/// The bundled ffmpeg: next to the app's binary (Linux `bin/`, Windows), in
/// the macOS bundle, else (development builds only) on the PATH.
pub fn ffmpeg_path() -> Option<PathBuf> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
        for d in [dir.clone(), dir.join("bin"), dir.join("../Resources")] {
            let p = d.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if cfg!(target_os = "macos") {
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

/// A running export. `progress` goes 0.0 → 1.0.
pub struct Job {
    child: Arc<Mutex<Option<Child>>>,
}

impl Job {
    pub fn cancel(&self) {
        if let Some(c) = self.child.lock().unwrap().as_mut() {
            let _ = c.kill();
        }
    }
}

/// Starts ffmpeg for `spec`; `on_progress(fraction)` while it runs, then `on_done`.
pub fn export(
    spec: Spec,
    on_progress: impl Fn(f32) + Send + 'static,
    on_done: impl FnOnce(Result<PathBuf>) + Send + 'static,
) -> Result<Job> {
    let ffmpeg = ffmpeg_path().ok_or_else(|| anyhow!("ffmpeg is missing from this installation"))?;
    // Write to "name.part.ext" and rename when done, so the library never lists half a clip.
    let final_out = spec.out.clone();
    let mut spec = spec;
    spec.out = part_path(&final_out);
    let args = args(&spec)?;
    if let Some(dir) = spec.out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut cmd = Command::new(ffmpeg);
    cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = cmd.spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let child = Arc::new(Mutex::new(Some(child)));
    let total = spec.duration() / spec.speed.max(0.01);
    let c2 = child.clone();
    std::thread::spawn(move || {
        let err_text = Arc::new(Mutex::new(String::new()));
        if let Some(e) = stderr {
            let et = err_text.clone();
            std::thread::spawn(move || {
                for line in std::io::BufReader::new(e).lines().map_while(Result::ok) {
                    let mut t = et.lock().unwrap();
                    if t.len() < 4000 {
                        t.push_str(&line);
                        t.push('\n');
                    }
                }
            });
        }
        if let Some(o) = stdout {
            for line in std::io::BufReader::new(o).lines().map_while(Result::ok) {
                if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.parse::<f64>().ok()) {
                    on_progress(((us / 1e6) / total.max(0.01)).clamp(0.0, 1.0) as f32);
                }
            }
        }
        let status = c2.lock().unwrap().take().map(|mut c| c.wait());
        std::thread::sleep(std::time::Duration::from_millis(50));
        let result = match status {
            Some(Ok(s)) if s.success() => std::fs::rename(&spec.out, &final_out).map(|_| final_out.clone()).map_err(Into::into),
            Some(Ok(_)) => {
                let _ = std::fs::remove_file(&spec.out);
                let t = err_text.lock().unwrap().clone();
                Err(anyhow!("ffmpeg failed: {}", t.lines().last().unwrap_or("cancelled")))
            }
            Some(Err(e)) => Err(e.into()),
            None => Err(anyhow!("cancelled")),
        };
        on_done(result);
    });
    Ok(Job { child })
}

// ------------------------------------------------------------ library

fn part_path(out: &Path) -> PathBuf {
    let stem = out.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = out.extension().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    out.with_file_name(format!("{stem}.part.{ext}"))
}

pub fn clips_dir() -> PathBuf {
    dirs::video_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_else(std::env::temp_dir)).join("Streambox")
}

#[derive(Clone, Debug)]
pub struct ClipFile {
    pub path: PathBuf,
    pub name: String,
    pub meta: String,
}

/// Exported clips, newest first.
pub fn library(dir: &Path) -> Vec<ClipFile> {
    let mut out: Vec<(std::time::SystemTime, ClipFile)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let ext = path.extension()?.to_str()?.to_lowercase();
            if !["mp4", "webm", "gif", "m4a"].contains(&ext.as_str()) {
                return None;
            }
            let md = e.metadata().ok()?;
            let name = path.file_stem()?.to_string_lossy().into_owned();
            if name.ends_with(".part") {
                return None;
            }
            let size = md.len() as f64 / (1024.0 * 1024.0);
            let meta = format!("{} · {:.1} MB", ext.to_uppercase(), size);
            Some((md.modified().unwrap_or(std::time::UNIX_EPOCH), ClipFile { path, name, meta }))
        })
        .collect();
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.into_iter().map(|(_, c)| c).collect()
}

/// A file name that doesn't exist yet in `dir`, from what the user typed.
pub fn unique_path(dir: &Path, name: &str, ext: &str) -> PathBuf {
    let clean: String = name
        .chars()
        .map(|c| if c.is_alphanumeric() || " -_().".contains(c) { c } else { '_' })
        .collect::<String>()
        .trim()
        .to_string();
    let base = if clean.is_empty() { "clip".to_string() } else { clean };
    let mut p = dir.join(format!("{base}.{ext}"));
    let mut i = 2;
    while p.exists() {
        p = dir.join(format!("{base} ({i}).{ext}"));
        i += 1;
    }
    p
}

/// Shows `path` in the system file manager.
pub fn reveal(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(windows)]
    let _ = Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(dir) = path.parent() {
        let _ = open::that_detached(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> Spec {
        Spec {
            source: "in.ts".into(),
            start: 10.0,
            end: 25.5,
            format: Format::Mp4,
            fast: true,
            size: 0,
            speed: 1.0,
            parts: Vec::new(),
            compose: None,
            out: "out.mp4".into(),
        }
    }

    fn joined(s: &Spec) -> String {
        args(s).unwrap().join(" ")
    }

    #[test]
    fn fast_copy() {
        let a = joined(&spec());
        assert!(a.contains("-ss 10.000 -t 15.500 -i in.ts"), "{a}");
        assert!(a.contains("-c copy"));
    }

    #[test]
    fn plain_reencode_gif_and_audio() {
        let mut s = spec();
        s.fast = false;
        s.size = 720;
        let a = joined(&s);
        assert!(!a.contains("-c copy") && a.contains("color=c=black:s=1280x720") && a.contains("libx264"), "{a}");
        s.format = Format::Gif;
        s.speed = 0.5;
        let a = joined(&s);
        assert!(a.contains("palettegen") && a.contains("setpts=PTS/0.5000") && a.contains("-loop 0"), "{a}");
        s.format = Format::Audio;
        s.speed = 4.0;
        let a = joined(&s);
        assert!(!a.contains("color=") && a.contains("atempo=2.0,atempo=2.0000") && a.contains("-map [aout]"), "{a}");
    }

    #[test]
    fn names() {
        let dir = std::env::temp_dir();
        let p = unique_path(&dir, "PGL 1v3: clutch/!", "mp4");
        assert!(p.file_name().unwrap().to_string_lossy().starts_with("PGL 1v3_ clutch__"));
        assert!(args(&Spec { end: 10.0, ..spec() }).is_err());
        assert_eq!(part_path(Path::new("/a/b c.mp4")), PathBuf::from("/a/b c.part.mp4"));
    }
}
