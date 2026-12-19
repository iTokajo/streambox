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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    /// Keep the source's 16:9.
    Original,
    /// 9:16, a slice of the picture (crop box moved with `crop_x`).
    Vertical,
    Square,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Combine {
    None,
    /// Second channel to the right (wide clip).
    SideBySide,
    /// Second channel below; each cropped to 9:8, so the clip is 9:16.
    Stacked,
}

#[derive(Clone, Debug)]
pub struct Input {
    /// A local file or an HLS URL.
    pub source: String,
    /// Added to the clip's in/out points for this input (lines up multi-POV clips).
    pub offset: f64,
}

#[derive(Clone, Debug)]
pub struct Spec {
    pub inputs: Vec<Input>,
    pub start: f64,
    pub end: f64,
    pub format: Format,
    pub frame: Frame,
    /// 0.0 = left edge, 1.0 = right edge of the crop box.
    pub crop_x: f32,
    /// Copy the streams without re-encoding (cuts land on keyframes).
    pub fast: bool,
    /// Short side of the output in pixels (0 = as recorded).
    pub size: u32,
    pub speed: f64,
    pub combine: Combine,
    /// Several ranges joined into one clip, in order: (source, start, end).
    /// When set, they replace `inputs`/`start`/`end` (and multi-POV).
    pub parts: Vec<(String, f64, f64)>,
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
            && self.frame == Frame::Original
            && self.size == 0
            && (self.speed - 1.0).abs() < 1e-6
            && (self.combine == Combine::None || self.inputs.len() < 2)
        && self.parts.is_empty()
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
    if !spec.parts.is_empty() {
        return parts_args(spec);
    }
    if spec.inputs.is_empty() {
        bail!("Nothing to export");
    }
    if spec.duration() < 0.1 {
        bail!("Set an out point after the in point");
    }
    let dur = spec.duration();
    let mut a: Vec<String> = vec!["-hide_banner".into(), "-y".into(), "-nostdin".into(), "-loglevel".into(), "error".into()];
    a.extend(["-progress".into(), "pipe:1".into(), "-nostats".into()]);
    let combined = spec.combine != Combine::None && spec.inputs.len() >= 2 && spec.format != Format::Audio;
    let inputs = if combined { &spec.inputs[..2] } else { &spec.inputs[..1] };
    for inp in inputs {
        let ss = (spec.start + inp.offset).max(0.0);
        a.extend(["-ss".into(), format!("{ss:.3}"), "-t".into(), format!("{dur:.3}"), "-i".into(), inp.source.clone()]);
    }
    let copy = spec.fast && spec.can_copy();
    if copy {
        a.extend(["-map", "0:v:0?", "-map", "0:a:0?", "-c", "copy", "-avoid_negative_ts", "make_zero", "-movflags", "+faststart"].map(String::from));
        a.push(spec.out.to_string_lossy().into_owned());
        return Ok(a);
    }
    if spec.format == Format::Audio {
        a.extend(["-vn", "-map", "0:a:0", "-c:a", "aac", "-b:a", "192k"].map(String::from));
        if (spec.speed - 1.0).abs() > 1e-6 {
            a.extend(["-af".into(), atempo(spec.speed)]);
        }
        a.push(spec.out.to_string_lossy().into_owned());
        return Ok(a);
    }

