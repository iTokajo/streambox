//! Replay buffer: while a pane plays, this keeps the last few minutes of its
//! stream on disk (2-second MPEG-TS segments straight from Twitch's CDN, at
//! the recording quality, independent of what the pane shows). Ad segments
//! are skipped. A snapshot concatenates the segments into one .ts file the
//! clip studio opens; MPEG-TS can be joined byte for byte.

use crate::api::Client;
use crate::hls;
use anyhow::{Result, anyhow};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub struct SegFile {
    /// The init segment this piece needs first (fragmented MP4), if any.
    pub init: Option<PathBuf>,
    pub duration: f64,
    pub path: PathBuf,
    /// Wall-clock start (unix seconds).
    pub time: f64,
}

/// A frozen copy of a buffer, for the studio.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub path: PathBuf,
    pub duration: f64,
    /// Wall-clock time of the snapshot's first frame (unix seconds), to line
    /// up two channels' snapshots for multi-POV clips.
    pub start_time: f64,
    /// Resolution label of the recording ("1080p60").
    pub quality: String,
    /// (time in the file, wall-clock time, length) per recorded piece. Ad
    /// breaks are cut out, so file time and wall time drift apart at gaps;
    /// lining up two channels goes through this map.
    pub timeline: Vec<(f64, f64, f64)>,
}

impl Snapshot {
    /// Wall-clock time of a moment in the file.
    pub fn file_to_wall(&self, t: f64) -> f64 {
        let seg = self.timeline.iter().rev().find(|s| s.0 <= t).or(self.timeline.first());
        match seg {
            Some(&(f, w, _)) => w + (t - f),
            None => self.start_time + t,
        }
    }

    /// Where a wall-clock moment is in the file (None if it isn't recorded,
    /// e.g. inside an ad break or outside the buffer).
    pub fn wall_to_file(&self, w: f64) -> Option<f64> {
        // The piece that starts at or before `w`; timestamps and listed lengths
        // differ by milliseconds, so only a real gap (ad break) counts as missing.
        let &(f, sw, d) = self.timeline.iter().rev().find(|s| s.1 <= w + 0.05)?;
        if w > sw + d + 0.5 {
            return None;
        }
        Some(f + (w - sw).clamp(0.0, d))
    }

    /// Like `wall_to_file`, but before the buffer is 0, after it is the end,
    /// and inside a gap is where recording resumed.
    pub fn wall_to_file_near(&self, w: f64) -> f64 {
        if let Some(t) = self.wall_to_file(w) {
            return t;
        }
        match self.timeline.iter().find(|s| s.1 > w) {
            Some(s) => s.0,
            None => self.timeline.last().map_or(self.duration, |s| s.0 + s.2),
        }
    }

    /// The wall-clock span covered.
    pub fn wall_range(&self) -> (f64, f64) {
        match (self.timeline.first(), self.timeline.last()) {
            (Some(a), Some(b)) => (a.1, b.1 + b.2),
            _ => (self.start_time, self.start_time + self.duration),
        }
    }
}

struct State {
    stop: AtomicBool,
    max_secs: AtomicU32,
    segs: Mutex<VecDeque<SegFile>>,
    status: Mutex<String>,
    quality: Mutex<String>,
    dir: PathBuf,
}

pub struct Recorder {
    state: Arc<State>,
}

/// Which variant to record: "source", "720", "480".
pub fn pick_variant<'a>(variants: &'a [hls::Variant], quality: &str) -> Option<&'a hls::Variant> {
    match quality.parse::<u32>() {
        Ok(h) => hls::pick_for_height(variants, h, h),
        Err(_) => hls::best(variants),
    }
}

impl Recorder {
    /// Starts recording `login` into `dir` (emptied first), keeping `max_secs`.
    pub fn start(api: Arc<Client>, login: String, quality: String, max_secs: u32, dir: PathBuf) -> Self {
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let state = Arc::new(State {
            stop: AtomicBool::new(false),
            max_secs: AtomicU32::new(max_secs.max(10)),
            segs: Mutex::new(VecDeque::new()),
            status: Mutex::new("starting".into()),
            quality: Mutex::new(String::new()),
            dir,
        });
        let st = state.clone();
        let _ = std::thread::Builder::new().name(format!("rec-{login}")).spawn(move || run(&api, &login, &quality, &st));
        Self { state }
    }

    pub fn set_max_secs(&self, secs: u32) {
        self.state.max_secs.store(secs.max(10), Ordering::Relaxed);
    }

    /// Seconds of stream currently held.
    pub fn buffered(&self) -> f64 {
        self.state.segs.lock().unwrap().iter().map(|s| s.duration).sum()
    }

    pub fn status(&self) -> String {
        self.state.status.lock().unwrap().clone()
    }

    /// A handle that can take snapshots from another thread.
    pub fn snapshotter(&self) -> Snapshotter {
        Snapshotter(self.state.clone())
    }
}

