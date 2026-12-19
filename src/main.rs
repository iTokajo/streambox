#![cfg_attr(windows, windows_subsystem = "windows")]
//! Streambox: watch several Twitch streams at once, hear the one you pick,
//! and cut your own clips from a replay buffer or past broadcasts.
//!
//! Threading model (keep it):
//! - The UI thread owns `App` (Rc/RefCell, no locks) and every Slint object.
//! - Network, disk and ffmpeg work runs on `std::thread`s with an `Arc<Ctx>`,
//!   and hands results back with `with_app`, which runs on the UI thread.
//! - Every navigation bumps `epoch`; panes and the studio have their own ids
//!   and epochs, so a slow response never lands in the wrong place.

mod api;
mod auth;
mod chat;
mod clip;
mod compose;
mod config;
mod demo;
mod hls;
mod model;
mod mpv;
mod recorder;
mod studio;
mod thumbs;
mod timeline;
mod views;

use config::Config;
use model::{Layout, Page, Route};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

slint::include_modules!();

/// Thread-safe context shared with background jobs.
pub struct Ctx {
    api: Arc<api::Client>,
    thumbs: thumbs::Loader,
    config: Mutex<Config>,
}

/// One entry of the back stack. Pages stay cached, so going back is instant.
struct View {
    route: Route,
    title: String,
    nav: i32,
    page: Option<Page>,
}

pub struct App {
    ui: slint::Weak<AppWindow>,
    ctx: Arc<Ctx>,
    stack: RefCell<Vec<View>>,
    epoch: Cell<u64>,
    loading_more: Cell<bool>,
    rows: RefCell<Rc<VecModel<RowData>>>,
    /// Item models of grid and shelf rows, by row position. A long grid is
    /// one row per loaded page, so far-away pages can drop their images.
    chunks: RefCell<HashMap<usize, Rc<VecModel<ItemData>>>>,
    images: RefCell<HashMap<(String, u32, u32), Image>>,
    images_bytes: Cell<usize>,
    row_images: RefCell<Vec<Option<Vec<(String, (f32, f32), Target)>>>>,
    loaded_rows: RefCell<std::collections::BTreeSet<usize>>,
    rail: Rc<VecModel<RailData>>,
    rail_logins: RefCell<Vec<String>>,
    /// Multi-view and chat (views.rs).
    pub mv: views::MultiView,
    /// Clip studio (studio.rs).
    pub studio: studio::Studio,
    /// The studio's layers (compose.rs).
    pub comp: compose::Comp,
    status_epoch: Cell<u64>,
    /// Cancels a sign-in in progress.
    login_cancel: RefCell<Option<Arc<std::sync::atomic::AtomicBool>>>,
}

#[derive(Default)]
struct Pending {
    next: u64,
    callbacks: HashMap<u64, Box<dyn FnOnce(&Rc<App>, Image)>>,
}

thread_local! {
    static PENDING: RefCell<Pending> = RefCell::new(Pending::default());
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Runs `f` with the app on the UI thread. Safe to call from any thread.
pub fn with_app(f: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(app) = APP.with(|a| a.borrow().clone()) {
            f(&app);
        }
    });
}

/// Hands rendered video frames to the UI one at a time: only the newest frame
/// waits, so a slow redraw never builds a backlog.
pub fn frame_sink(deliver: impl Fn(&Rc<App>, Image) + Send + Sync + 'static) -> impl Fn(mpv::Frame) + Send + 'static {
    use std::sync::atomic::{AtomicBool, Ordering};
    let slot: Arc<Mutex<Option<mpv::Frame>>> = Default::default();
    let pending = Arc::new(AtomicBool::new(false));
    let deliver = Arc::new(deliver);
    // STREAMBOX_DEBUG: frames rendered by mpv vs. shown by the UI, every 5 s.
    let stats = std::env::var_os("STREAMBOX_DEBUG").map(|_| Arc::new((std::sync::atomic::AtomicU32::new(0), std::sync::atomic::AtomicU32::new(0), Mutex::new(std::time::Instant::now()))));
    move |frame| {
        if let Some(st) = &stats {
            st.0.fetch_add(1, Ordering::Relaxed);
            let mut t = st.2.lock().unwrap();
            if t.elapsed() >= Duration::from_secs(5) {
                let secs = t.elapsed().as_secs_f32();
                eprintln!(
                    "fps {}x{}: rendered {:.1}, shown {:.1}",
                    frame.width(),
                    frame.height(),
                    st.0.swap(0, Ordering::Relaxed) as f32 / secs,
                    st.1.swap(0, Ordering::Relaxed) as f32 / secs
                );
                *t = std::time::Instant::now();
            }
        }
        let shown = stats.clone();
        *slot.lock().unwrap() = Some(frame);
        if !pending.swap(true, Ordering::AcqRel) {
            let (slot, pending, deliver, shown) = (slot.clone(), pending.clone(), deliver.clone(), shown);
            let _ = slint::invoke_from_event_loop(move || {
                pending.store(false, Ordering::Release);
                let Some(frame) = slot.lock().unwrap().take() else { return };
                if let Some(st) = &shown {
                    st.1.fetch_add(1, Ordering::Relaxed);
                }
                if let Some(app) = APP.with(|a| a.borrow().clone()) {
                    deliver(&app, Image::from_rgb8(frame));
                }
            });
        }
    }
}

const MAX_STACK: usize = 50;
const CARD_WIDTH: f32 = 300.0;
const DEFAULT_ASPECT: f32 = 9.0 / 16.0;
/// Rows (a grid row is a whole page of cards) around the visible one whose images stay loaded.
const KEEP_ROWS: usize = 3;
const MAX_DECODED_BYTES: usize = 96 << 20;
pub const BUFFER_SECS: [u32; 4] = [30, 60, 120, 300];
pub const RECORD_QUALITY: [&str; 4] = ["source", "720", "480", "off"];
pub const MAX_PANE_HEIGHT: [u32; 3] = [0, 720, 480];

fn aspect(sec: &model::Section) -> f32 {
    if sec.image_aspect > 0.0 { sec.image_aspect } else { DEFAULT_ASPECT }
}

pub fn letter(title: &str) -> String {
    title.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().to_string()).unwrap_or_default()
}