    // Video filter graph.
    let speed_v = if (spec.speed - 1.0).abs() > 1e-6 { format!(",setpts=PTS/{:.4}", spec.speed) } else { String::new() };
    let cx = spec.crop_x.clamp(0.0, 1.0);
    let mut graph = String::new();
    let out_label;
    if combined {
        match spec.combine {
            Combine::SideBySide => {
                let h = if spec.size > 0 { even(spec.size) } else { 720 };
                graph.push_str(&format!(
                    "[0:v]scale=-2:{h},setsar=1[a];[1:v]scale=-2:{h},setsar=1[b];[a][b]hstack=inputs=2{speed_v}[v0]"
                ));
            }
            _ => {
                // Each channel cropped to 9:8 (same crop position), stacked → 9:16.
                let w = if spec.size > 0 { even(spec.size) } else { 1080 };
                let hh = even(w * 8 / 9);
                for (i, l) in ["a", "b"].iter().enumerate() {
                    graph.push_str(&format!(
                        "[{i}:v]crop=min(iw\\,ih*9/8):ih:(iw-min(iw\\,ih*9/8))*{cx:.4}:0,scale={w}:{hh},setsar=1[{l}];"
                    ));
                }
                graph.push_str(&format!("[a][b]vstack=inputs=2{speed_v}[v0]"));
            }
        }
        out_label = "[v0]";
    } else {
        let crop = match spec.frame {
            Frame::Original => String::new(),
            Frame::Vertical => format!("crop=min(iw\\,ih*9/16):ih:(iw-min(iw\\,ih*9/16))*{cx:.4}:0,"),
            Frame::Square => format!("crop=min(iw\\,ih):ih:(iw-min(iw\\,ih))*{cx:.4}:0,"),
        };
        let scale = if spec.size > 0 {
            let s = even(spec.size);
            match spec.frame {
                Frame::Original => format!("scale=-2:{s},"),
                Frame::Vertical => format!("scale={s}:{}:flags=lanczos,", even(s * 16 / 9)),
                Frame::Square => format!("scale={s}:{s},"),
            }
        } else {
            String::new()
        };
        graph.push_str(&format!("[0:v]{crop}{scale}setsar=1{speed_v}[v0]"));
        out_label = "[v0]";
    }
    if spec.format == Format::Gif {
        // Shareable GIFs: 12 fps, at most 480 px on the long side, own palette.
        graph.push_str(&format!(
            ";{out_label}fps=12,scale='if(gte(iw\\,ih)\\,min(480\\,iw)\\,-2)':'if(gte(iw\\,ih)\\,-2\\,min(480\\,ih))':flags=lanczos,split[g1][g2];[g1]palettegen=stats_mode=diff[p];[g2][p]paletteuse=dither=bayer:bayer_scale=4[vg]"
        ));
        a.extend(["-filter_complex".into(), graph, "-map".into(), "[vg]".into(), "-loop".into(), "0".into()]);
        a.push(spec.out.to_string_lossy().into_owned());
        return Ok(a);
    }
    a.extend(["-filter_complex".into(), graph, "-map".into(), out_label.into()]);
    a.extend(["-map".into(), "0:a:0?".into()]);
    if (spec.speed - 1.0).abs() > 1e-6 {
        a.extend(["-af".into(), atempo(spec.speed)]);
    }
    match spec.format {
        Format::WebM => a.extend(
            ["-c:v", "libvpx-vp9", "-crf", "32", "-b:v", "0", "-row-mt", "1", "-deadline", "good", "-cpu-used", "4", "-c:a", "libopus", "-b:a", "128k"]
                .map(String::from),
        ),
        _ => a.extend(
            ["-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "160k", "-movflags", "+faststart"]
                .map(String::from),
        ),
    }
    a.push(spec.out.to_string_lossy().into_owned());
    Ok(a)
}

/// Several ranges joined: each is cut, scaled onto one canvas (sources can
/// differ in size), joined with the concat filter, then framed like a single clip.
fn parts_args(spec: &Spec) -> Result<Vec<String>> {
    if spec.parts.iter().any(|p| p.2 - p.1 < 0.1) {
        bail!("Every segment needs an out point after its in point");
    }
    let mut a: Vec<String> = vec!["-hide_banner".into(), "-y".into(), "-nostdin".into(), "-loglevel".into(), "error".into()];
    a.extend(["-progress".into(), "pipe:1".into(), "-nostats".into()]);
    for (src, start, end) in &spec.parts {
        a.extend(["-ss".into(), format!("{:.3}", start.max(0.0)), "-t".into(), format!("{:.3}", end - start), "-i".into(), src.clone()]);
    }
    let n = spec.parts.len();
    let audio_only = spec.format == Format::Audio;
    let mut graph = String::new();
    for i in 0..n {
        if !audio_only {
            graph.push_str(&format!(
                "[{i}:v]scale=1920:1080:force_original_aspect_ratio=decrease,pad=1920:1080:(ow-iw)/2:(oh-ih)/2,setsar=1,fps=60[v{i}];"
            ));
        }
        graph.push_str(&format!("[{i}:a]aresample=48000,aformat=channel_layouts=stereo[a{i}];"));
    }
    for i in 0..n {
        if !audio_only {
            graph.push_str(&format!("[v{i}]"));
        }
        graph.push_str(&format!("[a{i}]"));
    }
    graph.push_str(&format!("concat=n={n}:v={}:a=1", if audio_only { 0 } else { 1 }));
    graph.push_str(if audio_only { "[ac]" } else { "[vc][ac]" });
    let tempo = (spec.speed - 1.0).abs() > 1e-6;
    if tempo {
        graph.push_str(&format!(";[ac]{}[ao]", atempo(spec.speed)));
    } else {
        graph.push_str(";[ac]anull[ao]");
    }
    if audio_only {
        a.extend(["-filter_complex".into(), graph, "-map".into(), "[ao]".into()]);
        a.extend(["-c:a", "aac", "-b:a", "192k"].map(String::from));
        a.push(spec.out.to_string_lossy().into_owned());
        return Ok(a);
    }
    // Frame, size and speed, as for a single range.
    let cx = spec.crop_x.clamp(0.0, 1.0);
    let crop = match spec.frame {
        Frame::Original => String::new(),
        Frame::Vertical => format!("crop=ih*9/16:ih:(iw-ih*9/16)*{cx:.4}:0,"),
        Frame::Square => format!("crop=ih:ih:(iw-ih)*{cx:.4}:0,"),
    };
    let scale = if spec.size > 0 {
        let s = even(spec.size);
        match spec.frame {
            Frame::Original => format!("scale=-2:{s},"),
            Frame::Vertical => format!("scale={s}:{}:flags=lanczos,", even(s * 16 / 9)),
            Frame::Square => format!("scale={s}:{s},"),
        }
    } else {
        String::new()
    };
    let speed_v = if tempo { format!(",setpts=PTS/{:.4}", spec.speed) } else { String::new() };
    graph.push_str(&format!(";[vc]{crop}{scale}setsar=1{speed_v}[v0]"));
    if spec.format == Format::Gif {
        graph.push_str(";[v0]fps=12,scale='if(gte(iw\\,ih)\\,min(480\\,iw)\\,-2)':'if(gte(iw\\,ih)\\,-2\\,min(480\\,ih))':flags=lanczos,split[g1][g2];[g1]palettegen=stats_mode=diff[p];[g2][p]paletteuse=dither=bayer:bayer_scale=4[vg]");
        a.extend(["-filter_complex".into(), graph, "-map".into(), "[vg]".into(), "-loop".into(), "0".into()]);
        a.push(spec.out.to_string_lossy().into_owned());
        return Ok(a);
    }
    a.extend(["-filter_complex".into(), graph, "-map".into(), "[v0]".into(), "-map".into(), "[ao]".into()]);
    match spec.format {
        Format::WebM => a.extend(
            ["-c:v", "libvpx-vp9", "-crf", "32", "-b:v", "0", "-row-mt", "1", "-deadline", "good", "-cpu-used", "4", "-c:a", "libopus", "-b:a", "128k"]
                .map(String::from),
        ),
        _ => a.extend(
            ["-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "160k", "-movflags", "+faststart"]
                .map(String::from),
        ),
    }
    a.push(spec.out.to_string_lossy().into_owned());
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
            inputs: vec![Input { source: "in.ts".into(), offset: 0.0 }],
            start: 10.0,
            end: 25.5,
            format: Format::Mp4,
            frame: Frame::Original,
            crop_x: 0.5,
            fast: true,
            size: 0,
            speed: 1.0,
            combine: Combine::None,
            parts: Vec::new(),
            out: "out.mp4".into(),
        }
    }