/// Takes snapshots of a recorder's buffer (safe to move to a worker thread).
pub struct Snapshotter(Arc<State>);

impl Snapshotter {
    /// Joins the buffer into a file `stem` + ".ts" (MPEG-TS streams) or ".mp4"
    /// (fragmented MP4, with its init segment in front). Fails if nothing is
    /// buffered yet.
    pub fn snapshot(&self, stem: &Path) -> Result<Snapshot> {
        let mut segs: Vec<SegFile> = self.0.segs.lock().unwrap().iter().cloned().collect();
        // Fragments only play after their own init segment: keep the newest run
        // that shares one (the stream's format can change after an ad break).
        if let Some(last) = segs.last().map(|s| s.init.clone()) {
            let keep_from = segs.iter().rposition(|s| s.init != last).map_or(0, |i| i + 1);
            segs.drain(..keep_from);
        }
        if segs.is_empty() {
            return Err(anyhow!("Nothing recorded yet: the buffer fills while the stream plays"));
        }
        let fmp4 = segs[0].init.is_some();
        let out = stem.with_extension(if fmp4 { "mp4" } else { "ts" });
        if fmp4 {
            // Fragments keep the broadcast's clock (hours in); a stream-copy
            // remux gives a plain MP4 that starts at 0 for the timeline.
            let raw = stem.with_extension("raw.mp4");
            write_joined(&segs, &raw)?;
            let remuxed = crate::clip::ffmpeg_path().is_some_and(|ff| {
                let mut cmd = std::process::Command::new(ff);
                cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-nostdin", "-i"])
                    .arg(&raw)
                    .args(["-map", "0", "-c", "copy"])
                    .arg(&out)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x0800_0000);
                }
                cmd.status().is_ok_and(|s| s.success())
            });
            if remuxed {
                let _ = std::fs::remove_file(&raw);
            } else {
                std::fs::rename(&raw, &out)?;
            }
        } else {
            write_joined(&segs, &out)?;
        }
        let mut file_t = 0.0;
        let timeline = segs
            .iter()
            .map(|s| {
                let e = (file_t, s.time, s.duration);
                file_t += s.duration;
                e
            })
            .collect();
        Ok(Snapshot {
            timeline,
            path: out,
            duration: segs.iter().map(|s| s.duration).sum(),
            start_time: segs[0].time,
            quality: self.0.quality.lock().unwrap().clone(),
        })
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Relaxed);
        // The thread removes the folder when it sees the flag; do it here too
        // in case it is blocked on the network.
        let dir = self.state.dir.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(3));
            let _ = std::fs::remove_dir_all(dir);
        });
    }
}

pub fn write_joined(segs: &[SegFile], out: &Path) -> Result<()> {
    use std::io::Write;
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut f = std::io::BufWriter::new(std::fs::File::create(out)?);
    if let Some(init) = segs.first().and_then(|s| s.init.as_ref()) {
        f.write_all(&std::fs::read(init)?)?;
    }
    for s in segs {
        // A segment trimmed away meanwhile is skipped rather than failing the clip.
        if let Ok(bytes) = std::fs::read(&s.path) {
            f.write_all(&bytes)?;
        }
    }
    f.flush()?;
    Ok(())
}