fn item_data(it: &model::Item, index: usize) -> ItemData {
    ItemData {
        title: it.title.as_str().into(),
        subtitle: it.subtitle.as_str().into(),
        meta: it.meta.as_str().into(),
        body: it.body.as_str().into(),
        badge: it.badge.as_str().into(),
        thumb: Image::default(),
        has_thumb: false,
        has_image: !it.image.is_empty(),
        letter: letter(if it.subtitle.is_empty() || !it.live { &it.title } else { &it.subtitle }).into(),
        index: index as i32,
        live: it.live,
        tags: it.tags.as_str().into(),
        show_avatar: !it.avatar.is_empty() && it.live,
        avatar: Image::default(),
        has_avatar: false,
        can_add: it.live && !it.channel.is_empty(),
        round: !it.live && !it.avatar.is_empty(),
    }
}

fn row(kind: i32) -> RowData {
    RowData { kind, aspect: DEFAULT_ASPECT, ..Default::default() }
}

fn message_row(text: &str, retry: bool) -> RowData {
    RowData { kind: 5, title: text.into(), retry, aspect: DEFAULT_ASPECT, ..Default::default() }
}

impl App {
    pub fn ui(&self) -> AppWindow {
        self.ui.upgrade().expect("window alive")
    }

    pub fn scale(&self) -> f32 {
        self.ui().window().scale_factor()
    }

    pub fn demo(&self) -> bool {
        self.ctx.api.is_demo()
    }

    /// A message in the status bar that clears itself after a few seconds.
    pub fn toast(self: &Rc<Self>, text: &str) {
        self.ui().set_status(text.into());
        let e = self.status_epoch.get() + 1;
        self.status_epoch.set(e);
        let w = Rc::downgrade(self);
        slint::Timer::single_shot(Duration::from_secs(4), move || {
            if let Some(app) = w.upgrade()
                && app.status_epoch.get() == e
            {
                app.ui().set_status(if app.demo() { "Demo mode: sample data, no network".into() } else { "".into() });
            }
        });
    }

    // ------------------------------------------------------------ navigation

    fn navigate(self: &Rc<Self>, nav: usize) {
        let Some((label, key, _)) = api::NAV.get(nav) else { return };
        self.stack.borrow_mut().clear();
        self.ctx.config.lock().unwrap().start_nav = nav;
        self.push(Route::Nav(key.to_string()), label, nav as i32);
    }

    fn search(self: &Rc<Self>, query: String) {
        let query = query.trim().to_string();
        if query.is_empty() {
            return;
        }
        self.push(Route::Search(query.clone()), &format!("Search: {query}"), -1);
    }

    fn item(&self, section: usize, index: usize) -> Option<model::Item> {
        let stack = self.stack.borrow();
        let page = stack.last().and_then(|v| v.page.as_ref())?;
        page.sections.get(section).and_then(|s| s.items.get(index)).cloned()
    }

    fn open(self: &Rc<Self>, section: usize, index: usize) {
        let Some(it) = self.item(section, index) else { return };
        if let Some(id) = it.id.strip_prefix("vod:") {
            self.studio_open_vod(id.to_string(), it.title.clone(), it.subtitle.clone());
            return;
        }
        self.push(Route::Item(it.id.clone()), &it.title, -1);
    }

    pub fn open_channel(self: &Rc<Self>, login: &str) {
        self.ui().set_view(0);
        self.push(Route::Item(format!("ch:{login}")), login, -1);
    }

    fn add_from_card(self: &Rc<Self>, section: usize, index: usize) {
        if let Some(it) = self.item(section, index)
            && !it.channel.is_empty()
        {
            self.add_pane(&it.channel);
        }
    }

    fn push(self: &Rc<Self>, route: Route, title: &str, nav: i32) {
        {
            let mut stack = self.stack.borrow_mut();
            stack.push(View { route, title: title.to_string(), nav, page: None });
            if stack.len() > MAX_STACK {
                stack.remove(0);
            }
        }
        self.show_top();
    }

    fn go_back(self: &Rc<Self>) {
        if self.stack.borrow().len() < 2 {
            return;
        }
        self.stack.borrow_mut().pop();
        self.show_top();
    }

    fn reload(self: &Rc<Self>) {
        if let Some(v) = self.stack.borrow_mut().last_mut() {
            v.page = None;
        }
        self.show_top();
    }

    fn show_top(self: &Rc<Self>) {
        self.epoch.set(self.epoch.get() + 1);
        self.loading_more.set(false);
        let ui = self.ui();
        let (route, cached) = {
            let stack = self.stack.borrow();
            let Some(v) = stack.last() else { return };
            ui.set_page_title(v.title.as_str().into());
            ui.set_nav_selected(v.nav);
            ui.set_can_go_back(stack.len() > 1);
            (v.route.clone(), v.page.is_some())
        };
        ui.invoke_scroll_to_top();
        if cached {
            ui.set_loading(false);
            self.render();
            return;
        }
        ui.set_loading(true);
        self.set_rows(vec![]);
        let (ctx, epoch) = (self.ctx.clone(), self.epoch.get());
        let favorites = ctx.config.lock().unwrap().favorites.clone();
        std::thread::spawn(move || {
            let result = ctx.api.page(&route, None, &favorites);
            with_app(move |app| app.page_loaded(epoch, result));
        });
    }

