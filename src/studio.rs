//! The clip studio: plays a frozen replay buffer (or a past broadcast) in its
//! own player, lets the user set in/out points on a timeline, frame by frame,
//! with a preview loop, and exports through `clip.rs`.

use crate::clip::{self, ClipFile};
use crate::recorder::Snapshot;
use crate::{App, AppWindow, ClipData, SourceData, api, frame_sink, hls, mpv, open_url, with_app};
use slint::{Image, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const MAX_SOURCES: usize = 12;
const SIZES: [u32; 4] = [0, 1080, 720, 480];
const SPEEDS: [f64; 4] = [0.5, 1.0, 1.5, 2.0];

enum Kind {
    Snapshot { snap: Snapshot },
    Vod { id: String, preview_url: String, export_url: String },
    /// `--demo`: a timeline without video.
    Demo,
}

struct Source {
    /// Stable id (segments refer to it; positions shift when one is discarded).
    id: u64,
    label: String,
    channel: String,
    /// Sources grabbed at the same moment can be combined (multi-POV).
    group: u32,
    kind: Kind,
    duration: f64,
}

pub struct Studio {
    sources: RefCell<Vec<Source>>,
    model: Rc<VecModel<SourceData>>,
    active: Cell<Option<usize>>,
    player: RefCell<Option<mpv::Player>>,
    player_failed: Cell<bool>,
    epoch: Cell<u64>,
    duration: Cell<f64>,
    position: Cell<f64>,
    playing: Cell<bool>,
    in_pt: Cell<f64>,
    out_pt: Cell<f64>,
    looping: Cell<bool>,
    area: Cell<(f32, f32)>,
    job: RefCell<Option<clip::Job>>,
    clips: RefCell<Vec<ClipFile>>,
    clips_model: Rc<VecModel<ClipData>>,
    moments: Cell<u32>,
    /// After loading, set in/out to the last N seconds.
    pending_last: Cell<Option<f64>>,
    /// Ranges to join into one clip: (source id, start, end).
    segments: RefCell<Vec<(u64, f64, f64)>>,
    segments_model: Rc<VecModel<SourceData>>,
    next_id: Cell<u64>,
    /// The player is opening a file; seeks wait for it.
    loading: Cell<bool>,
    seek_on_load: Cell<Option<f64>>,
}

impl Studio {
    pub fn new(ui: &AppWindow) -> Self {
        let model = Rc::new(VecModel::default());
        let clips_model = Rc::new(VecModel::default());
        let segments_model = Rc::new(VecModel::default());
        ui.set_studio_segments(ModelRc::from(segments_model.clone()));
        ui.set_studio_sources(ModelRc::from(model.clone()));
        ui.set_clips(ModelRc::from(clips_model.clone()));
        Self {
            sources: RefCell::new(Vec::new()),
            model,
            active: Cell::new(None),
            player: RefCell::new(None),
            player_failed: Cell::new(false),
            epoch: Cell::new(0),
            duration: Cell::new(0.0),
            position: Cell::new(0.0),
            playing: Cell::new(false),
            in_pt: Cell::new(-1.0),
            out_pt: Cell::new(-1.0),
            looping: Cell::new(false),
            area: Cell::new((640.0, 360.0)),
            job: RefCell::new(None),
            clips: RefCell::new(Vec::new()),
            clips_model,
            moments: Cell::new(0),
            pending_last: Cell::new(None),
            segments: RefCell::new(Vec::new()),
            segments_model,
            next_id: Cell::new(1),
            loading: Cell::new(false),
            seek_on_load: Cell::new(None),
        }
    }
}

/// Local time of day for a unix timestamp: "14:03".
fn clock(t: f64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(t as i64, 0).single().map(|d| d.format("%H:%M").to_string()).unwrap_or_default()
}

// What the layout editor (compose.rs) reads and drives.
impl App {
    pub fn studio_active(&self) -> Option<usize> {
        self.studio.active.get()
    }
    pub fn studio_source_id(&self, i: usize) -> Option<u64> {
        self.studio.sources.borrow().get(i).map(|s| s.id)
    }
    pub fn studio_source_name(&self, id: u64) -> String {
        self.studio.sources.borrow().iter().find(|s| s.id == id).map(|s| s.channel.clone()).unwrap_or_default()
    }
    pub fn studio_snapshot(&self, id: u64) -> Option<Snapshot> {
        self.studio.sources.borrow().iter().find(|s| s.id == id).and_then(|s| match &s.kind {
            Kind::Snapshot { snap } => Some(snap.clone()),
            _ => None,
        })
    }
    /// What a player opens for a source (VODs: the preview quality).
    pub fn studio_source_path(&self, id: u64) -> Option<String> {
        self.studio.sources.borrow().iter().find(|s| s.id == id).and_then(|s| match &s.kind {
            Kind::Snapshot { snap } => Some(snap.path.to_string_lossy().into_owned()),
            Kind::Vod { preview_url, .. } if !preview_url.is_empty() => Some(preview_url.clone()),
            _ => None,
        })
    }
    /// What ffmpeg reads for a source (VODs: the best quality).
    pub fn studio_source_path_export(&self, id: u64) -> Option<String> {
        self.studio.sources.borrow().iter().find(|s| s.id == id).and_then(|s| match &s.kind {
            Kind::Snapshot { snap } => Some(snap.path.to_string_lossy().into_owned()),
            Kind::Vod { export_url, .. } if !export_url.is_empty() => Some(export_url.clone()),
            _ => None,
        })
    }
    /// The other buffers grabbed together with `id` (same Clip press).
    pub fn studio_same_moment(&self, id: u64) -> Vec<u64> {
        let sources = self.studio.sources.borrow();
        let Some(group) = sources.iter().find(|s| s.id == id).map(|s| s.group) else { return vec![] };
        if group == 0 {
            return vec![];
        }
        sources.iter().filter(|s| s.group == group && s.id != id).map(|s| s.id).collect()
    }
    pub fn studio_position(&self) -> f64 {
        self.studio.position.get()
    }
    pub fn studio_playing(&self) -> bool {
        self.studio.playing.get()
    }
    pub fn studio_duration(&self) -> f64 {
        self.studio.duration.get()
    }
    pub fn studio_in(&self) -> f64 {
        self.studio.in_pt.get()
    }
    pub fn studio_out(&self) -> f64 {
        self.studio.out_pt.get()
    }
    pub fn studio_set_main_mute(&self, mute: bool) {
        if let Some(p) = self.studio.player.borrow().as_ref() {
            p.set("mute", if mute { "yes" } else { "no" });
        }
    }
    pub fn studio_set_main_area(&self, w: u32, h: u32) {
        if let Some(p) = self.studio.player.borrow().as_ref() {
            p.set_area(w, h);
        }
    }
    /// Keeps in/out inside [c0, c1] (the part every layer covers).
    pub fn studio_clamp_range(&self, c0: f64, c1: f64) {
        if c1 - c0 < 0.2 {
            return;
        }
        let (a, b) = (self.studio.in_pt.get(), self.studio.out_pt.get());
        if a < 0.0 || b <= a {
            return;
        }
        let len = (b - a).min(c1 - c0);
        let (mut na, mut nb) = (a.max(c0), b.min(c1));
        if nb - na < len - 0.01 {
            // Keep the length: slide back inside.
            if b > c1 {
                na = (c1 - len).max(c0);
                nb = c1;
            } else {
                na = c0;
                nb = (c0 + len).min(c1);
            }
        }
        if (na, nb) != (a, b) {
            self.studio.in_pt.set(na);
            self.studio.out_pt.set(nb);
            self.studio_apply_loop();
            self.studio_sync();
        }
    }

    /// The preview area in physical pixels.
    pub fn studio_area_px(&self) -> (f32, f32) {
        let (w, h) = self.studio.area.get();
        let s = self.scale();
        (w * s, h * s)
    }
}

impl App {
    pub fn studio_start(self: &Rc<Self>) {
        let _ = std::fs::remove_dir_all(crate::config::cache_dir().join("studio"));
        let _ = std::fs::remove_dir_all(crate::config::cache_dir().join("buffer"));
        self.studio_refresh_clips();
        self.studio_options_changed();
    }

    pub fn studio_shutdown(&self) {
        if let Some(j) = self.studio.job.borrow_mut().take() {
            j.cancel();
        }
        self.comp_shutdown();
        self.studio.player.borrow_mut().take();
        let _ = std::fs::remove_dir_all(crate::config::cache_dir().join("studio"));
    }

    pub fn studio_next_moment(&self) -> u32 {
        let m = self.studio.moments.get() + 1;
        self.studio.moments.set(m);
        m
    }

    fn studio_push(&self, mut src: Source) -> usize {
        src.id = self.studio.next_id.get();
        self.studio.next_id.set(src.id + 1);
        let mut sources = self.studio.sources.borrow_mut();
        if sources.len() >= MAX_SOURCES {
            let old = sources.remove(0);
            if let Kind::Snapshot { snap } = &old.kind {
                let _ = std::fs::remove_file(&snap.path);
            }
            self.studio.segments.borrow_mut().retain(|g| g.0 != old.id);
            if let Some(a) = self.studio.active.get() {
                self.studio.active.set(a.checked_sub(1));
            }
        }
        sources.push(src);
        sources.len() - 1
    }

    fn studio_sync_sources(&self) {
        let active = self.studio.active.get();
        let v: Vec<SourceData> = self
            .studio
            .sources
            .borrow()
            .iter()
            .enumerate()
            .map(|(i, s)| SourceData { label: s.label.as_str().into(), active: Some(i) == active })
            .collect();
        self.studio.model.set_vec(v);
    }

    pub fn studio_add_moment(self: &Rc<Self>, moment: u32, snaps: Vec<(String, anyhow::Result<Snapshot>)>, clicked: usize) {
        let mut open = None;
        let mut errors = Vec::new();
        for (k, (name, r)) in snaps.into_iter().enumerate() {
            match r {
                Ok(snap) => {
                    let label = format!("{name} · {} · {}", clock(snap.start_time + snap.duration), api::fmt_duration(snap.duration));
                    let duration = snap.duration;
                    let i = self.studio_push(Source {
                id: 0, label, channel: name, group: moment, kind: Kind::Snapshot { snap }, duration });
                    if k == clicked {
                        open = Some(i);
                    }
                }
                Err(e) => {
                    if k == clicked {
                        errors.push(format!("{name}: {e}"));
                    }
                }
            }
        }
        match open {
            Some(i) => {
                self.studio.pending_last.set(Some(30.0));
                self.studio_activate(i);
                self.ui().set_view(2);
                self.view_changed();
            }
            None => self.toast(&errors.join("; ")),
        }
    }

    pub fn studio_add_demo_moment(self: &Rc<Self>, moment: u32, names: Vec<String>, clicked: usize) {
        let mut open = None;
        for (k, name) in names.into_iter().enumerate() {
            let i = self.studio_push(Source {
                id: 0,
                label: format!("{name} · 2:00"),
                channel: name,
                group: moment,
                kind: Kind::Demo,
                duration: 120.0,
            });
            if k == clicked {
                open = Some(i);
            }
        }
        if let Some(i) = open {
            self.studio.pending_last.set(Some(30.0));
            self.studio_activate(i);
            self.ui().set_view(2);
            self.view_changed();
        }
    }

    pub fn studio_open_vod(self: &Rc<Self>, id: String, title: String, channel: String) {
        let existing = self.studio.sources.borrow().iter().position(|s| matches!(&s.kind, Kind::Vod { id: x, .. } if *x == id));
        if let Some(i) = existing {
            self.studio_activate(i);
            self.ui().set_view(2);
            self.view_changed();
            return;
        }
        let label = format!("{channel} · past broadcast");
        let demo = self.demo();
        let i = self.studio_push(Source {
                id: 0,
            label,
            channel: if title.is_empty() { channel } else { title },
            group: 0,
            kind: if demo { Kind::Demo } else { Kind::Vod { id: id.clone(), preview_url: String::new(), export_url: String::new() } },
            duration: if demo { 3600.0 } else { 0.0 },
        });
        self.studio_activate(i);
        self.ui().set_view(2);
        self.view_changed();
        if demo {
            return;
        }
        let api = self.ctx.api.clone();
        std::thread::spawn(move || {
            let r = api.vod_master(&id).map(|t| {
                let v = hls::parse_master(&t);
                let preview = hls::pick_for_height(&v, 720, 720).map(|v| v.url.clone()).unwrap_or_default();
                let export = hls::best(&v).map(|v| v.url.clone()).unwrap_or_default();
                (preview, export)
            });
            with_app(move |app| app.studio_vod_resolved(id, r));
        });
    }

    fn studio_vod_resolved(self: &Rc<Self>, id: String, r: anyhow::Result<(String, String)>) {
        let idx = self.studio.sources.borrow().iter().position(|s| matches!(&s.kind, Kind::Vod { id: x, .. } if *x == id));
        let Some(i) = idx else { return };
        match r {
            Ok((p, e)) if !p.is_empty() => {
                if let Kind::Vod { preview_url, export_url, .. } = &mut self.studio.sources.borrow_mut()[i].kind {
                    *preview_url = p;
                    *export_url = e;
                }
                if self.studio.active.get() == Some(i) {
                    self.studio_load(i);
                }
            }
            Ok(_) => self.ui().set_studio_status("This broadcast has no playable video".into()),
            Err(e) => self.ui().set_studio_status(format!("Could not open the broadcast: {e}").into()),
        }
    }

    pub fn studio_pick(self: &Rc<Self>, i: usize) {
        if i < self.studio.sources.borrow().len() && self.studio.active.get() != Some(i) {
            self.studio_activate(i);
        }
    }

    fn studio_activate(self: &Rc<Self>, i: usize) {
        self.studio.active.set(Some(i));
        self.studio.epoch.set(self.studio.epoch.get() + 1);
        let ui = self.ui();
        let (title, duration, group, channel) = {
            let s = &self.studio.sources.borrow()[i];
            (s.label.clone(), s.duration, s.group, s.channel.clone())
        };
        ui.set_studio_title(title.into());
        ui.set_studio_has_frame(false);
        ui.set_studio_status("".into());
        self.studio.duration.set(duration);
        self.studio.position.set(0.0);
        self.studio.in_pt.set(-1.0);
        self.studio.out_pt.set(-1.0);
        self.studio.looping.set(false);
        ui.set_studio_name(clip_name(&channel).into());
        let _ = group;
        self.studio_sync_sources();
        self.studio_load(i);
        self.comp_reset();
        self.comp_players();
        if duration > 0.0 {
            self.studio_apply_pending();
        }
        self.studio_sync();
        self.studio_options_changed();
    }

    fn studio_load(self: &Rc<Self>, i: usize) {
        let url = match &self.studio.sources.borrow()[i].kind {
            Kind::Snapshot { snap } => snap.path.to_string_lossy().into_owned(),
            Kind::Vod { preview_url, .. } => preview_url.clone(),
            Kind::Demo => String::new(),
        };
        if url.is_empty() {
            if let Some(p) = self.studio.player.borrow().as_ref() {
                p.stop();
            }
            return;
        }
        self.studio_ensure_player();
        if let Some(p) = self.studio.player.borrow().as_ref() {
            p.set("ab-loop-a", "no");
            p.set("ab-loop-b", "no");
            self.studio.loading.set(true);
            p.load(&url, None, 0.0, true);
            self.studio.playing.set(false);
        }
    }

    fn studio_ensure_player(self: &Rc<Self>) {
        if self.studio.player.borrow().is_some() || self.studio.player_failed.get() {
            return;
        }
        let opts = [("hr-seek", "yes"), ("demuxer-max-back-bytes", "256MiB"), ("keep-open", "always")];
        match mpv::Player::with_options(
            &opts,
            |ev| with_app(move |app| app.studio_event(ev)),
            frame_sink(|app, img| app.studio_frame(img)),
        ) {
            Ok(p) => {
                let (w, h) = self.studio.area.get();
                let s = self.scale();
                p.set_area((w * s) as u32, (h * s) as u32);
                p.set_volume(self.ctx.config.lock().unwrap().volume);
                *self.studio.player.borrow_mut() = Some(p);
            }
            Err(e) => {
                self.studio.player_failed.set(true);
                self.ui().set_studio_status(format!("Video playback unavailable: {e}").into());
            }
        }
    }

    fn studio_frame(&self, img: Image) {
        if let Some(id) = self.studio.active.get().and_then(|i| self.studio_source_id(i)) {
            self.comp_frame(id, img.clone());
        }
        let ui = self.ui();
        let size = img.size();
        if size.height > 0 {
            ui.set_studio_aspect(size.width as f32 / size.height as f32);
        }
        ui.set_studio_frame(img);
        ui.set_studio_has_frame(true);
    }

    fn studio_event(self: &Rc<Self>, ev: mpv::Event) {
        match ev {
            mpv::Event::Position(t) => {
                self.studio.position.set(t);
                self.comp_follow(false);
            }
            mpv::Event::Duration(d) if d > 0.0 => {
                self.studio.duration.set(d);
                if let Some(i) = self.studio.active.get()
                    && let Some(s) = self.studio.sources.borrow_mut().get_mut(i)
                {
                    s.duration = d;
                }
                self.studio_apply_pending();
            }
            mpv::Event::Paused(p) => {
                self.studio.playing.set(!p);
                self.comp_follow(true);
            }
            mpv::Event::Loaded => {
                self.studio.loading.set(false);
                if let Some(t) = self.studio.seek_on_load.take()
                    && let Some(p) = self.studio.player.borrow().as_ref()
                {
                    p.seek(t);
                }
                self.studio_apply_loop();
                self.comp_follow(true);
            }
            mpv::Event::Error(e) => self.ui().set_studio_status(e.into()),
            _ => return,
        }
        self.studio_sync();
    }

    fn studio_apply_pending(self: &Rc<Self>) {
        let d = self.studio.duration.get();
        if let Some(n) = self.studio.pending_last.take()
            && d > 0.0
        {
            self.studio.in_pt.set((d - n).max(0.0));
            self.studio.out_pt.set(d);
            self.studio_seek((d - n).max(0.0));
        }
    }

    fn studio_sync(&self) {
        let ui = self.ui();
        ui.set_studio_duration(self.studio.duration.get() as f32);
        ui.set_studio_position(self.studio.position.get() as f32);
        ui.set_studio_playing(self.studio.playing.get());
        ui.set_studio_in(self.studio.in_pt.get() as f32);
        ui.set_studio_out(self.studio.out_pt.get() as f32);
        ui.set_studio_looping(self.studio.looping.get());
    }

    pub fn studio_seek(self: &Rc<Self>, t: f64) {
        let d = self.studio.duration.get();
        let t = if d > 0.0 { t.clamp(0.0, d) } else { t.max(0.0) };
        self.studio.position.set(t);
        if let Some(p) = self.studio.player.borrow().as_ref() {
            if self.studio.loading.get() {
                self.studio.seek_on_load.set(Some(t));
            } else {
                p.seek(t);
            }
        }
        self.comp_follow(true);
        self.studio_sync();
    }

    pub fn studio_toggle_play(&self) {
        let playing = !self.studio.playing.get();
        match self.studio.player.borrow().as_ref() {
            Some(p) => p.set_paused(!playing),
            None => self.studio.playing.set(playing),
        }
        self.studio.playing.set(playing);
        self.comp_follow(true);
        self.studio_sync();
    }

    pub fn studio_step(&self, dir: i32) {
        if let Some(p) = self.studio.player.borrow().as_ref() {
            p.command(&[if dir < 0 { "frame-back-step" } else { "frame-step" }]);
            self.comp_step(dir);
        } else {
            self.studio.position.set((self.studio.position.get() + dir as f64 / 30.0).max(0.0));
        }
        self.studio_sync();
    }

    pub fn studio_set_in(&self, at: Option<f64>) {
        let t = at.unwrap_or(self.studio.position.get()).max(0.0);
        let out = self.studio.out_pt.get();
        if at.is_some() && out >= 0.0 {
            self.studio.in_pt.set(t.min(out - 0.1).max(0.0));
        } else {
            self.studio.in_pt.set(t);
            if out >= 0.0 && out <= t {
                self.studio.out_pt.set(-1.0);
            }
        }
        self.studio_apply_loop();
        self.studio_sync();
    }

    pub fn studio_set_out(&self, at: Option<f64>) {
        let d = self.studio.duration.get();
        let mut t = at.unwrap_or(self.studio.position.get());
        if d > 0.0 {
            t = t.min(d);
        }
        let inp = self.studio.in_pt.get();
        if at.is_some() && inp >= 0.0 {
            self.studio.out_pt.set(t.max(inp + 0.1));
        } else {
            self.studio.out_pt.set(t);
            if inp < 0.0 || inp >= t {
                self.studio.in_pt.set(0.0);
            }
        }
        self.studio_apply_loop();
        self.studio_sync();
    }

    pub fn studio_toggle_loop(&self) {
        self.studio.looping.set(!self.studio.looping.get());
        self.studio_apply_loop();
        if self.studio.looping.get() && self.studio.in_pt.get() >= 0.0 {
            if let Some(p) = self.studio.player.borrow().as_ref() {
                p.seek(self.studio.in_pt.get());
                p.set_paused(false);
            }
        }
        self.studio_sync();
    }

    fn studio_apply_loop(&self) {
        let player = self.studio.player.borrow();
        let Some(p) = player.as_ref() else { return };
        let (a, b) = (self.studio.in_pt.get(), self.studio.out_pt.get());
        if self.studio.looping.get() && a >= 0.0 && b > a {
            p.set("ab-loop-a", &format!("{a:.3}"));
            p.set("ab-loop-b", &format!("{b:.3}"));
        } else {
            p.set("ab-loop-a", "no");
            p.set("ab-loop-b", "no");
        }
    }

    pub fn studio_last(self: &Rc<Self>, secs: f64) {
        let d = self.studio.duration.get();
        if d <= 0.0 {
            return;
        }
        // For a past broadcast "last" means the 15/30/60 s around the playhead.
        let is_vod = self.studio.active.get().is_some_and(|i| matches!(self.studio.sources.borrow()[i].kind, Kind::Vod { .. }));
        let (c0, c1) = if self.comp_layer_count() > 1 { self.comp_coverage() } else { (0.0, d) };
        let (a, b) = if is_vod {
            let p = self.studio.position.get();
            (p.max(0.0), (p + secs).min(d))
        } else {
            ((c1 - secs).max(c0), c1)
        };
        self.studio.in_pt.set(a);
        self.studio.out_pt.set(b);
        self.studio_apply_loop();
        self.studio_seek(a);
    }

    pub fn studio_area(&self, w: f32, h: f32) {
        self.studio.area.set((w, h));
        if self.comp_layer_count() == 0 {
            let s = self.scale();
            self.studio_set_main_area((w * s) as u32, (h * s) as u32);
        } else {
            self.comp_areas();
        }
    }

    fn studio_spec(&self) -> anyhow::Result<clip::Spec> {
        use anyhow::{anyhow, bail};
        let ui = self.ui();
        let i = self.studio.active.get().ok_or_else(|| anyhow!("Open a grabbed clip first"))?;
        let id = self.studio_source_id(i).ok_or_else(|| anyhow!("Open a grabbed clip first"))?;
        let main = self.studio_source_path_export(id).ok_or_else(|| {
            anyhow!(if self.demo() { "Demo mode: exporting needs a real stream" } else { "This source isn't ready yet" })
        })?;
        let fmt = match ui.get_studio_fmt() {
            1 => clip::Format::WebM,
            2 => clip::Format::Gif,
            3 => clip::Format::Audio,
            _ => clip::Format::Mp4,
        };
        let (start, end) = (self.studio.in_pt.get().max(0.0), self.studio.out_pt.get());
        let size = SIZES[(ui.get_studio_size().max(0) as usize).min(3)];
        let mut spec = clip::Spec {
            source: main,
            start,
            end,
            format: fmt,
            fast: ui.get_studio_cut() == 0,
            size,
            speed: SPEEDS[(ui.get_studio_speed().max(0) as usize).min(3)],
            parts: Vec::new(),
            compose: None,
            out: Default::default(),
        };
        // Joined segments (single layer).
        for &(sid, a, b) in self.studio.segments.borrow().iter() {
            let path = self.studio_source_path_export(sid).ok_or_else(|| anyhow!("A segment's source isn't ready yet"))?;
            spec.parts.push((path, a, b));
        }
        if !self.comp_is_plain() || !spec.parts.is_empty() {
            if spec.parts.is_empty() {
                // Layers must all have picture for the whole range.
                let (c0, c1) = self.comp_coverage();
                if self.comp_layer_count() > 1 && (start < c0 - 0.3 || end > c1 + 0.3) {
                    bail!("Some layers' buffers don't cover {}–{}; keep in/out inside the lit part of the timeline", api::fmt_duration(start), api::fmt_duration(end));
                }
            }
            spec.compose = Some(self.comp_spec(start, size)?);
        }
        let name = ui.get_studio_name().to_string();
        spec.out = clip::unique_path(&clip::clips_dir(), &name, spec.extension());
        Ok(spec)
    }

    pub fn studio_options_changed(&self) {
        let ui = self.ui();
        let can_copy = ui.get_studio_fmt() == 0
            && self.comp_is_plain()
            && ui.get_studio_size() == 0
            && ui.get_studio_speed() == 1
            && self.studio.segments.borrow().is_empty();
        ui.set_studio_multi_layer(self.comp_layer_count() > 1);
        ui.set_studio_can_copy(can_copy);
        if !can_copy && ui.get_studio_cut() == 0 {
            ui.set_studio_cut(1);
        }
    }

    pub fn studio_export(self: &Rc<Self>) {
        let ui = self.ui();
        if self.studio.job.borrow().is_some() {
            return;
        }
        let has_segments = !self.studio.segments.borrow().is_empty();
        if !has_segments && (self.studio.in_pt.get() < 0.0 || self.studio.out_pt.get() <= self.studio.in_pt.get()) {
            ui.set_studio_status("Set an in and an out point first (I and O)".into());
            return;
        }
        let spec = match self.studio_spec() {
            Ok(s) => s,
            Err(e) => {
                ui.set_studio_status(format!("{e}").into());
                return;
            }
        };
        let name = spec.out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        ui.set_studio_progress(0.0);
        ui.set_studio_status(format!("Exporting {name}…").into());
        let started = clip::export(
            spec,
            |f| with_app(move |app| app.ui().set_studio_progress(f)),
            move |r| {
                with_app(move |app| {
                    app.studio.job.borrow_mut().take();
                    let ui = app.ui();
                    ui.set_studio_progress(-1.0);
                    match r {
                        Ok(path) => {
                            ui.set_studio_status(format!("Saved {}", path.file_name().unwrap_or_default().to_string_lossy()).into());
                            app.studio_refresh_clips();
                        }
                        Err(e) => ui.set_studio_status(format!("{e}").into()),
                    }
                })
            },
        );
        match started {
            Ok(job) => *self.studio.job.borrow_mut() = Some(job),
            Err(e) => {
                ui.set_studio_progress(-1.0);
                ui.set_studio_status(format!("{e}").into());
            }
        }
    }

    fn studio_sync_segments(&self) {
        let sources = self.studio.sources.borrow();
        let segs = self.studio.segments.borrow();
        let multi_source = segs.iter().any(|g| g.0 != segs[0].0);
        let v: Vec<SourceData> = segs
            .iter()
            .enumerate()
            .map(|(k, &(id, a, b))| {
                let who = sources.iter().find(|s| s.id == id).map(|s| s.channel.clone()).unwrap_or_default();
                SourceData {
                    label: format!(
                        "{}. {}{}–{} ({:.1} s)",
                        k + 1,
                        if multi_source { format!("{who} ") } else { String::new() },
                        api::fmt_duration(a),
                        api::fmt_duration(b),
                        b - a
                    )
                    .into(),
                    active: false,
                }
            })
            .collect();
        let total: f64 = segs.iter().map(|g| g.2 - g.1).sum();
        drop((sources, segs));
        let n = v.len();
        self.studio.segments_model.set_vec(v);
        self.ui().set_studio_segments_total(
            if n == 0 { "".into() } else { format!("{n} segment{} joined · {:.1} s", if n == 1 { "" } else { "s" }, total).into() },
        );
        self.studio_options_changed();
    }

    /// Adds the current in/out range as the next segment of a joined clip.
    pub fn studio_add_segment(&self) {
        if self.comp_layer_count() > 1 {
            self.ui().set_studio_status("Joined segments use one layer: remove the extra layers (or export this range as is)".into());
            return;
        }
        let (a, b) = (self.studio.in_pt.get(), self.studio.out_pt.get());
        let Some(id) = self.studio.active.get().and_then(|i| self.studio.sources.borrow().get(i).map(|s| s.id)) else { return };
        if a < 0.0 || b <= a {
            self.ui().set_studio_status("Set an in and an out point first (I and O), then add it".into());
            return;
        }
        self.studio.segments.borrow_mut().push((id, a, b));
        self.ui().set_studio_status("".into());
        self.studio_sync_segments();
    }

    pub fn studio_remove_segment(&self, k: usize) {
        if k < self.studio.segments.borrow().len() {
            self.studio.segments.borrow_mut().remove(k);
            self.studio_sync_segments();
        }
    }

    /// Shows a segment again: its source, with in/out on its range.
    pub fn studio_pick_segment(self: &Rc<Self>, k: usize) {
        let Some((id, a, b)) = self.studio.segments.borrow().get(k).copied() else { return };
        let Some(i) = self.studio.sources.borrow().iter().position(|s| s.id == id) else { return };
        if self.studio.active.get() != Some(i) {
            self.studio_activate(i);
        }
        self.studio.in_pt.set(a);
        self.studio.out_pt.set(b);
        self.studio_apply_loop();
        self.studio_seek(a);
    }

    /// Forgets the in/out selection.
    pub fn studio_clear(&self) {
        self.studio.in_pt.set(-1.0);
        self.studio.out_pt.set(-1.0);
        self.studio.looping.set(false);
        self.studio_apply_loop();
        self.studio_sync();
    }

    /// Throws away a grabbed buffer (or closes a broadcast) and its segments.
    pub fn studio_discard(self: &Rc<Self>, i: usize) {
        if i >= self.studio.sources.borrow().len() {
            return;
        }
        let old = self.studio.sources.borrow_mut().remove(i);
        if let Kind::Snapshot { snap } = &old.kind {
            let _ = std::fs::remove_file(&snap.path);
        }
        self.studio.segments.borrow_mut().retain(|g| g.0 != old.id);
        self.studio_sync_segments();
        self.comp_forget_source(old.id);
        let n = self.studio.sources.borrow().len();
        match self.studio.active.get() {
            Some(a) if a == i => {
                if n > 0 {
                    self.studio_activate(i.min(n - 1));
                } else {
                    self.studio.active.set(None);
                    if let Some(p) = self.studio.player.borrow().as_ref() {
                        p.stop();
                    }
                    let ui = self.ui();
                    ui.set_studio_title("".into());
                    ui.set_studio_has_frame(false);
                    self.studio.duration.set(0.0);
                    self.studio.position.set(0.0);
                    self.studio_clear();
                    self.studio_sync_sources();
                }
            }
            Some(a) if a > i => {
                self.studio.active.set(Some(a - 1));
                self.studio_sync_sources();
            }
            _ => self.studio_sync_sources(),
        }
    }

    /// Leaves the studio for the streams (or browsing, with none open).
    pub fn studio_back(self: &Rc<Self>) {
        if let Some(p) = self.studio.player.borrow().as_ref() {
            p.set_paused(true);
        }
        self.ui().set_view(if self.mv.is_empty() { 0 } else { 1 });
        self.view_changed();
    }

    pub fn studio_cancel(&self) {
        if let Some(j) = self.studio.job.borrow().as_ref() {
            j.cancel();
        }
    }

    pub fn studio_refresh_clips(&self) {
        let clips = clip::library(&clip::clips_dir());
        self.studio.clips_model.set_vec(
            clips.iter().map(|c| ClipData { name: c.name.as_str().into(), meta: c.meta.as_str().into() }).collect::<Vec<_>>(),
        );
        *self.studio.clips.borrow_mut() = clips;
    }

    pub fn clip_open(&self, i: usize) {
        if let Some(c) = self.studio.clips.borrow().get(i) {
            open_url(&c.path.to_string_lossy());
        }
    }

    pub fn clip_reveal(&self, i: usize) {
        if let Some(c) = self.studio.clips.borrow().get(i) {
            clip::reveal(&c.path);
        }
    }
}

/// A default clip name: channel and the time.
fn clip_name(channel: &str) -> String {
    let short: String = channel.chars().take(40).collect();
    format!("{short} {}", chrono::Local::now().format("%Y-%m-%d %H-%M-%S"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(clock(0.0).len(), 5);
        assert!(clip_name("PGL").starts_with("PGL "));
    }
}