fn run(api: &Client, login: &str, quality: &str, st: &State) {
    let mut media_url = String::new();
    let mut last_seq: Option<u64> = None;
    let mut last_time = 0.0f64;
    let mut failures = 0u32;
    let mut resolved_at = Instant::now();
    // Init segments already on disk, by URL.
    let mut inits: Vec<(String, PathBuf)> = Vec::new();
    while !st.stop.load(Ordering::Relaxed) {
        // (Re)resolve the variant: at start, after errors, and every 15 minutes
        // (playlist URLs carry an expiring token).
        if media_url.is_empty() || resolved_at.elapsed() > Duration::from_secs(900) {
            match api.live_master(login) {
                Ok(text) => {
                    let variants = hls::parse_master(&text);
                    match pick_variant(&variants, quality) {
                        Some(v) => {
                            media_url = v.url.clone();
                            *st.quality.lock().unwrap() = v.label();
                            resolved_at = Instant::now();
                        }
                        None => set_status(st, "no video variant"),
                    }
                }
                Err(e) => {
                    set_status(st, &format!("{e}"));
                    sleep_unless_stopped(st, 10);
                    continue;
                }
            }
        }
        let pl = match api.get_text(&media_url) {
            Ok(t) => {
                failures = 0;
                hls::parse_media(&t)
            }
            Err(e) => {
                failures += 1;
                set_status(st, &format!("{e}"));
                if failures >= 2 {
                    media_url.clear();
                }
                sleep_unless_stopped(st, 3);
                continue;
            }
        };
        let mut skipped_ad = false;
        for seg in &pl.segments {
            if st.stop.load(Ordering::Relaxed) {
                break;
            }
            if last_seq.is_some_and(|l| seg.seq <= l) {
                continue;
            }
            // First poll: start near the live edge, not the whole window.
            if last_seq.is_none() && seg.seq + 3 < pl.segments.last().map_or(0, |s| s.seq) {
                continue;
            }
            last_seq = Some(seg.seq);
            if seg.ad {
                skipped_ad = true;
                continue;
            }
            let init = match &seg.map {
                None => None,
                Some(url) => match inits.iter().find(|(u, _)| u == url) {
                    Some((_, p)) => Some(p.clone()),
                    None => match api.get_bytes(url) {
                        Ok(bytes) => {
                            let p = st.dir.join(format!("init-{}.mp4", inits.len()));
                            if std::fs::write(&p, bytes).is_err() {
                                continue;
                            }
                            inits.push((url.clone(), p.clone()));
                            Some(p)
                        }
                        Err(e) => {
                            set_status(st, &format!("init segment: {e}"));
                            continue;
                        }
                    },
                },
            };
            match api.get_bytes(&seg.url) {
                Ok(bytes) => {
                    let path = st.dir.join(format!("{:012}.seg", seg.seq));
                    if std::fs::write(&path, bytes).is_err() {
                        continue;
                    }
                    let time = seg.time.unwrap_or(if last_time > 0.0 { last_time } else { now() });
                    last_time = time + seg.duration;
                    let mut segs = st.segs.lock().unwrap();
                    segs.push_back(SegFile { init, duration: seg.duration, path, time });
                    let max = st.max_secs.load(Ordering::Relaxed) as f64;
                    while segs.iter().map(|s| s.duration).sum::<f64>() > max && segs.len() > 1 {
                        if let Some(old) = segs.pop_front() {
                            let _ = std::fs::remove_file(old.path);
                        }
                    }
                }
                Err(e) => set_status(st, &format!("segment: {e}")),
            }
        }
        set_status(st, if skipped_ad { "ad break skipped" } else { "recording" });
        if pl.ended {
            set_status(st, "stream ended");
            sleep_unless_stopped(st, 10);
            media_url.clear();
            continue;
        }
        // Poll at about half the segment length.
        sleep_unless_stopped(st, 1);
    }
    let _ = std::fs::remove_dir_all(&st.dir);
}

fn set_status(st: &State, s: &str) {
    *st.status.lock().unwrap() = s.to_string();
}

fn sleep_unless_stopped(st: &State, secs: u64) {
    for _ in 0..secs * 4 {
        if st.stop.load(Ordering::Relaxed) {
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_segments_in_order() {
        let dir = std::env::temp_dir().join(format!("streambox-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut segs = Vec::new();
        for i in 0..3u64 {
            let p = dir.join(format!("{i}.ts"));
            std::fs::write(&p, [i as u8; 188]).unwrap();
            segs.push(SegFile { init: None, duration: 2.0, path: p, time: i as f64 * 2.0 });
        }
        let out = dir.join("out.ts");
        write_joined(&segs, &out).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        assert_eq!(bytes.len(), 3 * 188);
        assert_eq!(bytes[188 * 2], 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wall_clock_map_with_ad_gap() {
        // 0–4 s recorded, then a 30 s ad break skipped, then 4 more seconds.
        let snap = Snapshot {
            path: "x".into(),
            duration: 8.0,
            start_time: 1000.0,
            quality: String::new(),
            timeline: vec![(0.0, 1000.0, 2.0), (2.0, 1002.0, 2.0), (4.0, 1034.0, 2.0), (6.0, 1036.0, 2.0)],
        };
        assert_eq!(snap.file_to_wall(1.0), 1001.0);
        assert_eq!(snap.file_to_wall(5.0), 1035.0);
        assert_eq!(snap.wall_to_file(1035.0), Some(5.0));
        assert_eq!(snap.wall_to_file(1020.0), None); // inside the ad break
        assert!((snap.wall_to_file(1002.03).unwrap() - 2.03).abs() < 1e-9); // a few ms between pieces
        assert_eq!(snap.wall_to_file_near(1020.0), 4.0);
        assert_eq!(snap.wall_to_file_near(900.0), 0.0);
        assert_eq!(snap.wall_to_file_near(2000.0), 8.0);
        assert_eq!(snap.wall_range(), (1000.0, 1038.0));
    }

    #[test]
    fn puts_init_segment_first() {
        let dir = std::env::temp_dir().join(format!("streambox-test-init-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let init = dir.join("init.mp4");
        std::fs::write(&init, b"INIT").unwrap();
        let a = dir.join("a.seg");
        std::fs::write(&a, b"AAAA").unwrap();
        let segs = vec![SegFile { init: Some(init), duration: 2.0, path: a, time: 0.0 }];
        let out = dir.join("out.mp4");
        write_joined(&segs, &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"INITAAAA");
        let _ = std::fs::remove_dir_all(dir);
    }
}
