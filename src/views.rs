//! The multi-view: up to four live streams, each with its own libmpv player
//! and replay buffer. Exactly one pane is heard (the "audio focus"); the rest
//! are muted. Each pane plays the smallest quality that fills it, so four
//! small panes don't each decode 1080p60. Read-only chat follows the pane
//! you hear.

use crate::recorder::Recorder;
use crate::{App, AppWindow, ChatLine, PaneData, api, chat, frame_sink, hls, mpv, with_app};
use slint::{Color, Image, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

pub const MAX_PANES: usize = 4;
const MAX_CHAT: usize = 200;

pub struct Pane {
    id: u64,
    pub login: String,
    pub name: String,
    info: api::ChannelInfo,
    player: Option<mpv::Player>,
    pub recorder: Option<Recorder>,
    variants: Vec<hls::Variant>,
    playing_height: u32,
    quality: String,
    area: (f32, f32),
    area_changed: Instant,
    paused: bool,
    volume: f32,
    status: String,
    retry_at: Option<Instant>,
    resolving: bool,
    player_failed: bool,
    /// Signed in: the user's channel points here, and what watch reports need.
    points: Option<u64>,
    ids: Option<api::StreamIds>,
    points_busy: bool,
}

pub struct MultiView {
    pub panes: RefCell<Vec<Pane>>,
    model: Rc<VecModel<PaneData>>,
    focus: Cell<Option<usize>>,
    last_focus: Cell<Option<usize>>,
    next_id: Cell<u64>,
    chat: RefCell<Option<chat::Chat>>,
    chat_model: Rc<VecModel<ChatLine>>,
    chat_login: RefCell<String>,
    demo_chat: Cell<usize>,
    hidden: Cell<bool>,
    /// When watch time was last reported.
    last_watch: Cell<Instant>,
}

impl MultiView {
    pub fn new(ui: &AppWindow) -> Self {
        let model = Rc::new(VecModel::default());
        let chat_model = Rc::new(VecModel::default());
        ui.set_panes(ModelRc::from(model.clone()));
        ui.set_chat(ModelRc::from(chat_model.clone()));
        ui.set_chat_title("Chat".into());
        Self {
            panes: RefCell::new(Vec::new()),
            model,
            focus: Cell::new(None),
            last_focus: Cell::new(None),
            next_id: Cell::new(1),
            chat: RefCell::new(None),
            chat_model,
            chat_login: RefCell::new(String::new()),
            demo_chat: Cell::new(0),
            hidden: Cell::new(false),
            last_watch: Cell::new(Instant::now()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.panes.borrow().is_empty()
    }

    fn index_of(&self, id: u64) -> Option<usize> {
        self.panes.borrow().iter().position(|p| p.id == id)
    }
}

/// Twitch's default name colors, for chatters who never picked one.
const DEFAULT_COLORS: [u32; 15] = [
    0xFF0000, 0x0000FF, 0x00FF00, 0xB22222, 0xFF7F50, 0x9ACD32, 0xFF4500, 0x2E8B57, 0xDAA520, 0xD2691E, 0x5F9EA0,
    0x1E90FF, 0xFF69B4, 0x8A2BE2, 0x00FF7F,
];

fn name_color(name: &str, color: &str) -> Color {
    let hex = color.trim_start_matches('#');
    let rgb = u32::from_str_radix(hex, 16).ok().filter(|_| hex.len() == 6).unwrap_or_else(|| {
        let h = name.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
        DEFAULT_COLORS[h as usize % DEFAULT_COLORS.len()]
    });
    let (r, g, b) = ((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8);
    // Lift very dark colors so they stay readable on the dark panel.
    let lum = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
    if lum < 70.0 {
        let lift = |c: u8| (c as f32 + (255.0 - c as f32) * 0.5) as u8;
        Color::from_rgb_u8(lift(r), lift(g), lift(b))
    } else {
        Color::from_rgb_u8(r, g, b)
    }
}

fn mmss(secs: f64) -> String {
    let t = secs.max(0.0) as u64;
    format!("{}:{:02}", t / 60, t % 60)
}

impl App {
    fn pane_data(&self, i: usize) -> Option<PaneData> {
        let panes = self.mv.panes.borrow();
        let p = panes.get(i)?;
        let old = self.mv.model.row_data(i).unwrap_or_default();
        let buffer = match &p.recorder {
            Some(r) => {
                let secs = r.buffered();
                let st = r.status();
                if secs > 0.0 {
                    format!("● {} buffer{}", mmss(secs), if st == "ad break skipped" { " · ad skipped" } else { "" })
                } else {
                    format!("● buffer {st}")
                }
            }
            None if self.ctx.config.lock().unwrap().record_quality == "off" => "buffer off".into(),
            None => String::new(),
        };
        Some(PaneData {
            name: if p.name.is_empty() { p.login.clone() } else { p.name.clone() }.into(),
            title: p.info.title.as_str().into(),
            game: p.info.game.as_str().into(),
            quality: p.quality.as_str().into(),
            status: p.status.as_str().into(),
            frame: old.frame,
            has_frame: old.has_frame,
            audio: self.mv.focus.get() == Some(i),
            paused: p.paused,
            volume: p.volume,
            buffer: buffer.into(),
            viewers: if p.info.viewers > 0 { format!("{} viewers", api::fmt_count(p.info.viewers)) } else { String::new() }.into(),
            points: p.points.map(|b| api::fmt_count(b)).unwrap_or_default().into(),
        })
    }

    fn mv_refresh(&self, i: usize) {
        if let Some(d) = self.pane_data(i) {
            self.mv.model.set_row_data(i, d);
        }
    }

    fn mv_refresh_all(&self) {
        for i in 0..self.mv.model.row_count() {
            self.mv_refresh(i);
        }
    }

    pub fn mv_start(self: &Rc<Self>) {
        if self.demo() {
            return;
        }
        *self.mv.chat.borrow_mut() = Some(chat::Chat::start(|ev| with_app(move |app| app.chat_event(ev))));
    }

    pub fn mv_shutdown(&self) {
        self.mv.chat.borrow_mut().take();
        // Dropping the players stops mpv; dropping recorders removes their buffers.
        self.mv.panes.borrow_mut().clear();
    }

    pub fn mv_save(&self) {
        let ui = self.ui();
        let mut c = self.ctx.config.lock().unwrap();
        c.panes = self.mv.panes.borrow().iter().map(|p| p.login.clone()).collect();
        c.layout = ui.get_layout();
        c.chat_visible = ui.get_chat_visible();
        c.save();
    }

    pub fn add_pane(self: &Rc<Self>, input: &str) {
        // Several names at once: "a b, c".
        let names: Vec<&str> = input.split([' ', ',', ';', '\n']).filter(|s| !s.trim().is_empty()).collect();
        if names.len() > 1 {
            for n in names {
                self.add_pane(n);
            }
            return;
        }
        let login = input.trim().trim_start_matches('@').to_lowercase();
        let login = login.rsplit('/').next().unwrap_or(&login).to_string();
        if login.is_empty() {
            return;
        }
        if let Some(i) = self.mv.panes.borrow().iter().position(|p| p.login == login) {
            self.mv.focus.set(Some(i));
            self.mv_apply_audio();
            self.toast(&format!("{login} is already in the multi-view"));
            return;
        }
        if self.mv.panes.borrow().len() >= MAX_PANES {
            self.toast("The multi-view holds 4 streams: close one first");
            return;
        }
        let id = self.mv.next_id.get();
        self.mv.next_id.set(id + 1);
        let volume = self.ctx.config.lock().unwrap().volume;
        self.mv.panes.borrow_mut().push(Pane {
            id,
            login: login.clone(),
            name: String::new(),
            info: Default::default(),
            player: None,
            recorder: None,
            variants: Vec::new(),
            playing_height: 0,
            quality: String::new(),
            area: (0.0, 0.0),
            area_changed: Instant::now(),
            paused: false,
            volume,
            status: "Loading…".into(),
            retry_at: None,
            resolving: false,
            player_failed: false,
            points: None,
            ids: None,
            points_busy: false,
        });
        self.mv.model.push(PaneData::default());
        let n = self.mv.panes.borrow().len();
        if self.mv.focus.get().is_none() {
            self.mv.focus.set(Some(n - 1));
        }
        self.mv_refresh(n - 1);
        self.mv_apply_audio();
        self.pane_resolve(id);
        self.mv_save();
        if self.ui().get_view() != 1 {
            self.toast(&format!("Added {login} to the multi-view ({n}/{MAX_PANES})"));
        }
    }

    fn pane_resolve(self: &Rc<Self>, id: u64) {
        let Some(i) = self.mv.index_of(id) else { return };
        let login = {
            let mut panes = self.mv.panes.borrow_mut();
            let p = &mut panes[i];
            if p.resolving {
                return;
            }
            p.resolving = true;
            p.retry_at = None;
            p.login.clone()
        };
        let api = self.ctx.api.clone();
        std::thread::spawn(move || {
            let info = api.channel_info(&login);
            let master = match &info {
                Ok(i) if i.live && !api.is_demo() => api.live_master(&login).map(Some),
                _ => Ok(None),
            };
            with_app(move |app| app.pane_resolved(id, info, master));
        });
    }

    fn pane_resolved(
        self: &Rc<Self>,
        id: u64,
        info: anyhow::Result<api::ChannelInfo>,
        master: anyhow::Result<Option<String>>,
    ) {
        let Some(i) = self.mv.index_of(id) else { return };
        let demo = self.demo();
        let (quality, buffer_secs) = {
            let c = self.ctx.config.lock().unwrap();
            (c.record_quality.clone(), c.buffer_secs)
        };
        {
            let mut panes = self.mv.panes.borrow_mut();
            let p = &mut panes[i];
            p.resolving = false;
            match (info, master) {
                (Err(e), _) | (_, Err(e)) => {
                    p.status = format!("{e}");
                    p.retry_at = Some(Instant::now() + Duration::from_secs(20));
                }
                (Ok(info), Ok(master)) => {
                    p.name = info.display_name.clone();
                    let live = info.live;
                    p.info = info;
                    if !live {
                        p.status = "Offline. Checking again every 30 s.".into();
                        p.retry_at = Some(Instant::now() + Duration::from_secs(30));
                        p.recorder = None;
                    } else if demo {
                        p.status = "Demo mode: no video".into();
                        p.quality = "720p60".into();
                    } else {
                        p.variants = master.as_deref().map(hls::parse_master).unwrap_or_default();
                        p.playing_height = 0;
                        p.status = "Connecting…".into();
                        if p.recorder.is_none() && quality != "off" {
                            let dir = crate::config::cache_dir().join("buffer").join(format!("{}-{}", std::process::id(), p.id));
                            p.recorder = Some(Recorder::start(self.ctx.api.clone(), p.login.clone(), quality.clone(), buffer_secs, dir));
                        }
                    }
                }
            }
        }
        if !demo {
            self.pane_ensure_player(i);
            self.pane_pick_quality(i, true);
        }
        self.mv_apply_audio();
        self.mv_refresh(i);
    }

    fn pane_ensure_player(self: &Rc<Self>, i: usize) {
        let mut panes = self.mv.panes.borrow_mut();
        let p = &mut panes[i];
        if p.player.is_some() || p.player_failed || p.variants.is_empty() {
            return;
        }
        let id = p.id;
        let opts = [
            ("demuxer-max-bytes", "48MiB"),
            ("demuxer-max-back-bytes", "0"),
            ("cache-secs", "20"),
            ("mute", "yes"),
            ("keep-open", "no"),
        ];
        match mpv::Player::with_options(
            &opts,
            move |ev| with_app(move |app| app.pane_event(id, ev)),
            frame_sink(move |app, img| app.pane_frame(id, img)),
        ) {
            Ok(pl) => {
                let (w, h) = p.area;
                let s = self.scale();
                if self.mv.hidden.get() {
                    pl.set_area(64, 36);
                } else {
                    pl.set_area((w * s) as u32, (h * s) as u32);
                }
                p.player = Some(pl);
            }
            Err(e) => {
                p.player_failed = true;
                p.status = format!("Video playback unavailable: {e}");
            }
        }
    }

    /// Plays the variant that fits the pane (or `force` reloads it).
    fn pane_pick_quality(&self, i: usize, force: bool) {
        let maxq = self.ctx.config.lock().unwrap().max_pane_height;
        let scale = self.scale();
        let mut panes = self.mv.panes.borrow_mut();
        let p = &mut panes[i];
        let Some(player) = &p.player else { return };
        // The picture's height once fitted (16:9) into the pane.
        let fitted = p.area.1.min(p.area.0 * 9.0 / 16.0);
        let want_h = ((fitted * scale * 0.9) as u32).max(160);
        let Some(v) = hls::pick_for_height(&p.variants, want_h, maxq) else { return };
        if std::env::var_os("STREAMBOX_DEBUG").is_some() {
            eprintln!("pane {} area {:?} want {want_h} -> {} (playing {})", p.login, p.area, v.name, p.playing_height);
        }
        if !force && v.height == p.playing_height {
            return;
        }
        p.playing_height = v.height;
        p.quality = v.label();
        player.set("pause", if p.paused { "yes" } else { "no" });
        player.command(&["loadfile", &v.url, "replace"]);
    }

    fn pane_frame(&self, id: u64, img: Image) {
        let Some(i) = self.mv.index_of(id) else { return };
        if let Some(mut d) = self.mv.model.row_data(i) {
            if !d.has_frame || !d.status.is_empty() {
                d.status = "".into();
                if let Some(p) = self.mv.panes.borrow_mut().get_mut(i) {
                    p.status.clear();
                }
            }
            d.frame = img;
            d.has_frame = true;
            self.mv.model.set_row_data(i, d);
        }
    }

    fn pane_event(self: &Rc<Self>, id: u64, ev: mpv::Event) {
        let Some(i) = self.mv.index_of(id) else { return };
        {
            let mut panes = self.mv.panes.borrow_mut();
            let p = &mut panes[i];
            match ev {
                mpv::Event::Paused(x) => p.paused = x,
                mpv::Event::Loaded => p.status.clear(),
                mpv::Event::Buffering(true) => {
                    if p.status.is_empty() {
                        p.status = "Buffering…".into();
                    }
                }
                mpv::Event::Buffering(false) => {
                    if p.status == "Buffering…" {
                        p.status.clear();
                    }
                }
                mpv::Event::Ended | mpv::Event::Error(_) => {
                    // Stream ended or the playlist token expired: look again shortly.
                    p.status = "Stream interrupted, reconnecting…".into();
                    p.variants.clear();
                    p.playing_height = 0;
                    p.retry_at = Some(Instant::now() + Duration::from_secs(4));
                }
                _ => return,
            }
        }
        self.mv_refresh(i);
    }

    /// Exactly one pane is heard; chat follows it.
    fn mv_apply_audio(self: &Rc<Self>) {
        let focus = self.mv.focus.get();
        {
            let panes = self.mv.panes.borrow();
            for (i, p) in panes.iter().enumerate() {
                if let Some(pl) = &p.player {
                    pl.set("mute", if Some(i) == focus { "no" } else { "yes" });
                    pl.set_volume(p.volume);
                }
            }
        }
        self.mv_refresh_all();
        let target = focus.and_then(|i| self.mv.panes.borrow().get(i).map(|p| (p.login.clone(), p.name.clone())));
        if let Some((login, name)) = target
            && *self.mv.chat_login.borrow() != login
        {
            *self.mv.chat_login.borrow_mut() = login.clone();
            self.mv.chat_model.set_vec(Vec::new());
            self.ui().set_chat_title(format!("Chat · {}", if name.is_empty() { &login } else { &name }).into());
            if let Some(c) = self.mv.chat.borrow().as_ref() {
                c.join(&login);
            }
        }
        if self.mv.panes.borrow().is_empty() {
            self.mv.chat_login.borrow_mut().clear();
            self.mv.chat_model.set_vec(Vec::new());
            self.ui().set_chat_title("Chat".into());
            if let Some(c) = self.mv.chat.borrow().as_ref() {
                c.join("");
            }
        }
    }

    fn resolve_index(&self, i: i32) -> Option<usize> {
        let n = self.mv.panes.borrow().len();
        let i = if i < 0 { self.mv.focus.get().or(self.mv.last_focus.get()).unwrap_or(0) } else { i as usize };
        (i < n).then_some(i)
    }

    pub fn pane_focus(self: &Rc<Self>, i: i32) {
        let Some(i) = self.resolve_index(i) else { return };
        self.mv.focus.set(Some(i));
        self.mv_apply_audio();
    }

    pub fn mute_all(self: &Rc<Self>) {
        match self.mv.focus.get() {
            Some(f) => {
                self.mv.last_focus.set(Some(f));
                self.mv.focus.set(None);
                self.toast("All streams muted (press M again to unmute)");
            }
            None => self.mv.focus.set(self.mv.last_focus.get().or(Some(0))),
        }
        self.mv_apply_audio();
    }

    pub fn pane_close(self: &Rc<Self>, i: i32) {
        let Some(i) = self.resolve_index(i) else { return };
        let pane = self.mv.panes.borrow_mut().remove(i);
        self.mv.model.remove(i);
        let n = self.mv.panes.borrow().len();
        let f = match self.mv.focus.get() {
            Some(f) if f == i => (n > 0).then_some(0),
            Some(f) if f > i => Some(f - 1),
            other => other,
        };
        self.mv.focus.set(f);
        self.mv.last_focus.set(None);
        // Stopping mpv joins its threads; do it after the UI has moved on.
        slint::Timer::single_shot(Duration::from_millis(10), move || drop(pane));
        self.mv_apply_audio();
        self.mv_save();
    }

    pub fn pane_promote(self: &Rc<Self>, i: i32) {
        let Some(i) = self.resolve_index(i) else { return };
        if i != 0 {
            let p = self.mv.panes.borrow_mut().remove(i);
            self.mv.panes.borrow_mut().insert(0, p);
            let d = self.mv.model.row_data(i).unwrap_or_default();
            self.mv.model.remove(i);
            self.mv.model.insert(0, d);
            let f = self.mv.focus.get().map(|f| if f == i { 0 } else if f < i { f + 1 } else { f });
            self.mv.focus.set(f);
        } else if self.ui().get_layout() == 1 {
            // Already big: back to the grid.
            self.ui().set_layout(0);
            self.mv_apply_audio();
            self.mv_save();
            return;
        }
        self.ui().set_layout(1);
        self.mv.focus.set(Some(0));
        self.mv_apply_audio();
        self.mv_save();
    }

    pub fn pane_pause(&self, i: i32) {
        let Some(i) = self.resolve_index(i) else { return };
        {
            let mut panes = self.mv.panes.borrow_mut();
            let p = &mut panes[i];
            p.paused = !p.paused;
            if let Some(pl) = &p.player {
                pl.set_paused(p.paused);
            }
        }
        self.mv_refresh(i);
    }

    pub fn pane_volume(&self, i: i32, v: f32) {
        let Some(i) = self.resolve_index(i) else { return };
        {
            let mut panes = self.mv.panes.borrow_mut();
            let p = &mut panes[i];
            p.volume = v.clamp(0.0, 1.0);
            if let Some(pl) = &p.player {
                pl.set_volume(p.volume);
            }
        }
        self.ctx.config.lock().unwrap().volume = v.clamp(0.0, 1.0);
        self.mv_refresh(i);
    }

    /// While the multi-view is hidden its streams keep playing (you can still
    /// hear the audio pane), but render tiny frames to save CPU.
    pub fn mv_visible(&self, visible: bool) {
        self.mv.hidden.set(!visible);
        let scale = self.scale();
        for p in self.mv.panes.borrow().iter() {
            if let Some(pl) = &p.player {
                if visible {
                    pl.set_area((p.area.0 * scale) as u32, (p.area.1 * scale) as u32);
                } else {
                    pl.set_area(64, 36);
                }
            }
        }
    }

    pub fn pane_area(&self, i: i32, w: f32, h: f32) {
        let Ok(i) = usize::try_from(i) else { return };
        let scale = self.scale();
        let mut panes = self.mv.panes.borrow_mut();
        let Some(p) = panes.get_mut(i) else { return };
        if p.area == (w, h) {
            return;
        }
        p.area = (w, h);
        p.area_changed = Instant::now();
        if let Some(pl) = &p.player
            && !self.mv.hidden.get()
        {
            pl.set_area((w * scale) as u32, (h * scale) as u32);
        }
    }

    /// Once a second: reconnect, follow pane sizes with the quality, show buffer state.
    pub fn mv_tick(self: &Rc<Self>) {
        let now = Instant::now();
        let n = self.mv.panes.borrow().len();
        for i in 0..n {
            let (id, retry, stable) = {
                let panes = self.mv.panes.borrow();
                let p = &panes[i];
                (p.id, p.retry_at.is_some_and(|t| t <= now) && !p.resolving, now.duration_since(p.area_changed) > Duration::from_millis(800))
            };
            if retry {
                self.pane_resolve(id);
            } else if stable && !self.demo() {
                self.pane_pick_quality(i, false);
            }
            self.mv_refresh(i);
        }
        // Signed in: once a minute, report watch time and collect channel points.
        if self.ctx.api.session().is_some() && now.duration_since(self.mv.last_watch.get()) >= Duration::from_secs(60) {
            self.mv.last_watch.set(now);
            self.points_round(true);
        }
        // Demo chat, so the column can be checked without a network.
        if self.demo() && n > 0 && self.ui().get_view() == 1 {
            let k = self.mv.demo_chat.get();
            self.mv.demo_chat.set(k + 1);
            let m = crate::demo::chat_message(k);
            self.chat_event(chat::Event::Messages(vec![m]));
        }
    }

    pub fn mv_settings_changed(self: &Rc<Self>, buffer_secs: u32, restart: bool) {
        let quality = self.ctx.config.lock().unwrap().record_quality.clone();
        let mut panes = self.mv.panes.borrow_mut();
        for p in panes.iter_mut() {
            if let Some(r) = &p.recorder {
                r.set_max_secs(buffer_secs);
            }
            if restart && !self.demo() {
                p.recorder = None;
                if quality != "off" && p.info.live {
                    let dir = crate::config::cache_dir().join("buffer").join(format!("{}-{}-{}", std::process::id(), p.id, api::rand_u32()));
                    p.recorder = Some(Recorder::start(self.ctx.api.clone(), p.login.clone(), quality.clone(), buffer_secs, dir));
                }
            }
        }
        drop(panes);
        for i in 0..self.mv.model.row_count() {
            self.pane_pick_quality(i, false);
        }
        self.mv_refresh_all();
    }

    /// Clip button: freezes every pane's buffer at this moment (so the studio
    /// can combine channels) and opens the clicked one in the studio.
    pub fn pane_clip(self: &Rc<Self>, i: i32) {
        let Some(i) = self.resolve_index(i) else { return };
        let moment = self.studio_next_moment();
        let dir = crate::config::cache_dir().join("studio").join(format!("{}-{moment}", std::process::id()));
        let jobs: Vec<(String, Option<crate::recorder::Snapshotter>)> = self
            .mv
            .panes
            .borrow()
            .iter()
            .map(|p| (if p.name.is_empty() { p.login.clone() } else { p.name.clone() }, p.recorder.as_ref().map(|r| r.snapshotter())))
            .collect();
        if self.demo() {
            let names: Vec<String> = jobs.into_iter().map(|j| j.0).collect();
            self.studio_add_demo_moment(moment, names, i);
            return;
        }
        if jobs.get(i).is_none_or(|j| j.1.is_none()) {
            self.toast("This stream has no replay buffer (turn it on in Settings)");
            return;
        }
        self.toast("Grabbing the replay buffer…");
        std::thread::spawn(move || {
            let snaps: Vec<(String, anyhow::Result<crate::recorder::Snapshot>)> = jobs
                .into_iter()
                .enumerate()
                .map(|(k, (name, s))| {
                    let r = match s {
                        Some(s) => s.snapshot(&dir.join(format!("{k}.ts"))),
                        None => Err(anyhow::anyhow!("no buffer")),
                    };
                    (name, r)
                })
                .collect();
            with_app(move |app| app.studio_add_moment(moment, snaps, i));
        });
    }

    /// Signed in or out: streams reload with a playback session of the user
    /// (a logged-in viewer), and points show up.
    pub fn mv_session_changed(self: &Rc<Self>) {
        let ids: Vec<u64> = self.mv.panes.borrow().iter().map(|p| p.id).collect();
        for p in self.mv.panes.borrow_mut().iter_mut() {
            p.points = None;
            p.variants.clear();
        }
        for id in ids {
            self.pane_resolve(id);
        }
        self.ui().set_signed_in(self.ctx.api.session().is_some());
        if self.ctx.api.session().is_some() {
            self.mv.last_watch.set(Instant::now());
            self.points_round(false);
        }
        self.mv_refresh_all();
    }

    /// Checks the user's points on every live pane, claims bonus chests, and
    /// (when `report`) reports a minute watched for the streams actually
    /// playing: the one you hear first, at most two, as Twitch credits two.
    fn points_round(self: &Rc<Self>, report: bool) {
        if self.demo() {
            return;
        }
        let focus = self.mv.focus.get();
        let mut order: Vec<usize> = (0..self.mv.panes.borrow().len()).collect();
        if let Some(f) = focus {
            order.retain(|&i| i != f);
            order.insert(0, f);
        }
        let mut credited = 0;
        let jobs: Vec<(u64, String, Option<api::StreamIds>, bool)> = {
            let mut panes = self.mv.panes.borrow_mut();
            order
                .into_iter()
                .filter_map(|i| {
                    let p = &mut panes[i];
                    if !p.info.live || p.points_busy {
                        return None;
                    }
                    let watching = report && !p.paused && p.player.is_some() && credited < 2;
                    if watching {
                        credited += 1;
                    }
                    p.points_busy = true;
                    Some((p.id, p.login.clone(), p.ids.clone(), watching))
                })
                .collect()
        };
        let api = self.ctx.api.clone();
        std::thread::spawn(move || {
            for (id, login, ids, watching) in jobs {
                let ids = ids.or_else(|| api.stream_ids(&login).ok());
                if watching && let Some(ids) = &ids {
                    match api.minute_watched(&login, ids) {
                        Ok(()) => eprintln!("watch report sent for {login}"),
                        Err(e) => eprintln!("watch report for {login}: {e:#}"),
                    }
                }
                let mut claimed = None;
                let mut pts = api.points(&login);
                if let Ok(p) = &pts
                    && let Some(claim) = &p.claim
                    && api.claim_points(&p.channel_id, claim).is_ok()
                {
                    let before = p.balance.unwrap_or(0);
                    pts = api.points(&login);
                    claimed = pts.as_ref().ok().and_then(|p| p.balance).map(|b| b.saturating_sub(before));
                }
                with_app(move |app| app.points_result(id, ids, pts, claimed));
            }
        });
    }

    fn points_result(self: &Rc<Self>, id: u64, ids: Option<api::StreamIds>, pts: anyhow::Result<api::Points>, claimed: Option<u64>) {
        let Some(i) = self.mv.index_of(id) else { return };
        let name = {
            let mut panes = self.mv.panes.borrow_mut();
            let p = &mut panes[i];
            p.points_busy = false;
            if ids.is_some() {
                p.ids = ids;
            }
            match &pts {
                Ok(x) => {
                    eprintln!("points on {}: {:?} (chest: {})", p.login, x.balance, x.claim.is_some());
                    p.points = x.balance.or(p.points);
                }
                Err(e) => eprintln!("points for {}: {e:#}", p.login),
            }
            if p.name.is_empty() { p.login.clone() } else { p.name.clone() }
        };
        if let Some(n) = claimed {
            self.toast(&format!("Claimed {} bonus points on {name}", if n > 0 { n.to_string() } else { "the".into() }));
        }
        self.mv_refresh(i);
    }

    /// Sends a chat message to the channel you hear.
    pub fn chat_send(self: &Rc<Self>, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let Some(i) = self.mv.focus.get() else {
            self.ui().set_chat_status("Click a stream to choose whose chat to write in".into());
            return;
        };
        let (login, channel_id) = {
            let panes = self.mv.panes.borrow();
            let p = &panes[i];
            (p.login.clone(), p.ids.as_ref().map(|x| x.channel_id.clone()))
        };
        let api = self.ctx.api.clone();
        self.ui().set_chat_status("Sending…".into());
        std::thread::spawn(move || {
            let r = channel_id.map(Ok).unwrap_or_else(|| api.channel_id(&login)).and_then(|cid| api.send_chat(&cid, &text));
            with_app(move |app| {
                // Our own message comes back through the chat connection like everyone's.
                app.ui().set_chat_status(match r {
                    Ok(()) => "".into(),
                    Err(e) => format!("{e}").into(),
                });
            });
        });
    }

    pub fn chat_event(&self, ev: chat::Event) {
        match ev {
            chat::Event::Messages(msgs) => {
                for m in msgs {
                    self.mv.chat_model.push(ChatLine { color: name_color(&m.name, &m.color), name: m.name.into(), text: m.text.into() });
                }
                let extra = self.mv.chat_model.row_count().saturating_sub(MAX_CHAT);
                for _ in 0..extra {
                    self.mv.chat_model.remove(0);
                }
                self.ui().invoke_chat_to_end();
            }
            chat::Event::Status(s) => self.ui().set_chat_status(s.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_colors() {
        assert_eq!(name_color("a", "#FF7E00"), Color::from_rgb_u8(0xFF, 0x7E, 0x00));
        // Too dark: lifted.
        let c = name_color("a", "#000000");
        assert!(c.red() > 100);
        // No color: stable default.
        assert_eq!(name_color("bob", ""), name_color("bob", ""));
        assert_eq!(mmss(125.0), "2:05");
    }
}