    fn page_loaded(self: &Rc<Self>, epoch: u64, result: anyhow::Result<Page>) {
        if epoch != self.epoch.get() {
            return;
        }
        self.ui().set_loading(false);
        match result {
            Ok(page) => {
                if let Some(v) = self.stack.borrow_mut().last_mut() {
                    if !page.title.is_empty() {
                        v.title = page.title.clone();
                    }
                    v.page = Some(page);
                }
                if let Some(v) = self.stack.borrow().last() {
                    self.ui().set_page_title(v.title.as_str().into());
                }
                self.render();
            }
            Err(e) => {
                eprintln!("load failed: {e:#}");
                self.set_rows(vec![message_row(&format!("{e:#}"), true)]);
            }
        }
    }

    fn load_more(self: &Rc<Self>) {
        if self.loading_more.get() || self.ui().get_loading() || self.ui().get_view() != 0 {
            return;
        }
        let (route, token) = {
            let stack = self.stack.borrow();
            let Some(v) = stack.last() else { return };
            let Some(token) = v.page.as_ref().and_then(|p| p.continuation.clone()) else { return };
            (v.route.clone(), token)
        };
        self.loading_more.set(true);
        self.push_row(row(6));
        let (ctx, epoch) = (self.ctx.clone(), self.epoch.get());
        std::thread::spawn(move || {
            let result = ctx.api.page(&route, Some(&token), &[]);
            with_app(move |app| app.more_loaded(epoch, result));
        });
    }

    fn more_loaded(self: &Rc<Self>, epoch: u64, result: anyhow::Result<Page>) {
        if epoch != self.epoch.get() {
            return;
        }
        self.loading_more.set(false);
        let rows = self.rows.borrow().clone();
        if rows.row_count() > 0 && rows.row_data(rows.row_count() - 1).is_some_and(|r| r.kind == 6) {
            rows.remove(rows.row_count() - 1);
        }
        let more = match result {
            Ok(p) => p,
            Err(e) => {
                eprintln!("load more failed: {e:#}");
                self.toast(&format!("Could not load more: {e}"));
                return;
            }
        };
        enum Add {
            Extend(usize, usize, Vec<model::Item>),
            New(usize, model::Section),
        }
        let adds = {
            let mut stack = self.stack.borrow_mut();
            let Some(page) = stack.last_mut().and_then(|v| v.page.as_mut()) else { return };
            page.continuation = more.continuation;
            let mut adds = Vec::new();
            for (i, sec) in more.sections.into_iter().enumerate() {
                let extend = i == 0 && page.sections.last().is_some_and(|l| l.layout == sec.layout);
                if extend {
                    let s = page.sections.len() - 1;
                    adds.push(Add::Extend(s, page.sections[s].items.len(), sec.items.clone()));
                    page.sections[s].items.extend(sec.items);
                } else {
                    page.sections.push(sec.clone());
                    adds.push(Add::New(page.sections.len() - 1, sec));
                }
            }
            adds
        };
        for add in adds {
            match add {
                Add::Extend(s, start, items) => self.append_items(s, start, &items),
                Add::New(s, sec) => self.add_section(s, &sec),
            }
        }
    }

    // ------------------------------------------------------------ rendering

    fn set_rows(&self, rows: Vec<RowData>) {
        let model = Rc::new(VecModel::from(rows));
        self.ui().set_rows(ModelRc::from(model.clone()));
        *self.rows.borrow_mut() = model;
        self.chunks.borrow_mut().clear();
        self.row_images.borrow_mut().clear();
        self.loaded_rows.borrow_mut().clear();
    }

    fn push_row(&self, mut r: RowData) -> usize {
        let rows = self.rows.borrow().clone();
        r.row = rows.row_count() as i32;
        rows.push(r);
        rows.row_count() - 1
    }

    fn render(self: &Rc<Self>) {
        self.set_rows(vec![]);
        let (page, title) = match self.stack.borrow().last() {
            Some(v) => match v.page.clone() {
                Some(p) => (p, v.title.clone()),
                None => return,
            },
            None => return,
        };
        if !page.key.is_empty() {
            let mut hdr = row(4);
            hdr.title = page.title.as_str().into();
            hdr.body = page.body.as_str().into();
            hdr.item.subtitle = page.subtitle.as_str().into();
            hdr.item.letter = letter(&page.title).into();
            hdr.key = page.key.as_str().into();
            hdr.fav = self.is_favorite(&page.key);
            hdr.section = -1;
            let pos = self.push_row(hdr);
            self.request_image(page.image.clone(), (96.0, 96.0), Target::Row(pos));
        } else {
            self.push_row(RowData { title: title.as_str().into(), body: page.subtitle.as_str().into(), ..row(8) });
        }
        for (s, sec) in page.sections.iter().enumerate() {
            self.add_section(s, sec);
        }
        if page.sections.iter().all(|s| s.items.is_empty()) && page.body.is_empty() && page.subtitle.is_empty() {
            self.push_row(message_row("Nothing here right now.", false));
        }
    }