    #[test]
    fn joined_segments() {
        let mut s = spec();
        s.parts = vec![("a.ts".into(), 10.0, 20.0), ("b.mp4".into(), 5.0, 8.5)];
        assert!((s.duration() - 13.5).abs() < 1e-9);
        assert!(!s.can_copy());
        let a = joined(&s);
        assert!(a.contains("-ss 10.000 -t 10.000 -i a.ts") && a.contains("-ss 5.000 -t 3.500 -i b.mp4"), "{a}");
        assert!(a.contains("[v0][a0][v1][a1]concat=n=2:v=1:a=1[vc][ac]"), "{a}");
        assert!(a.contains("-map [v0] -map [ao]"), "{a}");
        s.format = Format::Audio;
        assert!(joined(&s).contains("[a0][a1]concat=n=2:v=0:a=1[ac]"));
        s.parts[1].2 = 5.0;
        assert!(args(&s).is_err());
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
    fn vertical_reencode() {
        let mut s = spec();
        s.frame = Frame::Vertical;
        s.size = 1080;
        s.crop_x = 0.25;
        let a = joined(&s);
        assert!(!a.contains("-c copy"));
        assert!(a.contains("crop=min(iw\\,ih*9/16):ih:(iw-min(iw\\,ih*9/16))*0.2500:0"), "{a}");
        assert!(a.contains("scale=1080:1920"), "{a}");
        assert!(a.contains("libx264"));
    }

    #[test]
    fn gif_speed_and_audio() {
        let mut s = spec();
        s.format = Format::Gif;
        s.speed = 0.5;
        let a = joined(&s);
        assert!(a.contains("palettegen") && a.contains("setpts=PTS/0.5000") && a.contains("-loop 0"), "{a}");
        s.format = Format::Audio;
        s.speed = 4.0;
        let a = joined(&s);
        assert!(a.contains("-vn") && a.contains("atempo=2.0,atempo=2.0000"), "{a}");
    }

    #[test]
    fn multi_pov() {
        let mut s = spec();
        s.inputs.push(Input { source: "b.ts".into(), offset: 1.25 });
        s.combine = Combine::Stacked;
        let a = joined(&s);
        assert!(a.contains("-ss 11.250 -t 15.500 -i b.ts"), "{a}");
        assert!(a.contains("vstack=inputs=2"));
        assert!(!s.can_copy() || !a.contains("-c copy"));
        s.combine = Combine::SideBySide;
        assert!(joined(&s).contains("hstack=inputs=2"));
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
