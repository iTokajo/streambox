# Extras

Tested modules that not every app needs. Copy one into `src/` when the plan calls for it.

## `mpv.rs`: video playback (libmpv)

Plays video and audio through libmpv, loaded at run time (the app still starts
without it). Frames are drawn with mpv's software render API on their own
thread at the size they are shown, and handed to Slint as images. It came from
two shipped apps (a video client and a meme-site client).

1. `cp extras/mpv.rs src/` and add `mod mpv;` to `main.rs`.
2. `Cargo.toml`: `libloading = "0.8"`.
3. Create the player once, keep it in `App`, and pass frames to the UI with a
   newest-frame-only slot, so a slow redraw never builds a backlog:

```rust
let frame_slot: Arc<Mutex<Option<mpv::Frame>>> = Default::default();
let frame_pending = Arc::new(AtomicBool::new(false));
let player = {
    let (slot, pending) = (frame_slot.clone(), frame_pending.clone());
    mpv::Player::new(
        |ev| with_app(move |app| app.on_player_event(ev)),
        move |frame| {
            *slot.lock().unwrap() = Some(frame);
            if !pending.swap(true, Ordering::AcqRel) {
                let (slot, pending) = (slot.clone(), pending.clone());
                let _ = slint::invoke_from_event_loop(move || {
                    pending.store(false, Ordering::Release);
                    let Some(frame) = slot.lock().unwrap().take() else { return };
                    if let Some(app) = APP.with(|a| a.borrow().clone()) {
                        app.ui().set_video_frame(slint::Image::from_rgba8(frame));
                    }
                });
            }
        },
    )
};
// Err: libmpv missing. Keep the app working and say so when a video is played.
```

4. In `app.slint`, an `Image { source: root.video-frame; image-fit: contain; }`
   in the player area, and report its physical size to Rust
   (`changed width/height => { root.video-area(...) }`) so Rust calls
   `player.set_area(w, h)`: mpv then renders exactly the pixels shown.
5. `player.load(url, None, start_secs, false)`, `set_paused`, `seek`,
   `set_volume`; `Event::Position/Duration/Paused/Ended` drive the controls.
6. **Bundle libmpv** (the default; see the skill's `references/packaging.md`):
   in `packaging/bundle.env` set `BREW_PACKAGES="mpv"`,
   `BUNDLE_DYLIBS="libmpv.2.dylib"`, `LINUX_PACKAGES="libmpv2"`,
   `BUNDLE_LINUX_LIBS="libmpv.so.2"`; add a pinned mpv "dev" build with
   `libmpv-2.dll` to `packaging/windows/libs.txt`; add `'mpv'` to `depends`
   in `packaging/arch/PKGBUILD`. Local builds and the release workflow then
   all bundle it. The module looks in `Contents/Frameworks`, `lib/` next to
   the binary, and next to the `.exe` before any system copy.
   libmpv and ffmpeg builds are usually GPL: ship their licenses
   (`packaging/licenses/`) and say where their source is. A distro libmpv
   adds ~100 MB to the Linux package (all of ffmpeg); see packaging.md for
   a slimmer build.
7. Stream URLs that need resolving (YouTube and similar) come from yt-dlp,
   bundled the same way (see `references/recipes.md`).