    fn add_section(self: &Rc<Self>, s: usize, sec: &model::Section) {
        if !sec.title.is_empty() {
            self.push_row(RowData { title: sec.title.as_str().into(), section: s as i32, ..row(0) });
        }
        self.append_items(s, 0, &sec.items);
    }

    /// Adds `items` (which start at `start` in section `s`): a new grid or
    /// shelf row for them, or one list row each.
    fn append_items(self: &Rc<Self>, s: usize, start: usize, items: &[model::Item]) {
        let (a, layout) = {
            let stack = self.stack.borrow();
            let sec = stack.last().and_then(|v| v.page.as_ref()).and_then(|p| p.sections.get(s));
            (sec.map_or(DEFAULT_ASPECT, aspect), sec.map_or(Layout::Grid, |x| x.layout))
        };
        match layout {
            Layout::Grid | Layout::Shelf => {
                let model = Rc::new(VecModel::from(items.iter().enumerate().map(|(k, it)| item_data(it, start + k)).collect::<Vec<_>>()));
                let kind = if layout == Layout::Grid { 2 } else { 1 };
                let pos = self.push_row(RowData { items: ModelRc::from(model.clone()), section: s as i32, aspect: a, ..row(kind) });
                self.chunks.borrow_mut().insert(pos, model);
                let w = if a > 1.0 { 180.0 } else { CARD_WIDTH };
                let mut imgs = Vec::new();
                for (k, it) in items.iter().enumerate() {
                    // Offline channels: their square picture, drawn round.
                    let size = if !it.live && !it.avatar.is_empty() { (110.0, 110.0) } else { (w, w * a) };
                    imgs.push((it.image.clone(), size, Target::Item(pos, k)));
                    if !it.avatar.is_empty() && it.live {
                        imgs.push((it.avatar.clone(), (40.0, 40.0), Target::Avatar(pos, k)));
                    }
                }
                self.lazy_images(pos, imgs);
            }
            Layout::List | Layout::Feed => {
                for (k, it) in items.iter().enumerate() {
                    let pos = self.push_row(RowData { item: item_data(it, start + k), section: s as i32, aspect: a, ..row(3) });
                    self.lazy_images(pos, vec![(it.image.clone(), (160.0, 90.0), Target::Row(pos))]);
                }
            }
        }
    }

    // ------------------------------------------------------------ favorites

    fn is_favorite(&self, login: &str) -> bool {
        self.ctx.config.lock().unwrap().favorites.iter().any(|f| f.eq_ignore_ascii_case(login))
    }

    fn header_fav(self: &Rc<Self>) {
        let key = self.stack.borrow().last().and_then(|v| v.page.as_ref()).map(|p| p.key.clone()).unwrap_or_default();
        if key.is_empty() {
            return;
        }
        let now_fav = {
            let mut c = self.ctx.config.lock().unwrap();
            if let Some(i) = c.favorites.iter().position(|f| f.eq_ignore_ascii_case(&key)) {
                c.favorites.remove(i);
                false
            } else {
                c.favorites.push(key.to_lowercase());
                true
            }
        };
        self.ctx.config.lock().unwrap().save();
        let rows = self.rows.borrow().clone();
        if let Some(mut r) = rows.row_data(0)
            && r.kind == 4
        {
            r.fav = now_fav;
            rows.set_row_data(0, r);
        }
        self.refresh_rail();
    }

    fn header_watch(self: &Rc<Self>) {
        let key = self.stack.borrow().last().and_then(|v| v.page.as_ref()).map(|p| p.key.clone()).unwrap_or_default();
        if !key.is_empty() {
            self.add_pane(&key);
            self.ui().set_view(1);
            self.view_changed();
        }
    }

    /// Reloads the left rail: favorites with their avatars, live ones first.
    fn refresh_rail(self: &Rc<Self>) {
        let ctx = self.ctx.clone();
        let mut favorites = ctx.config.lock().unwrap().favorites.clone();
        std::thread::spawn(move || {
            // Signed in: the live channels you follow join your favorites.
            for l in ctx.api.followed_live_logins() {
                if !favorites.iter().any(|f| f.eq_ignore_ascii_case(&l)) {
                    favorites.push(l);
                }
            }
            let page = if favorites.is_empty() {
                Ok(Page::default())
            } else {
                ctx.api.page(&Route::Nav("favorites".into()), None, &favorites)
            };
            with_app(move |app| {
                let Ok(page) = page else { return };
                let items: Vec<model::Item> = page.sections.into_iter().flat_map(|s| s.items).collect();
                app.rail.set_vec(
                    items
                        .iter()
                        .map(|it| RailData {
                            letter: letter(&it.channel).into(),
                            avatar: Image::default(),
                            has_avatar: false,
                            live: it.live,
                            name: if it.live { format!("{} (live)", it.channel) } else { it.channel.clone() }.into(),
                        })
                        .collect::<Vec<_>>(),
                );
                *app.rail_logins.borrow_mut() = items.iter().map(|i| i.channel.clone()).collect();
                for (i, it) in items.iter().enumerate() {
                    let login = it.channel.clone();
                    app.load_image(it.avatar.clone(), (30.0, 30.0), move |app, img| {
                        if app.rail_logins.borrow().get(i) == Some(&login)
                            && let Some(mut r) = app.rail.row_data(i)
                        {
                            r.avatar = img;
                            r.has_avatar = true;
                            app.rail.set_row_data(i, r);
                        }
                    });
                }
            });
        });
    }

    fn rail_open(self: &Rc<Self>, i: usize) {
        let login = self.rail_logins.borrow().get(i).cloned();
        if let Some(l) = login {
            self.open_channel(&l);
        }
    }

