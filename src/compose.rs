//! The studio's layout editor: a clip is an output canvas (16:9, 9:16, 1:1)
//! holding layers, each an area of a grabbed buffer shown in an area of the
//! output (facecam on top + gameplay below, a second channel side by side or
//! picture-in-picture). One `LayerState` drives both the live preview and the
//! ffmpeg export, so what you see is what you get.
//!
//! The preview plays every layer's buffer in its own mpv player, kept in step
//! with the studio's main player by wall-clock time (through each buffer's
//! map, which accounts for skipped ad breaks) plus a per-buffer nudge.

use crate::clip::{self, Rect};
use crate::{App, AppWindow, GuideData, LayerData, TrackData, frame_sink, mpv, timeline, with_app};
use slint::{Image, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

pub const CANVAS: [(u32, u32); 3] = [(16, 9), (9, 16), (1, 1)];
const MAX_LAYERS: usize = 4;

#[derive(Clone, Copy, Debug)]
pub struct LayerState {
    pub source: u64,
    pub crop: Rect,
    pub dest: Rect,
}

#[derive(Default)]
struct Media {
    requested: bool,
    strip: Option<Image>,
    env: Option<Rc<Vec<f32>>>,
    wave: Option<Image>,
}

/// One undo step: the whole layout.
#[derive(Clone)]
struct Snap {
    canvas: usize,
    layers: Vec<LayerState>,
    nudge: HashMap<u64, f64>,
    audio: usize,
    selected: usize,
}

pub struct Comp {
    pub canvas: Cell<usize>,
    pub layers: RefCell<Vec<LayerState>>,
    pub selected: Cell<usize>,
    pub audio: Cell<usize>,
    /// Extra seconds per buffer on top of the wall-clock alignment.
    pub nudge: RefCell<HashMap<u64, f64>>,
    /// Players for layers whose buffer isn't the studio's main one.
    aux: RefCell<HashMap<u64, mpv::Player>>,
    /// Newest frame per source, with its pixel size.
    frames: RefCell<HashMap<u64, (Image, u32, u32)>>,
    model: Rc<VecModel<LayerData>>,
    tracks: Rc<VecModel<TrackData>>,
    /// Source id per timeline track (main buffer first).
    track_sources: RefCell<Vec<u64>>,
    guides: Rc<VecModel<GuideData>>,
    /// Filmstrip, loudness envelope and waveform per buffer (loaded once).
    media: RefCell<HashMap<u64, Media>>,
    undo: RefCell<Vec<Snap>>,
    redo: RefCell<Vec<Snap>>,
    add_model: Rc<VecModel<SharedString>>,
    /// Sources offered by "+ layer": (source id) in the order shown.
    addable: RefCell<Vec<u64>>,
}

impl Comp {
    pub fn new(ui: &AppWindow) -> Self {
        let model = Rc::new(VecModel::default());
        let add_model = Rc::new(VecModel::default());
        let tracks = Rc::new(VecModel::default());
        let guides = Rc::new(VecModel::default());
        ui.set_comp_tracks(ModelRc::from(tracks.clone()));
        ui.set_comp_guides(ModelRc::from(guides.clone()));
        ui.set_comp_layers(ModelRc::from(model.clone()));
        ui.set_comp_addable(ModelRc::from(add_model.clone()));
        Self {
            canvas: Cell::new(0),
            layers: RefCell::new(Vec::new()),
            selected: Cell::new(0),
            audio: Cell::new(0),
            nudge: RefCell::new(HashMap::new()),
            aux: RefCell::new(HashMap::new()),
            frames: RefCell::new(HashMap::new()),
            model,
            tracks,
            track_sources: RefCell::new(Vec::new()),
            guides,
            media: RefCell::new(HashMap::new()),
            undo: RefCell::new(Vec::new()),
            redo: RefCell::new(Vec::new()),
            add_model,
            addable: RefCell::new(Vec::new()),
        }
    }

    fn canvas_aspect(&self) -> f32 {
        let (w, h) = CANVAS[self.canvas.get().min(2)];
        w as f32 / h as f32
    }
}

/// A crop with the given pixel aspect (w/h), as large as fits, centered on
/// (cx, cy) as far as the frame allows.
pub fn fit_crop(aspect_px: f32, src_aspect: f32, cx: f32, cy: f32, max_frac: f32) -> Rect {
    // In normalized units a crop of w×h has pixel aspect (w/h)·src_aspect.
    let ratio = aspect_px / src_aspect.max(0.01);
    let (mut w, mut h) = if ratio >= 1.0 { (1.0, 1.0 / ratio) } else { (ratio, 1.0) };
    w *= max_frac;
    h *= max_frac;
    let x = (cx - w / 2.0).clamp(0.0, 1.0 - w);
    let y = (cy - h / 2.0).clamp(0.0, 1.0 - h);
    Rect { x, y, w, h }
}

/// Moves item `from` to `to`, keeping the selected and audio indexes on the same items.
pub fn reorder<T>(v: &mut Vec<T>, from: usize, to: usize, selected: usize, audio: usize) -> (usize, usize) {
    let item = v.remove(from);
    v.insert(to, item);
    let remap = |k: usize| {
        if k == from {
            to
        } else if from < to && k > from && k <= to {
            k - 1
        } else if to < from && k >= to && k < from {
            k + 1
        } else {
            k
        }
    };
    (remap(selected), remap(audio))
}

const MIN_SIZE: f32 = 0.05;
const SNAP: f32 = 0.015;

/// Resizes rect `i` to `want`; any edge it shared with a touching rect moves
/// that rect's matching edge too (the pair keeps meeting, no gap).
pub fn resize_shared(rects: &mut [Rect], i: usize, want: Rect) {
    const E: f32 = 0.012;
    let old = rects[i];
    let mut new = Rect {
        x: want.x.clamp(0.0, 1.0 - MIN_SIZE),
        y: want.y.clamp(0.0, 1.0 - MIN_SIZE),
        w: want.w,
        h: want.h,
    };
    new.w = new.w.clamp(MIN_SIZE, 1.0 - new.x);
    new.h = new.h.clamp(MIN_SIZE, 1.0 - new.y);
    let (ol, or, ot, ob) = (old.x, old.x + old.w, old.y, old.y + old.h);
    let (mut nl, mut nr, mut nt, mut nb) = (new.x, new.x + new.w, new.y, new.y + new.h);
    let overlap_y = |r: &Rect| (ob.min(r.y + r.h) - ot.max(r.y)) > 0.05;
    let overlap_x = |r: &Rect| (or.min(r.x + r.w) - ol.max(r.x)) > 0.05;
    // Neighbours limit how far a shared edge can go.
    for (j, r) in rects.iter().enumerate() {
        if j == i {
            continue;
        }
        if (nb - ob).abs() > 1e-6 && (r.y - ob).abs() < E && overlap_x(r) {
            nb = nb.min(r.y + r.h - MIN_SIZE);
        }
        if (nt - ot).abs() > 1e-6 && ((r.y + r.h) - ot).abs() < E && overlap_x(r) {
            nt = nt.max(r.y + MIN_SIZE);
        }
        if (nr - or).abs() > 1e-6 && (r.x - or).abs() < E && overlap_y(r) {
            nr = nr.min(r.x + r.w - MIN_SIZE);
        }
        if (nl - ol).abs() > 1e-6 && ((r.x + r.w) - ol).abs() < E && overlap_y(r) {
            nl = nl.max(r.x + MIN_SIZE);
        }
    }
    let snapshot: Vec<Rect> = rects.to_vec();
    for (j, r) in snapshot.iter().enumerate() {
        if j == i {
            continue;
        }
        let t = &mut rects[j];
        if (nb - ob).abs() > 1e-6 && (r.y - ob).abs() < E && overlap_x(r) {
            let bottom = r.y + r.h;
            t.y = nb;
            t.h = bottom - nb;
        }
        if (nt - ot).abs() > 1e-6 && ((r.y + r.h) - ot).abs() < E && overlap_x(r) {
            t.h = nt - r.y;
        }
        if (nr - or).abs() > 1e-6 && (r.x - or).abs() < E && overlap_y(r) {
            let right = r.x + r.w;
            t.x = nr;
            t.w = right - nr;
        }
        if (nl - ol).abs() > 1e-6 && ((r.x + r.w) - ol).abs() < E && overlap_y(r) {
            t.w = nl - r.x;
        }
    }
    rects[i] = Rect { x: nl, y: nt, w: nr - nl, h: nb - nt };
}

fn snap_targets(others: &[Rect], vertical: bool) -> Vec<f32> {
    let mut t = vec![0.0, 0.5, 1.0];
    for r in others {
        if vertical {
            t.extend([r.x, r.x + r.w]);
        } else {
            t.extend([r.y, r.y + r.h]);
        }
    }
    t
}

/// Snaps a moved rect's edges or center to the output and other layers.
/// Returns the rect and the guide lines to show ((vertical?, position)).
pub fn snap_move(r: Rect, others: &[Rect]) -> (Rect, Vec<(bool, f32)>) {
    let mut out = r;
    let mut guides = Vec::new();
    for vertical in [true, false] {
        let (p, size) = if vertical { (r.x, r.w) } else { (r.y, r.h) };
        let mut best: Option<(f32, f32, f32)> = None; // (distance, new pos, guide)
        for t in snap_targets(others, vertical) {
            for (edge, off) in [(p, 0.0), (p + size / 2.0, size / 2.0), (p + size, size)] {
                let d = (edge - t).abs();
                if d < SNAP && best.is_none_or(|b| d < b.0) {
                    best = Some((d, t - off, t));
                }
            }
        }
        if let Some((_, np, g)) = best {
            let np = np.clamp(0.0, 1.0 - size);
            if vertical {
                out.x = np;
            } else {
                out.y = np;
            }
            guides.push((vertical, g));
        }
    }
    (out, guides)
}

/// Snaps the edges an edge/corner drag moves.
pub fn snap_edges(old: Rect, want: Rect, others: &[Rect]) -> (Rect, Vec<(bool, f32)>) {
    let mut guides = Vec::new();
    let (mut l, mut r, mut t, mut b) = (want.x, want.x + want.w, want.y, want.y + want.h);
    let snap1 = |v: f32, vertical: bool, guides: &mut Vec<(bool, f32)>| -> f32 {
        let best = snap_targets(others, vertical).into_iter().min_by(|a, c| (a - v).abs().total_cmp(&(c - v).abs()));
        match best {
            Some(tg) if (tg - v).abs() < SNAP => {
                guides.push((vertical, tg));
                tg
            }
            _ => v,
        }
    };
    if (l - old.x).abs() > 1e-6 {
        l = snap1(l, true, &mut guides);
    }
    if (r - (old.x + old.w)).abs() > 1e-6 {
        r = snap1(r, true, &mut guides);
    }
    if (t - old.y).abs() > 1e-6 {
        t = snap1(t, false, &mut guides);
    }
    if (b - (old.y + old.h)).abs() > 1e-6 {
        b = snap1(b, false, &mut guides);
    }
    (Rect { x: l, y: t, w: r - l, h: b - t }, guides)
}

/// Two regions share an edge (with some overlap along it).
fn touches(a: Rect, b: Rect) -> bool {
    const E: f32 = 0.012;
    let ov_x = (a.x + a.w).min(b.x + b.w) - a.x.max(b.x);
    let ov_y = (a.y + a.h).min(b.y + b.h) - a.y.max(b.y);
    (((a.y + a.h) - b.y).abs() < E || ((b.y + b.h) - a.y).abs() < E) && ov_x > 0.05
        || (((a.x + a.w) - b.x).abs() < E || ((b.x + b.w) - a.x).abs() < E) && ov_y > 0.05
}

fn clamp_rect(mut r: Rect) -> Rect {
    r.w = r.w.clamp(0.04, 1.0);
    r.h = r.h.clamp(0.04, 1.0);
    r.x = r.x.clamp(0.0, 1.0 - r.w);
    r.y = r.y.clamp(0.0, 1.0 - r.h);
    r
}

impl App {
    // ------------------------------------------------------------ helpers

    fn comp_src_aspect(&self, source: u64) -> f32 {
        self.comp.frames.borrow().get(&source).map(|f| f.1 as f32 / f.2.max(1) as f32).unwrap_or(16.0 / 9.0)
    }

    /// Pixel aspect of a layer's region on the canvas.
    fn comp_dest_aspect(&self, l: &LayerState) -> f32 {
        self.comp.canvas_aspect() * l.dest.w / l.dest.h.max(0.001)
    }

    /// Makes a layer's crop match its region's shape (keeping its center and size).
    fn comp_refit(&self, l: &mut LayerState) {
        let src = self.comp_src_aspect(l.source);
        let size = (l.crop.w * l.crop.h).sqrt().max(0.05);
        let full = fit_crop(self.comp_dest_aspect(l), src, 0.5, 0.5, 1.0);
        let max_frac = (size / (full.w * full.h).sqrt()).min(1.0);
        l.crop = fit_crop(self.comp_dest_aspect(l), src, l.crop.x + l.crop.w / 2.0, l.crop.y + l.crop.h / 2.0, max_frac);
    }

    fn comp_primary(&self) -> Option<u64> {
        let i = self.studio_active()?;
        self.studio_source_id(i)
    }

    // ------------------------------------------------------------ setup

    /// A fresh single-layer layout for the source just opened in the studio.
    pub fn comp_reset(self: &Rc<Self>) {
        let Some(primary) = self.comp_primary() else {
            self.comp.layers.borrow_mut().clear();
            self.comp_sync();
            return;
        };
        let mut l = LayerState { source: primary, crop: Rect::FULL, dest: Rect::FULL };
        self.comp_refit(&mut l);
        *self.comp.layers.borrow_mut() = vec![l];
        self.comp.selected.set(0);
        self.comp.audio.set(0);
        self.comp.nudge.borrow_mut().clear();
        self.comp_sync();
    }

    /// Players for the layers' other buffers (created or dropped as needed).
    pub fn comp_players(self: &Rc<Self>) {
        let primary = self.comp_primary();
        let needed: Vec<u64> = {
            let mut v: Vec<u64> = self.comp.layers.borrow().iter().map(|l| l.source).filter(|s| Some(*s) != primary).collect();
            v.dedup();
            v
        };
        self.comp.aux.borrow_mut().retain(|id, _| needed.contains(id));
        for id in needed {
            if self.comp.aux.borrow().contains_key(&id) {
                continue;
            }
            let Some(path) = self.studio_source_path(id) else { continue };
            let opts = [("hr-seek", "yes"), ("keep-open", "always"), ("mute", "yes"), ("demuxer-max-back-bytes", "128MiB")];
            if let Ok(p) = mpv::Player::with_options(
                &opts,
                |_| {},
                frame_sink(move |app, img| app.comp_frame(id, img)),
            ) {
                p.load(&path, None, 0.0, true);
                self.comp.aux.borrow_mut().insert(id, p);
            }
        }
        self.comp_apply_audio();
        self.comp_areas();
        self.comp_follow(true);
    }

    pub fn comp_shutdown(&self) {
        self.comp.aux.borrow_mut().clear();
    }

    /// Forgets a discarded buffer's layers.
    pub fn comp_forget_source(self: &Rc<Self>, id: u64) {
        self.comp.layers.borrow_mut().retain(|l| l.source != id);
        self.comp.frames.borrow_mut().remove(&id);
        if self.comp.layers.borrow().is_empty() {
            self.comp_reset();
        } else {
            self.comp.selected.set(0);
            self.comp.audio.set(0);
            self.comp_players();
            self.comp_sync();
        }
    }

    // ------------------------------------------------------------ frames and sync

    /// A new frame of a source: every layer showing it updates.
    pub fn comp_frame(&self, source: u64, img: Image) {
        let size = img.size();
        let first = !self.comp.frames.borrow().contains_key(&source);
        self.comp.frames.borrow_mut().insert(source, (img.clone(), size.width, size.height));
        let layers = self.comp.layers.borrow();
        for (i, l) in layers.iter().enumerate() {
            if l.source != source {
                continue;
            }
            if let Some(mut d) = self.comp.model.row_data(i) {
                d.frame = img.clone();
                d.has_frame = true;
                d.iw = size.width as i32;
                d.ih = size.height as i32;
                self.comp.model.set_row_data(i, d);
            }
        }
        drop(layers);
        if first {
            // The real frame shape is known now: crops can match it.
            let mut layers = self.comp.layers.borrow_mut();
            for l in layers.iter_mut().filter(|l| l.source == source) {
                self.comp_refit(l);
            }
            drop(layers);
            self.comp_sync();
        }
    }

    /// Where `source` should be when the main player is at `t` (seconds in its file).
    pub fn comp_time_for(&self, source: u64, t: f64) -> Option<f64> {
        let primary = self.comp_primary()?;
        let nudge = self.comp.nudge.borrow().get(&source).copied().unwrap_or(0.0);
        if source == primary {
            return Some(t + nudge);
        }
        let (a, b) = (self.studio_snapshot(primary)?, self.studio_snapshot(source)?);
        let wall = a.file_to_wall(t);
        b.wall_to_file(wall).map(|x| x + nudge)
    }

    /// Keeps the other layers' players at the main player's moment.
    pub fn comp_follow(&self, force: bool) {
        let t = self.studio_position();
        let playing = self.studio_playing();
        for (id, p) in self.comp.aux.borrow().iter() {
            let Some(want) = self.comp_time_for(*id, t) else { continue };
            let have = p.position().unwrap_or(-10.0);
            let tolerance = if playing { 0.15 } else { 0.02 };
            if force || (have - want).abs() > tolerance {
                p.seek(want.max(0.0));
            }
            p.set_paused(!playing);
        }
    }

    pub fn comp_step(&self, dir: i32) {
        for p in self.comp.aux.borrow().values() {
            p.command(&[if dir < 0 { "frame-back-step" } else { "frame-step" }]);
        }
    }

    fn comp_apply_audio(&self) {
        let primary = self.comp_primary();
        let audio_src = self.comp.layers.borrow().get(self.comp.audio.get()).map(|l| l.source);
        self.studio_set_main_mute(audio_src.is_some() && audio_src != primary);
        for (id, p) in self.comp.aux.borrow().iter() {
            p.set("mute", if Some(*id) == audio_src { "no" } else { "yes" });
        }
    }

    /// Players render at the size their sharpest layer needs.
    pub fn comp_areas(&self) {
        let (aw, ah) = self.studio_area_px();
        let ca = self.comp.canvas_aspect();
        let (cw, ch) = if aw / ah.max(1.0) > ca { (ah * ca, ah) } else { (aw, aw / ca) };
        let mut need: HashMap<u64, (f32, f32)> = HashMap::new();
        for l in self.comp.layers.borrow().iter() {
            let w = (l.dest.w * cw / l.crop.w.max(0.05)).max(aw);
            let h = (l.dest.h * ch / l.crop.h.max(0.05)).max(ah);
            let e = need.entry(l.source).or_insert((0.0, 0.0));
            e.0 = e.0.max(w);
            e.1 = e.1.max(h);
        }
        let primary = self.comp_primary();
        for (id, (w, h)) in need {
            let (w, h) = (w.min(3840.0) as u32, h.min(2160.0) as u32);
            if Some(id) == primary {
                self.studio_set_main_area(w, h);
            } else if let Some(p) = self.comp.aux.borrow().get(&id) {
                p.set_area(w, h);
            }
        }
    }

    // ------------------------------------------------------------ UI model

    pub fn comp_sync(&self) {
        let ui = self.ui();
        let sel = self.comp.selected.get();
        let audio = self.comp.audio.get();
        let frames = self.comp.frames.borrow();
        let rows: Vec<LayerData> = self
            .comp
            .layers
            .borrow()
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let f = frames.get(&l.source);
                LayerData {
                    label: format!("{}. {}", i + 1, self.studio_source_name(l.source)).into(),
                    frame: f.map(|f| f.0.clone()).unwrap_or_default(),
                    has_frame: f.is_some(),
                    iw: f.map(|f| f.1 as i32).unwrap_or(1920),
                    ih: f.map(|f| f.2 as i32).unwrap_or(1080),
                    cx: l.crop.x,
                    cy: l.crop.y,
                    cw: l.crop.w,
                    ch: l.crop.h,
                    dx: l.dest.x,
                    dy: l.dest.y,
                    dw: l.dest.w,
                    dh: l.dest.h,
                    selected: i == sel,
                    audio: i == audio,
                }
            })
            .collect();
        drop(frames);
        let n = rows.len();
        // Update rows in place: replacing the model would recreate the layer
        // under the mouse and end a drag after its first step.
        if self.comp.model.row_count() == n {
            for (i, r) in rows.into_iter().enumerate() {
                self.comp.model.set_row_data(i, r);
            }
        } else {
            self.comp.model.set_vec(rows);
        }
        self.comp_tracks();
        ui.set_comp_canvas(self.comp.canvas.get() as i32);
        ui.set_comp_aspect(self.comp.canvas_aspect());
        ui.set_comp_selected(sel.min(n.saturating_sub(1)) as i32);
        // "+ layer": the other buffers grabbed at the same moment.
        let primary = self.comp_primary();
        let others = primary.map(|p| self.studio_same_moment(p)).unwrap_or_default();
        let labels: Vec<SharedString> = others.iter().map(|id| format!("+ {}", self.studio_source_name(*id)).into()).collect();
        *self.comp.addable.borrow_mut() = others;
        self.comp.add_model.set_vec(labels);
        // Sync readout for the selected layer.
        let sel_src = self.comp.layers.borrow().get(sel).map(|l| l.source);
        let nudge = sel_src.and_then(|s| self.comp.nudge.borrow().get(&s).copied()).unwrap_or(0.0);
        ui.set_comp_nudge_text(
            match sel_src {
                Some(s) if Some(s) != primary => format!("{:+.1} s from clock sync", nudge),
                Some(_) => "main buffer (the clock)".into(),
                None => String::new(),
            }
            .into(),
        );
        ui.set_comp_can_nudge(sel_src.is_some() && sel_src != primary);
        self.comp_coverage();
        self.studio_options_changed();
    }

    /// Gives the selected layer a shape (pixel aspect), keeping its center.
    pub fn comp_shape(&self, aspect: f32) {
        self.comp_checkpoint();
        let i = self.comp.selected.get();
        let ca = self.comp.canvas_aspect();
        {
            let mut layers = self.comp.layers.borrow_mut();
            let Some(l) = layers.get_mut(i) else { return };
            let (cx, cy) = (l.dest.x + l.dest.w / 2.0, l.dest.y + l.dest.h / 2.0);
            let mut w = l.dest.w;
            let mut h = w * ca / aspect;
            if h > 1.0 {
                h = 1.0;
                w = h * aspect / ca;
            }
            if w > 1.0 {
                w = 1.0;
                h = w * ca / aspect;
            }
            l.dest = clamp_rect(Rect { x: cx - w / 2.0, y: cy - h / 2.0, w, h });
            self.comp_refit(l);
        }
        self.comp_areas();
        self.comp_sync();
    }

    // ------------------------------------------------------------ timeline tracks

    /// One track per buffer used by the layers (main first): its filmstrip and
    /// waveform, placed where its picture lands on the main buffer's time.
    fn comp_tracks(&self) {
        let primary = self.comp_primary();
        let mut ids: Vec<u64> = primary.into_iter().collect();
        for l in self.comp.layers.borrow().iter() {
            if !ids.contains(&l.source) {
                ids.push(l.source);
            }
        }
        for id in &ids {
            self.comp_request_media(*id);
        }
        let audio_src = self.comp.layers.borrow().get(self.comp.audio.get()).map(|l| l.source);
        let media = self.comp.media.borrow();
        let rows: Vec<TrackData> = ids
            .iter()
            .map(|&id| {
                let main = Some(id) == primary;
                let len = self.studio_snapshot(id).map(|s| s.duration).unwrap_or(self.studio_duration());
                // Where this buffer's second 0 is on the main timeline.
                let start = if main { 0.0 } else { self.comp_time_for(id, 0.0).map(|f0| -f0).unwrap_or(0.0) };
                let nudge = self.comp.nudge.borrow().get(&id).copied().unwrap_or(0.0);
                let m = media.get(&id);
                TrackData {
                    label: self.studio_source_name(id).into(),
                    strip: m.and_then(|m| m.strip.clone()).unwrap_or_default(),
                    has_strip: m.is_some_and(|m| m.strip.is_some()),
                    wave: m.and_then(|m| m.wave.clone()).unwrap_or_default(),
                    has_wave: m.is_some_and(|m| m.wave.is_some()),
                    start: start as f32,
                    len: len as f32,
                    main,
                    nudge: nudge as f32,
                    audio: Some(id) == audio_src,
                }
            })
            .collect();
        drop(media);
        *self.comp.track_sources.borrow_mut() = ids;
        if self.comp.tracks.row_count() == rows.len() {
            for (k, r) in rows.into_iter().enumerate() {
                self.comp.tracks.set_row_data(k, r);
            }
        } else {
            self.comp.tracks.set_vec(rows);
        }
    }

    /// Filmstrip and waveform for a buffer, made once in the background.
    fn comp_request_media(&self, id: u64) {
        if self.comp.media.borrow().get(&id).is_some_and(|m| m.requested) {
            return;
        }
        let Some(snap) = self.studio_snapshot(id) else { return }; // not for past broadcasts
        self.comp.media.borrow_mut().entry(id).or_default().requested = true;
        let path = snap.path.clone();
        std::thread::spawn(move || {
            let strip = timeline::filmstrip(&path, 54).ok();
            let env = timeline::envelope(&path).ok();
            let wave = env.as_ref().map(|e| timeline::waveform(e, 1600, 40, [191, 148, 255]));
            let to_buf = |img: image::RgbaImage| {
                let (w, h) = img.dimensions();
                slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h)
            };
            let strip = strip.map(to_buf);
            let wave = wave.map(to_buf);
            with_app(move |app| {
                {
                    let mut media = app.comp.media.borrow_mut();
                    let m = media.entry(id).or_default();
                    m.strip = strip.map(Image::from_rgba8);
                    m.wave = wave.map(Image::from_rgba8);
                    m.env = env.map(Rc::new);
                }
                app.comp_tracks();
            });
        });
    }

    /// Sets a buffer's sync offset (seconds on top of the clock alignment).
    pub fn comp_set_track_nudge(&self, k: usize, nudge: f32) {
        let Some(id) = self.comp.track_sources.borrow().get(k).copied() else { return };
        if Some(id) == self.comp_primary() {
            return;
        }
        let v = (nudge as f64 * 20.0).round() / 20.0; // 0.05 s steps
        self.comp.nudge.borrow_mut().insert(id, v);
        self.comp_follow(true);
        self.comp_sync();
    }

    /// Finds the offset that makes this buffer's sound match the main one's.
    pub fn comp_auto_sync(self: &Rc<Self>, k: usize) {
        let Some(id) = self.comp.track_sources.borrow().get(k).copied() else { return };
        let Some(primary) = self.comp_primary() else { return };
        if id == primary {
            return;
        }
        let envs = {
            let media = self.comp.media.borrow();
            (media.get(&primary).and_then(|m| m.env.clone()), media.get(&id).and_then(|m| m.env.clone()))
        };
        let (Some(a), Some(b)) = envs else {
            self.toast("Still analysing the audio, try again in a moment");
            return;
        };
        // Where the layers are lined up now (middle of the in/out range).
        let (i0, o0) = (self.studio_in().max(0.0), self.studio_out());
        let mid = if o0 > i0 { (i0 + o0) / 2.0 } else { self.studio_duration() / 2.0 };
        let Some(bt) = self.comp_time_for(id, mid) else { return self.toast("That buffer has no sound at this point") };
        let guess = bt - mid;
        let (a, b) = ((*a).clone(), (*b).clone());
        let name = self.studio_source_name(id);
        self.toast(&format!("Matching {name}'s sound…"));
        std::thread::spawn(move || {
            let r = timeline::best_lag(&a, &b, guess, 8.0);
            with_app(move |app| match r {
                Some((lag, score)) => {
                    app.comp_checkpoint();
                    let old = app.comp.nudge.borrow().get(&id).copied().unwrap_or(0.0);
                    let new = ((old + (lag - guess)) * 100.0).round() / 100.0;
                    app.comp.nudge.borrow_mut().insert(id, new);
                    app.comp_follow(true);
                    app.comp_sync();
                    app.comp_fit_range();
                    app.toast(&format!("Synced {name} by sound: {:+.2} s (match {:.0}%)", new, score * 100.0));
                }
                None => app.toast(&format!("{name}'s sound doesn't match the main stream; drag its track to line them up")),
            });
        });
    }

    /// The part of the main buffer every layer has (in/out must stay inside).
    pub fn comp_coverage(&self) -> (f64, f64) {
        let d = self.studio_duration();
        let mut range: (f64, f64) = (0.0, d);
        if let Some(primary) = self.comp_primary()
            && let Some(a) = self.studio_snapshot(primary)
        {
            for l in self.comp.layers.borrow().iter() {
                if l.source == primary {
                    continue;
                }
                if let Some(b) = self.studio_snapshot(l.source) {
                    let nudge = self.comp.nudge.borrow().get(&l.source).copied().unwrap_or(0.0);
                    let (w0, w1) = b.wall_range();
                    // Main-file times whose wall moment the other buffer has.
                    let start = a.wall_to_file_near(w0 - nudge);
                    let end = a.wall_to_file_near(w1 - nudge);
                    range = (range.0.max(start), range.1.min(end));
                }
            }
        }
        let ui = self.ui();
        ui.set_comp_cover_start(range.0 as f32);
        ui.set_comp_cover_end(range.1.max(range.0) as f32);
        range
    }

    /// True when the layout is the plain source (export can stream-copy).
    pub fn comp_is_plain(&self) -> bool {
        let layers = self.comp.layers.borrow();
        self.comp.canvas.get() == 0
            && layers.len() == 1
            && layers[0].dest == Rect::FULL
            && (layers[0].crop.w > 0.995 && layers[0].crop.h > 0.995)
    }

    pub fn comp_layer_count(&self) -> usize {
        self.comp.layers.borrow().len()
    }

    /// The export's layers, starting at the main buffer's `start` second.
    pub fn comp_spec(&self, start: f64, size: u32) -> anyhow::Result<clip::Compose> {
        let (cw, ch) = CANVAS[self.comp.canvas.get().min(2)];
        let short = if size > 0 { size } else { 1080 };
        let (width, height) = if cw >= ch { (short * cw / ch, short) } else { (short, short * ch / cw) };
        let mut layers = Vec::new();
        for l in self.comp.layers.borrow().iter() {
            let source = self.studio_source_path_export(l.source).ok_or_else(|| anyhow::anyhow!("A layer's buffer isn't ready"))?;
            let at = self.comp_time_for(l.source, start).ok_or_else(|| {
                anyhow::anyhow!("{} has no picture at the in point (ad break or outside its buffer)", self.studio_source_name(l.source))
            })?;
            // An ad break inside the range would drift this layer (it is cut with one start).
            if let Some(end_at) = self.comp_time_for(l.source, self.studio_out())
                && ((end_at - at) - (self.studio_out() - start)).abs() > 0.4
            {
                anyhow::bail!("{} has an ad break inside this range; shorten in/out or nudge its track", self.studio_source_name(l.source));
            }
            layers.push(clip::Layer { source, start: at, crop: l.crop, dest: l.dest });
        }
        Ok(clip::Compose { width, height, layers, audio: self.comp.audio.get() })
    }

    // ------------------------------------------------------------ editing

    /// One-click export settings: format, layout shape and size.
    pub fn comp_export_preset(self: &Rc<Self>, k: usize) {
        let ui = self.ui();
        // (canvas, format index, size index)
        let (canvas, fmt, size) = match k {
            0 => (1, 0, 1), // Shorts / TikTok / Reels: 9:16 MP4 1080×1920
            1 => (0, 0, 1), // YouTube: 16:9 MP4 1080p
            2 => (2, 0, 1), // Square: 1:1 MP4 1080
            _ => (self.comp.canvas.get(), 2, 3), // GIF for chat (480)
        };
        ui.set_studio_fmt(fmt);
        ui.set_studio_size(size);
        if canvas != self.comp.canvas.get() {
            self.comp_set_canvas(canvas);
        }
        self.studio_options_changed();
        self.toast(["Ready for Shorts, TikTok and Reels: 9:16, 1080×1920", "Ready for YouTube: 16:9, 1080p", "Square 1080×1080", "GIF, 480 px: small enough for chat"][k.min(3)]);
    }

    pub fn comp_set_canvas(self: &Rc<Self>, c: usize) {
        self.comp_checkpoint();
        self.comp.canvas.set(c.min(2));
        let n = self.comp.layers.borrow().len();
        if n == 1 {
            let mut layers = self.comp.layers.borrow_mut();
            layers[0].dest = Rect::FULL;
            let src = self.comp_src_aspect(layers[0].source);
            layers[0].crop = fit_crop(self.comp.canvas_aspect(), src, layers[0].crop.x + layers[0].crop.w / 2.0, 0.5, 1.0);
        } else {
            let mut layers = self.comp.layers.borrow_mut();
            for l in layers.iter_mut() {
                self.comp_refit(l);
            }
        }
        self.comp_areas();
        self.comp_sync();
    }

    pub fn comp_select(&self, i: usize) {
        if i < self.comp.layers.borrow().len() && i != self.comp.selected.get() {
            self.comp.selected.set(i);
            self.comp_sync();
        }
    }

    /// Moves a layer's region on the canvas.
    pub fn comp_move(&self, i: usize, x: f32, y: f32) {
        let others: Vec<Rect> = self.comp.layers.borrow().iter().enumerate().filter(|(j, _)| *j != i).map(|(_, l)| l.dest).collect();
        let mut guides = Vec::new();
        if let Some(l) = self.comp.layers.borrow_mut().get_mut(i) {
            let (r, g) = snap_move(clamp_rect(Rect { x, y, ..l.dest }), &others);
            l.dest = r;
            guides = g;
        }
        self.comp_show_guides(guides);
        self.comp.selected.set(i);
        self.comp_sync();
    }

    fn comp_show_guides(&self, g: Vec<(bool, f32)>) {
        self.comp.guides.set_vec(g.into_iter().map(|(vertical, pos)| GuideData { vertical, pos }).collect::<Vec<_>>());
    }

    // ------------------------------------------------------------ gestures and undo

    fn comp_snap(&self) -> Snap {
        Snap {
            canvas: self.comp.canvas.get(),
            layers: self.comp.layers.borrow().clone(),
            nudge: self.comp.nudge.borrow().clone(),
            audio: self.comp.audio.get(),
            selected: self.comp.selected.get(),
        }
    }

    /// Remembers the layout before a change (one undo step per drag or click).
    pub fn comp_checkpoint(&self) {
        let snap = self.comp_snap();
        let mut u = self.comp.undo.borrow_mut();
        u.push(snap);
        if u.len() > 100 {
            u.remove(0);
        }
        self.comp.redo.borrow_mut().clear();
        self.ui().set_comp_can_undo(true);
        self.ui().set_comp_can_redo(false);
    }

    fn comp_restore(self: &Rc<Self>, s: Snap) {
        self.comp.canvas.set(s.canvas);
        *self.comp.layers.borrow_mut() = s.layers;
        *self.comp.nudge.borrow_mut() = s.nudge;
        self.comp.audio.set(s.audio);
        self.comp.selected.set(s.selected);
        self.comp_players();
        self.comp_follow(true);
        self.comp_sync();
        self.comp_fit_range();
    }

    pub fn comp_undo(self: &Rc<Self>) {
        let Some(prev) = self.comp.undo.borrow_mut().pop() else { return };
        let now = self.comp_snap();
        self.comp.redo.borrow_mut().push(now);
        self.comp_restore(prev);
        self.ui().set_comp_can_undo(!self.comp.undo.borrow().is_empty());
        self.ui().set_comp_can_redo(true);
    }

    pub fn comp_redo(self: &Rc<Self>) {
        let Some(next) = self.comp.redo.borrow_mut().pop() else { return };
        let now = self.comp_snap();
        self.comp.undo.borrow_mut().push(now);
        self.comp_restore(next);
        self.ui().set_comp_can_undo(true);
        self.ui().set_comp_can_redo(!self.comp.redo.borrow().is_empty());
    }

    pub fn comp_gesture_begin(&self) {
        self.comp_checkpoint();
    }

    /// A drag ended: hide guides, keep in/out inside the covered range.
    pub fn comp_gesture_end(&self) {
        self.comp_show_guides(Vec::new());
        self.comp_fit_range();
    }

    /// Keeps in/out inside the part every layer covers.
    fn comp_fit_range(&self) {
        let (c0, c1) = self.comp_coverage();
        if self.comp_layer_count() > 1 {
            self.studio_clamp_range(c0, c1);
        }
    }

    /// Sets a layer's region from an edge or corner drag. An edge shared with
    /// a touching layer moves that layer's edge too (stacks stay gap-free);
    /// edges snap to the output's edges and middle and to other layers.
    pub fn comp_set_dest(&self, i: usize, x: f32, y: f32, w: f32, h: f32) {
        let mut rects: Vec<Rect> = self.comp.layers.borrow().iter().map(|l| l.dest).collect();
        if i >= rects.len() {
            return;
        }
        let old = rects[i];
        let others: Vec<Rect> = rects.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, r)| *r).collect();
        let (want, guides) = snap_edges(old, Rect { x, y, w, h }, &others);
        resize_shared(&mut rects, i, want);
        {
            let mut layers = self.comp.layers.borrow_mut();
            for (k, r) in rects.into_iter().enumerate() {
                if layers[k].dest != r {
                    layers[k].dest = r;
                    let mut l = layers[k];
                    self.comp_refit(&mut l);
                    layers[k] = l;
                }
            }
        }
        self.comp_show_guides(guides);
        self.comp.selected.set(i);
        self.comp_areas();
        self.comp_sync();
    }

    /// Resizes a layer's region; its crop follows the new shape.
    pub fn comp_resize(&self, i: usize, w: f32, h: f32) {
        if let Some(l) = self.comp.layers.borrow_mut().get_mut(i) {
            l.dest = clamp_rect(Rect { w: w.min(1.0 - l.dest.x), h: h.min(1.0 - l.dest.y), ..l.dest });
            self.comp_refit(l);
        }
        self.comp.selected.set(i);
        self.comp_areas();
        self.comp_sync();
    }

    /// Moves the picked area within the source.
    pub fn comp_crop_move(&self, i: usize, x: f32, y: f32) {
        if let Some(l) = self.comp.layers.borrow_mut().get_mut(i) {
            l.crop = clamp_rect(Rect { x, y, ..l.crop });
        }
        self.comp_sync();
    }

    /// Resizes the picked area (keeping the region's shape).
    pub fn comp_crop_resize(&self, i: usize, w: f32) {
        let mut layers = self.comp.layers.borrow_mut();
        let Some(l) = layers.get_mut(i) else { return };
        let ratio = self.comp_dest_aspect(l) / self.comp_src_aspect(l.source);
        let mut w = w.clamp(0.04, 1.0);
        let mut h = w / ratio;
        if h > 1.0 {
            h = 1.0;
            w = ratio;
        }
        l.crop = clamp_rect(Rect { w: w.min(1.0 - l.crop.x).max(0.04), h: h.min(1.0 - l.crop.y).max(0.04), ..l.crop });
        // Keep the shape exact after clamping to the frame's edge.
        let w2 = l.crop.h * ratio;
        if w2 <= 1.0 - l.crop.x {
            l.crop.w = w2;
        } else {
            l.crop.h = l.crop.w / ratio;
        }
        drop(layers);
        self.comp_areas();
        self.comp_sync();
    }

    /// A box drawn on the stream becomes the layer's area. The layer's
    /// region takes the box's shape (unless it fills the whole output, which
    /// keeps the output's shape and takes the box's surroundings).
    pub fn comp_crop_draw(&self, i: usize, x: f32, y: f32, w: f32, h: f32) {
        self.comp_checkpoint();
        if w < 0.02 || h < 0.02 {
            return;
        }
        let ca = self.comp.canvas_aspect();
        // A layer that touches another (a stack, side by side) or fills the
        // output keeps its shape, so the layout stays gap-free.
        let anchored = {
            let layers = self.comp.layers.borrow();
            match layers.get(i) {
                Some(l) => l.dest == Rect::FULL || layers.iter().enumerate().any(|(j, o)| j != i && touches(l.dest, o.dest)),
                None => return,
            }
        };
        let mut layers = self.comp.layers.borrow_mut();
        let Some(l) = layers.get_mut(i) else { return };
        let src = self.comp_src_aspect(l.source);
        let drawn = clamp_rect(Rect { x, y, w, h });
        if anchored {
            // Smallest region-shaped area that holds the drawn box.
            let ratio = self.comp_dest_aspect(l) / src; // normalized w/h of a region-shaped crop
            let (mut cw, mut ch) = (drawn.w, drawn.w / ratio);
            if ch < drawn.h {
                ch = drawn.h;
                cw = ch * ratio;
            }
            let scale = (1.0f32).min(1.0 / cw.max(ch));
            let (cw, ch) = (cw * scale, ch * scale);
            l.crop = clamp_rect(Rect { x: drawn.x + drawn.w / 2.0 - cw / 2.0, y: drawn.y + drawn.h / 2.0 - ch / 2.0, w: cw, h: ch });
        } else {
            l.crop = drawn;
            // Region shape = box shape (in pixels), keeping its width where possible.
            let box_aspect = drawn.w / drawn.h * src;
            let mut dw = l.dest.w;
            let mut dh = dw * ca / box_aspect;
            if dh > 1.0 - l.dest.y {
                dh = 1.0 - l.dest.y;
                dw = dh * box_aspect / ca;
            }
            if dw > 1.0 - l.dest.x {
                dw = 1.0 - l.dest.x;
                dh = dw * ca / box_aspect;
            }
            l.dest = clamp_rect(Rect { w: dw, h: dh, ..l.dest });
        }
        drop(layers);
        self.comp_areas();
        self.comp_sync();
    }

    pub fn comp_add(self: &Rc<Self>, k: usize) {
        self.comp_checkpoint();
        let Some(source) = self.comp.addable.borrow().get(k).copied() else { return };
        if self.comp.layers.borrow().len() >= MAX_LAYERS {
            self.toast("A clip holds up to 4 layers");
            return;
        }
        // New layer: picture-in-picture in the bottom right.
        let mut l = LayerState { source, crop: Rect::FULL, dest: Rect { x: 0.62, y: 0.62, w: 0.34, h: 0.34 } };
        self.comp_refit(&mut l);
        self.comp.layers.borrow_mut().push(l);
        self.comp.selected.set(self.comp.layers.borrow().len() - 1);
        self.comp_players();
        self.comp_sync();
        self.comp_fit_range();
    }

    /// The selected layer again, as a second area of the same buffer (e.g. its facecam).
    pub fn comp_duplicate(self: &Rc<Self>) {
        self.comp_checkpoint();
        let sel = self.comp.selected.get();
        let Some(mut l) = self.comp.layers.borrow().get(sel).copied() else { return };
        if self.comp.layers.borrow().len() >= MAX_LAYERS {
            self.toast("A clip holds up to 4 layers");
            return;
        }
        l.dest = Rect { x: 0.04, y: 0.04, w: 0.3, h: 0.3 };
        l.crop = Rect { x: 0.0, y: 0.0, w: 0.3, h: 0.3 };
        self.comp_refit(&mut l);
        self.comp.layers.borrow_mut().push(l);
        self.comp.selected.set(self.comp.layers.borrow().len() - 1);
        self.comp_areas();
        self.comp_sync();
    }

    pub fn comp_remove(self: &Rc<Self>, i: usize) {
        self.comp_checkpoint();
        if self.comp.layers.borrow().len() <= 1 {
            return;
        }
        self.comp.layers.borrow_mut().remove(i);
        let n = self.comp.layers.borrow().len();
        self.comp.selected.set(self.comp.selected.get().min(n - 1));
        if self.comp.audio.get() >= n || self.comp.audio.get() == i {
            self.comp.audio.set(0);
        }
        self.comp_players();
        self.comp_sync();
    }

    /// Moves a layer in the stacking order (0 = bottom).
    pub fn comp_reorder(&self, from: usize, to: usize) {
        let n = self.comp.layers.borrow().len();
        if from >= n || to >= n || from == to {
            return;
        }
        self.comp_checkpoint();
        let (sel, audio) = reorder(&mut self.comp.layers.borrow_mut(), from, to, self.comp.selected.get(), self.comp.audio.get());
        self.comp.selected.set(sel);
        self.comp.audio.set(audio);
        self.comp_sync();
    }

    /// Brings a layer to the top.
    pub fn comp_raise(&self, i: usize) {
        let mut layers = self.comp.layers.borrow_mut();
        if i >= layers.len() {
            return;
        }
        let l = layers.remove(i);
        layers.push(l);
        let top = layers.len() - 1;
        drop(layers);
        let audio = self.comp.audio.get();
        self.comp.audio.set(if audio == i { top } else if audio > i { audio - 1 } else { audio });
        self.comp.selected.set(top);
        self.comp_sync();
    }

    pub fn comp_set_audio(&self, i: usize) {
        if i < self.comp.layers.borrow().len() {
            self.comp.audio.set(i);
            self.comp_apply_audio();
            self.comp_sync();
        }
    }

    pub fn comp_nudge(&self, delta: f64) {
        let Some(src) = self.comp.layers.borrow().get(self.comp.selected.get()).map(|l| l.source) else { return };
        if Some(src) == self.comp_primary() {
            return;
        }
        {
            let mut n = self.comp.nudge.borrow_mut();
            let v = n.entry(src).or_insert(0.0);
            *v = if delta == 0.0 { 0.0 } else { ((*v + delta) * 10.0).round() / 10.0 };
        }
        self.comp_follow(true);
        self.comp_sync();
    }

    /// Ready-made layouts. They use the other buffers grabbed at the same moment.
    pub fn comp_preset(self: &Rc<Self>, k: usize) {
        self.comp_checkpoint();
        let Some(primary) = self.comp_primary() else { return };
        let other = self.studio_same_moment(primary).first().copied();
        let r = |x, y, w, h| Rect { x, y, w, h };
        let (canvas, plan): (usize, Vec<(u64, Rect, Option<Rect>)>) = match k {
            // Full: the main buffer fills the frame.
            0 => (self.comp.canvas.get(), vec![(primary, Rect::FULL, None)]),
            // Side by side (16:9).
            1 => match other {
                Some(o) => (0, vec![(primary, r(0.0, 0.0, 0.5, 1.0), None), (o, r(0.5, 0.0, 0.5, 1.0), None)]),
                None => return self.toast("Side by side needs a second stream: open 2+ in Multi-view, then Clip"),
            },
            // Stacked (9:16).
            2 => match other {
                Some(o) => (1, vec![(primary, r(0.0, 0.0, 1.0, 0.5), None), (o, r(0.0, 0.5, 1.0, 0.5), None)]),
                None => return self.toast("Stacked needs a second stream: open 2+ in Multi-view, then Clip"),
            },
            // Picture in picture (16:9).
            3 => match other {
                Some(o) => (0, vec![(primary, Rect::FULL, None), (o, r(0.64, 0.62, 0.33, 0.33), None)]),
                None => return self.toast("Picture-in-picture needs a second stream: open 2+ in Multi-view, then Clip"),
            },
            // Facecam on top + gameplay below (9:16), both from the main buffer.
            _ => (1, vec![(primary, r(0.0, 0.0, 1.0, 0.36), Some(r(0.0, 0.0, 0.28, 0.28))), (primary, r(0.0, 0.36, 1.0, 0.64), None)]),
        };
        self.comp.canvas.set(canvas);
        let mut layers = Vec::new();
        for (source, dest, crop) in plan {
            let mut l = LayerState { source, crop: crop.unwrap_or(Rect::FULL), dest };
            self.comp_refit(&mut l);
            if crop.is_some() {
                // Keep the suggested corner (top left) for the facecam.
                l.crop.x = 0.0;
                l.crop.y = 0.0;
            }
            layers.push(l);
        }
        *self.comp.layers.borrow_mut() = layers;
        self.comp.selected.set(if k == 4 { 0 } else { 0 });
        self.comp.audio.set(0);
        self.comp_players();
        self.comp_sync();
        self.comp_fit_range();
        if k == 4 {
            self.toast("Cam + game: draw a box around the facecam on the stream (left)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reorder_keeps_selection_and_audio() {
        let mut v = vec!['a', 'b', 'c', 'd'];
        // Move bottom ('a') to top; selected was 'c' (2), audio 'a' (0).
        let (sel, au) = reorder(&mut v, 0, 3, 2, 0);
        assert_eq!(v, vec!['b', 'c', 'd', 'a']);
        assert_eq!((v[sel], v[au]), ('c', 'a'));
        let (sel, au) = reorder(&mut v, 3, 1, sel, au);
        assert_eq!(v, vec!['b', 'a', 'c', 'd']);
        assert_eq!((v[sel], v[au]), ('c', 'a'));
    }

    #[test]
    fn shared_edge_moves_both() {
        // Stack: top 0–0.36, bottom 0.36–1.
        let mut r = vec![Rect { x: 0.0, y: 0.0, w: 1.0, h: 0.36 }, Rect { x: 0.0, y: 0.36, w: 1.0, h: 0.64 }];
        resize_shared(&mut r, 0, Rect { x: 0.0, y: 0.0, w: 1.0, h: 0.30 });
        assert!((r[0].h - 0.30).abs() < 1e-6 && (r[1].y - 0.30).abs() < 1e-6 && (r[1].h - 0.70).abs() < 1e-6);
        // From the other side, and limited by the neighbour's minimum size.
        resize_shared(&mut r, 1, Rect { x: 0.0, y: 0.01, w: 1.0, h: 0.99 });
        assert!((r[0].h - MIN_SIZE).abs() < 1e-6 && (r[1].y - MIN_SIZE).abs() < 1e-6);
        // Side by side.
        let mut r = vec![Rect { x: 0.0, y: 0.0, w: 0.5, h: 1.0 }, Rect { x: 0.5, y: 0.0, w: 0.5, h: 1.0 }];
        resize_shared(&mut r, 1, Rect { x: 0.6, y: 0.0, w: 0.4, h: 1.0 });
        assert!((r[0].w - 0.6).abs() < 1e-6 && (r[1].x - 0.6).abs() < 1e-6);
        // A free layer's edge doesn't drag others.
        let mut r = vec![Rect::FULL, Rect { x: 0.6, y: 0.6, w: 0.3, h: 0.3 }];
        resize_shared(&mut r, 1, Rect { x: 0.5, y: 0.6, w: 0.4, h: 0.3 });
        assert_eq!(r[0], Rect::FULL);
    }

    #[test]
    fn snapping() {
        let (r, g) = snap_move(Rect { x: 0.008, y: 0.3, w: 0.3, h: 0.3 }, &[]);
        assert_eq!(r.x, 0.0);
        assert!(g.contains(&(true, 0.0)));
        // Center line.
        let (r, _) = snap_move(Rect { x: 0.355, y: 0.3, w: 0.3, h: 0.3 }, &[]);
        assert!((r.x - 0.35).abs() < 1e-6);
        let (r, g) = snap_edges(Rect { x: 0.1, y: 0.1, w: 0.3, h: 0.3 }, Rect { x: 0.1, y: 0.1, w: 0.395, h: 0.3 }, &[]);
        assert!((r.w - 0.4).abs() < 1e-6 && g == vec![(true, 0.5)]);
    }

    #[test]
    fn crops_match_shapes() {
        // 9:16 area out of a 16:9 frame: full height, 0.316 of the width, centered.
        let r = fit_crop(9.0 / 16.0, 16.0 / 9.0, 0.5, 0.5, 1.0);
        assert!((r.h - 1.0).abs() < 1e-6 && (r.w - 0.3164).abs() < 1e-3 && (r.x - (1.0 - r.w) / 2.0).abs() < 1e-6);
        // Same shape as the frame: everything.
        assert_eq!(fit_crop(16.0 / 9.0, 16.0 / 9.0, 0.5, 0.5, 1.0), Rect::FULL);
        // Wide area from the top-left corner stays inside the frame.
        let r = fit_crop(3.0, 16.0 / 9.0, 0.0, 0.0, 0.5);
        assert!(r.x == 0.0 && r.y == 0.0 && r.w <= 1.0 && r.h <= 1.0);
        let c = clamp_rect(Rect { x: 0.9, y: -0.2, w: 0.3, h: 0.3 });
        assert!((c.x - 0.7).abs() < 1e-6 && c.y == 0.0);
    }
}