    pub fn view_changed(self: &Rc<Self>) {
        let v = self.ui().get_view();
        self.mv_visible(v == 1);
        if v == 2 {
            self.studio_refresh_clips();
        }
    }

    // ------------------------------------------------------------ images

    pub fn load_image(self: &Rc<Self>, url: String, size: (f32, f32), done: impl FnOnce(&Rc<App>, Image) + 'static) {
        if url.is_empty() || url.starts_with("demo:") {
            return;
        }
        let scale = self.scale();
        let (w, h) = ((size.0 * scale) as u32, (size.1 * scale) as u32);
        if let Some(img) = self.images.borrow().get(&(url.clone(), w, h)).cloned() {
            done(self, img);
            return;
        }
        let id = PENDING.with(|p| {
            let mut p = p.borrow_mut();
            p.next += 1;
            let id = p.next;
            p.callbacks.insert(id, Box::new(done));
            id
        });
        self.ctx.thumbs.request(url.clone(), w, h, move |path| {
            with_app(move |app| {
                let Some(cb) = PENDING.with(|p| p.borrow_mut().callbacks.remove(&id)) else { return };
                let Ok(img) = Image::load_from_path(&path) else { return };
                let size = img.size();
                let bytes = (size.width * size.height * 4) as usize;
                let mut images = app.images.borrow_mut();
                if app.images_bytes.get() + bytes > MAX_DECODED_BYTES {
                    images.clear();
                    app.images_bytes.set(0);
                }
                images.insert((url, w, h), img.clone());
                app.images_bytes.set(app.images_bytes.get() + bytes);
                drop(images);
                cb(app, img);
            });
        });
    }

    fn request_image(self: &Rc<Self>, url: String, size: (f32, f32), target: Target) {
        let epoch = self.epoch.get();
        self.load_image(url, size, move |app, img| {
            if epoch == app.epoch.get() {
                app.set_image(target, Some(img));
            }
        });
    }

    /// Registers a row's images; they load when the ListView creates the row
    /// (or right away for the first rows) and are dropped when it is far off.
    fn lazy_images(self: &Rc<Self>, pos: usize, imgs: Vec<(String, (f32, f32), Target)>) {
        let imgs: Vec<_> = imgs.into_iter().filter(|i| !i.0.is_empty()).collect();
        if imgs.is_empty() {
            return;
        }
        {
            let mut ri = self.row_images.borrow_mut();
            if ri.len() <= pos {
                ri.resize(pos + 1, None);
            }
            ri[pos] = Some(imgs);
        }
        if pos < 6 {
            self.load_row(pos);
        }
    }

    fn load_row(self: &Rc<Self>, pos: usize) {
        let Some(imgs) = self.row_images.borrow().get(pos).cloned().flatten() else { return };
        if self.loaded_rows.borrow_mut().insert(pos) {
            for (url, size, target) in imgs {
                self.request_image(url, size, target);
            }
        }
    }

    fn row_visible(self: &Rc<Self>, pos: usize) {
        let n = self.row_images.borrow().len();
        for i in pos.saturating_sub(2)..(pos + 4).min(n) {
            self.load_row(i);
        }
        let far: Vec<usize> =
            self.loaded_rows.borrow().iter().copied().filter(|&i| i + KEEP_ROWS < pos || i > pos + KEEP_ROWS).collect();
        for i in far {
            self.loaded_rows.borrow_mut().remove(&i);
            let imgs = self.row_images.borrow().get(i).cloned().flatten().unwrap_or_default();
            for (_, _, target) in imgs {
                self.set_image(target, None);
            }
        }
    }

    fn set_image(&self, target: Target, img: Option<Image>) {
        let has = img.is_some();
        let img = img.unwrap_or_default();
        match target {
            Target::Item(row, i) | Target::Avatar(row, i) => {
                let Some(m) = self.chunks.borrow().get(&row).cloned() else { return };
                if let Some(mut d) = m.row_data(i) {
                    if matches!(target, Target::Avatar(..)) {
                        if !has && !d.has_avatar {
                            return;
                        }
                        d.avatar = img;
                        d.has_avatar = has;
                    } else {
                        if !has && !d.has_thumb {
                            return;
                        }
                        d.thumb = img;
                        d.has_thumb = has;
                    }
                    m.set_row_data(i, d);
                }
            }
            Target::Row(pos) => {
                let rows = self.rows.borrow().clone();
                if let Some(mut r) = rows.row_data(pos)
                    && (has || r.item.has_thumb)
                {
                    r.item.thumb = img;
                    r.item.has_thumb = has;
                    rows.set_row_data(pos, r);
                }
            }
        }
    }

    fn current_web_url(&self) -> String {
        let stack = self.stack.borrow();
        stack.last().and_then(|v| v.page.as_ref()).map(|p| p.web_url.clone()).unwrap_or_default()
    }

    // ------------------------------------------------------------ account

    /// Restores a saved sign-in, checking it with Twitch in the background.
    fn restore_session(self: &Rc<Self>) {
        let sess = self.ctx.config.lock().unwrap().session.clone();
        if sess.access_token.is_empty() || self.demo() {
            return;
        }
        self.apply_session(Some(api::Session {
            token: sess.access_token.clone(),
            user_id: sess.user_id.clone(),
            login: sess.user_name.clone(),
            device_id: sess.device_id.clone(),
        }));
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let r = auth::validate(ctx.api.agent(), &sess.access_token);
            with_app(move |app| {
                if let Err(e) = r
                    && e.to_string() == "signed out"
                {
                    app.toast("Your Twitch sign-in expired. Log in again.");
                    app.forget_session();
                }
            });
        });
    }

    fn apply_session(self: &Rc<Self>, s: Option<api::Session>) {
        let ui = self.ui();
        ui.set_signed_in(s.is_some());
        ui.set_user_name(s.as_ref().map(|s| s.login.clone()).unwrap_or_default().into());
        self.ctx.api.set_session(s);
        self.mv_session_changed();
    }

    fn forget_session(self: &Rc<Self>) {
        {
            let mut c = self.ctx.config.lock().unwrap();
            c.session = Default::default();
            c.save();
        }
        self.apply_session(None);
    }

    fn login_start(self: &Rc<Self>) {
        let ui = self.ui();
        if self.demo() {
            ui.set_login_status("Demo mode: sign-in needs the network".into());
            ui.set_show_login(true);
            return;
        }
        if let Some(c) = self.login_cancel.borrow_mut().take() {
            c.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *self.login_cancel.borrow_mut() = Some(cancel.clone());
        ui.set_login_code("".into());
        ui.set_login_url("".into());
        ui.set_login_status("Asking Twitch for a code…".into());
        ui.set_show_login(true);
        let device_id = {
            let mut c = self.ctx.config.lock().unwrap();
            if c.session.device_id.is_empty() {
                c.session.device_id = auth::new_device_id();
            }
            c.session.device_id.clone()
        };
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let agent = ctx.api.agent().clone();
            let code = auth::start(&agent, &device_id);
            let shown = code.as_ref().map(|c| (c.user_code.clone(), c.verification_uri.clone())).map_err(|e| e.to_string());
            with_app(move |app| match shown {
                Ok((user, url)) => {
                    let ui = app.ui();
                    ui.set_login_code(user.into());
                    ui.set_login_url(url.into());
                    ui.set_login_status("Waiting for you to enter the code on Twitch…".into());
                }
                Err(e) => app.ui().set_login_status(e.into()),
            });
            let Ok(code) = code else { return };
            let r = auth::poll(&agent, &device_id, &code, &cancel);
            with_app(move |app| app.login_done(r, device_id));
        });
    }

    fn login_done(self: &Rc<Self>, r: anyhow::Result<auth::Identity>, device_id: String) {
        let ui = self.ui();
        match r {
            Ok(id) => {
                {
                    let mut c = self.ctx.config.lock().unwrap();
                    c.session.user_name = id.login.clone();
                    c.session.user_id = id.user_id.clone();
                    c.session.access_token = id.access_token.clone();
                    c.session.refresh_token = id.refresh_token.clone();
                    c.session.device_id = device_id.clone();
                    c.save();
                }
                ui.set_show_login(false);
                self.apply_session(Some(api::Session { token: id.access_token, user_id: id.user_id, login: id.login.clone(), device_id }));
                self.toast(&format!("Logged in as {}", id.login));
                self.refresh_rail();
                if self.stack.borrow().last().is_some_and(|v| v.route == Route::Nav("following".into())) {
                    self.reload();
                }
            }
            Err(e) if e.to_string() == "cancelled" => {}
            Err(e) => ui.set_login_status(format!("{e}").into()),
        }
    }

    fn login_cancel(&self) {
        if let Some(c) = self.login_cancel.borrow_mut().take() {
            c.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.ui().set_show_login(false);
    }

    fn logout(self: &Rc<Self>) {
        let token = self.ctx.config.lock().unwrap().session.access_token.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || auth::revoke(ctx.api.agent(), &token));
        self.forget_session();
        self.toast("Logged out");
        self.refresh_rail();
    }

    // ------------------------------------------------------------ settings

    fn settings_changed(self: &Rc<Self>) {
        let ui = self.ui();
        let (buffer, quality, maxq) = (
            BUFFER_SECS[(ui.get_set_buffer().max(0) as usize).min(3)],
            RECORD_QUALITY[(ui.get_set_record().max(0) as usize).min(3)].to_string(),
            MAX_PANE_HEIGHT[(ui.get_set_maxq().max(0) as usize).min(2)],
        );
        let restart = {
            let mut c = self.ctx.config.lock().unwrap();
            let restart = c.record_quality != quality;
            c.buffer_secs = buffer;
            c.record_quality = quality;
            c.max_pane_height = maxq;
            c.save();
            restart
        };
        self.mv_settings_changed(buffer, restart);
    }
}

#[derive(Clone, Copy)]
enum Target {
    /// Card `i` of the grid/shelf row at a row position.
    Item(usize, usize),
    Avatar(usize, usize),
    /// A list row or the channel header, by row position.
    Row(usize),
}

pub fn open_url(url: &str) {
    if url.is_empty() {
        return;
    }
    if let Err(e) = open::that_detached(url) {
        eprintln!("could not open {url}: {e}");
    }
}

fn usage() -> ! {
    println!(
        "Streambox {}\n\nUsage: streambox [--demo] [channel…]\n\n  --demo   sample data, no network\n  channel  open these channels in the multi-view",
        env!("CARGO_PKG_VERSION")
    );
    std::process::exit(0)
}

fn main() -> anyhow::Result<()> {
    let mut demo = false;
    let mut channels = Vec::new();
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--demo" => demo = true,
            "--version" | "-V" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            a if a.starts_with('-') => usage(),
            a => channels.push(a.to_string()),
        }
    }

    let cfg = Config::load();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_body(Some(Duration::from_secs(30)))
        .user_agent(concat!("streambox/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();

    #[cfg(target_os = "macos")]
    {
        use slint::winit_030::winit::platform::macos::WindowAttributesExtMacOS;
        slint::BackendSelector::new()
            .with_winit_window_attributes_hook(|a| {
                a.with_titlebar_transparent(true).with_fullsize_content_view(true).with_title_hidden(true)
            })
            .select()?;
    }

    let ui = AppWindow::new()?;
    ui.set_inline_titlebar(cfg!(target_os = "macos"));
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    ui.set_site_url(api::SITE_URL.into());
    ui.set_nav(ModelRc::new(VecModel::from(
        api::NAV
            .iter()
            .map(|(label, _, icon)| NavData { label: (*label).into(), icon: (*icon).into() })
            .collect::<Vec<_>>(),
    )));
    if let Some((w, h)) = cfg.window {
        ui.window().set_size(slint::LogicalSize::new(w, h));
    }
    if demo {
        ui.set_status("Demo mode: sample data, no network".into());
    }
    ui.set_set_buffer(BUFFER_SECS.iter().position(|&b| b == cfg.buffer_secs).unwrap_or(2) as i32);
    ui.set_set_record(RECORD_QUALITY.iter().position(|&q| q == cfg.record_quality).unwrap_or(0) as i32);
    ui.set_set_maxq(MAX_PANE_HEIGHT.iter().position(|&q| q == cfg.max_pane_height).unwrap_or(0) as i32);
    ui.set_clips_folder(clip::clips_dir().display().to_string().into());
    ui.set_layout(cfg.layout);
    ui.set_chat_visible(cfg.chat_visible);

    // "Following" (0) needs a sign-in; start on Live otherwise.
    let mut start_nav = cfg.start_nav.min(api::NAV.len() - 1);
    if start_nav == 0 && cfg.session.access_token.is_empty() {
        start_nav = 1;
    }
    let restore: Vec<String> = if channels.is_empty() { cfg.panes.clone() } else { channels };
    let ctx = Arc::new(Ctx {
        api: Arc::new(api::Client::new(agent.clone(), demo)),
        thumbs: thumbs::Loader::new(agent, config::cache_dir().join("images")),
        config: Mutex::new(cfg),
    });
    let rail = Rc::new(VecModel::default());
    ui.set_rail(ModelRc::from(rail.clone()));
    let app = Rc::new(App {
        ui: ui.as_weak(),
        ctx,
        stack: RefCell::new(Vec::new()),
        epoch: Cell::new(0),
        loading_more: Cell::new(false),
        rows: RefCell::new(Rc::new(VecModel::default())),
        chunks: RefCell::new(HashMap::new()),
        images: RefCell::new(HashMap::new()),
        images_bytes: Cell::new(0),
        row_images: RefCell::new(Vec::new()),
        loaded_rows: RefCell::new(Default::default()),
        rail,
        rail_logins: RefCell::new(Vec::new()),
        mv: views::MultiView::new(&ui),
        studio: studio::Studio::new(&ui),
        comp: compose::Comp::new(&ui),
        status_epoch: Cell::new(0),
        login_cancel: RefCell::new(None),
    });
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));

    macro_rules! cb {
        ($on:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
            let w = Rc::downgrade(&app);
            ui.$on(move |$($arg),*| {
                if let Some($app) = w.upgrade() {
                    $body
                }
            });
        }};
    }
    cb!(on_navigate, |a, i| a.navigate(i as usize));
    cb!(on_go_back, |a| a.go_back());
    cb!(on_reload, |a| a.reload());
    cb!(on_search, |a, q| a.search(q.to_string()));
    cb!(on_open, |a, s, i| a.open(s as usize, i as usize));
    cb!(on_add, |a, s, i| a.add_from_card(s as usize, i as usize));
    cb!(on_load_more, |a| a.load_more());
    cb!(on_row_visible, |a, i| a.row_visible(i as usize));
    cb!(on_open_in_browser, |a| open_url(&a.current_web_url()));
    cb!(on_open_site, |_a| open_url(api::SITE_URL));
    cb!(on_header_watch, |a| a.header_watch());
    cb!(on_header_fav, |a| a.header_fav());
    cb!(on_rail_open, |a, i| a.rail_open(i as usize));
    cb!(on_view_changed, |a| a.view_changed());
    cb!(on_settings_changed, |a| a.settings_changed());
    cb!(on_login_start, |a| a.login_start());
    cb!(on_login_cancel, |a| a.login_cancel());
    cb!(on_login_open_page, |a| open_url(&a.ui().get_login_url()));
    cb!(on_logout, |a| a.logout());
    cb!(on_chat_send, |a, t| a.chat_send(t.to_string()));
    cb!(on_toggle_maximize, |a| {
        use slint::winit_030::WinitWindowAccessor;
        let _ = a.ui().window().with_winit_window(|w| w.set_maximized(!w.is_maximized()));
    });
    cb!(on_drag_window, |a| {
        use slint::winit_030::WinitWindowAccessor;
        let _ = a.ui().window().with_winit_window(|w| w.drag_window());
    });
    // Multi-view
    cb!(on_pane_focus, |a, i| a.pane_focus(i));
    cb!(on_pane_close, |a, i| a.pane_close(i));
    cb!(on_pane_clip, |a, i| a.pane_clip(i));
    cb!(on_pane_promote, |a, i| a.pane_promote(i));
    cb!(on_pane_pause, |a, i| a.pane_pause(i));
    cb!(on_pane_volume, |a, i, v| a.pane_volume(i, v));
    cb!(on_pane_area, |a, i, w, h| a.pane_area(i, w, h));
    cb!(on_add_channel, |a, t| a.add_pane(t.trim()));
    cb!(on_layout_changed, |a| a.mv_save());
    cb!(on_chat_toggled, |a| a.mv_save());
    cb!(on_mute_all, |a| a.mute_all());
    // Studio
    cb!(on_studio_pick, |a, i| a.studio_pick(i as usize));
    cb!(on_studio_seek, |a, t| a.studio_seek(t as f64));
    cb!(on_studio_toggle_play, |a| a.studio_toggle_play());
    cb!(on_studio_step, |a, d| a.studio_step(d));
    cb!(on_studio_set_in, |a| a.studio_set_in(None));
    cb!(on_studio_set_out, |a| a.studio_set_out(None));
    cb!(on_studio_set_in_at, |a, t| a.studio_set_in(Some(t as f64)));
    cb!(on_studio_set_out_at, |a, t| a.studio_set_out(Some(t as f64)));
    cb!(on_studio_toggle_loop, |a| a.studio_toggle_loop());
    cb!(on_studio_last, |a, s| a.studio_last(s as f64));
    cb!(on_studio_area, |a, w, h| a.studio_area(w, h));
    cb!(on_studio_export, |a| a.studio_export());
    cb!(on_studio_cancel, |a| a.studio_cancel());
    cb!(on_studio_options_changed, |a| a.studio_options_changed());
    cb!(on_clip_open, |a, i| a.clip_open(i as usize));
    cb!(on_studio_add_segment, |a| a.studio_add_segment());
    cb!(on_studio_remove_segment, |a, i| a.studio_remove_segment(i as usize));
    cb!(on_studio_pick_segment, |a, i| a.studio_pick_segment(i as usize));
    cb!(on_studio_clear, |a| a.studio_clear());
    cb!(on_studio_discard, |a, i| a.studio_discard(i as usize));
    cb!(on_studio_back, |a| a.studio_back());
    cb!(on_comp_canvas_changed, |a, c| a.comp_set_canvas(c as usize));
    cb!(on_comp_select, |a, i| a.comp_select(i as usize));
    cb!(on_comp_move, |a, i, x, y| a.comp_move(i as usize, x, y));
    cb!(on_comp_resize, |a, i, w, h| a.comp_resize(i as usize, w, h));
    cb!(on_comp_crop_move, |a, i, x, y| a.comp_crop_move(i as usize, x, y));
    cb!(on_comp_crop_resize, |a, i, w| a.comp_crop_resize(i as usize, w));
    cb!(on_comp_crop_draw, |a, i, x, y, w, h| a.comp_crop_draw(i as usize, x, y, w, h));
    cb!(on_comp_reorder, |a, f, t| a.comp_reorder(f as usize, t as usize));
    cb!(on_comp_gesture_begin, |a| a.comp_gesture_begin());
    cb!(on_comp_gesture_end, |a| a.comp_gesture_end());
    cb!(on_comp_undo, |a| a.comp_undo());
    cb!(on_comp_redo, |a| a.comp_redo());
    cb!(on_comp_track_nudge, |a, k, v| a.comp_set_track_nudge(k as usize, v));
    cb!(on_comp_auto_sync, |a, k| a.comp_auto_sync(k as usize));
    cb!(on_comp_export_preset, |a, k| a.comp_export_preset(k as usize));
    cb!(on_comp_shape, |a, r| a.comp_shape(r));
    cb!(on_comp_set_dest, |a, i, x, y, w, h| a.comp_set_dest(i as usize, x, y, w, h));
    cb!(on_comp_add, |a, k| a.comp_add(k as usize));
    cb!(on_comp_duplicate, |a| a.comp_duplicate());
    cb!(on_comp_remove, |a, i| a.comp_remove(i as usize));
    cb!(on_comp_raise, |a, i| a.comp_raise(i as usize));
    cb!(on_comp_set_audio, |a, i| a.comp_set_audio(i as usize));
    cb!(on_comp_nudge, |a, d| a.comp_nudge(d as f64));
    cb!(on_comp_preset, |a, k| a.comp_preset(k as usize));
    cb!(on_clip_reveal, |a, i| a.clip_reveal(i as usize));
    cb!(on_open_clips_folder, |_a| {
        let dir = clip::clips_dir();
        let _ = std::fs::create_dir_all(&dir);
        open_url(&dir.to_string_lossy());
    });

    app.restore_session();
    app.navigate(start_nav);
    app.refresh_rail();
    app.mv_start();
    app.studio_start();
    for login in restore {
        app.add_pane(&login);
    }
    if !app.mv.is_empty() {
        ui.set_view(1);
    }
    app.view_changed();
    // Housekeeping once a second: pane quality, buffer status; favorites every 2 minutes.
    let timer = slint::Timer::default();
    {
        let w = Rc::downgrade(&app);
        let ticks = Cell::new(0u32);
        timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            if let Some(a) = w.upgrade() {
                a.mv_tick();
                ticks.set(ticks.get() + 1);
                if ticks.get() % 120 == 0 {
                    a.refresh_rail();
                }
            }
        });
    }
    ui.run()?;
    drop(timer);

    {
        let size = ui.window().size().to_logical(ui.window().scale_factor());
        let mut c = app.ctx.config.lock().unwrap();
        c.window = Some((size.width, size.height));
    }
    app.mv_save();
    app.mv_shutdown();
    app.studio_shutdown();
    APP.with(|a| a.borrow_mut().take());
    Ok(())
}
