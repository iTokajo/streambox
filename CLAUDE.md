# Streambox

Native desktop client for https://www.twitch.tv in Rust + Slint (software renderer). Made with the
`desktopify-anything` skill; its `references/` hold the full conventions.

## Layout

- `src/api.rs`: the only code that knows the website's endpoints. Returns `model` types.
- `src/model.rs`: Page → Section → Item, plus `Route`. Extend these; don't bypass them.
- `src/main.rs`: `App` (UI thread, Rc/RefCell) + `Ctx` (Arc, shared with worker threads), back stack, rendering rows.
- `src/demo.rs`: sample data for `--demo`. Keep it in step with new UI.
- `src/thumbs.rs`: image download + disk cache + crop/resize to display size.
- `extras/`: optional tested modules (`mpv.rs` video), copied into `src/` when needed.
- `src/config.rs`: JSON settings, atomic writes, 0600.
- `ui/app.slint`: all UI. Row kinds/heights are a contract with `main.rs`.

## Rules

- The UI is inspired by https://www.twitch.tv: colors, type, density and layout come from the site
  (`Theme` in `ui/app.slint`, style in `build.rs`; see the skill's `references/design.md`).
  Compare with the site's screenshots in `docs/design/` after UI changes. No logos or copied artwork.

- Never block the UI thread: network/disk on `std::thread::spawn`, results back via `with_app`.
- Check the `epoch` counter before applying async results.
- No async runtime, no webview. New dependencies only when the std library + ureq can't do it.
- After every change: `cargo build`, `cargo test`, and run `--demo`; check the screen.
- Secrets (OAuth clients, API keys, cookies) never go in git; see `.gitignore` and `build.rs`.
- Bundle everything the app needs into the package (libraries, fonts, helpers) with their
  licenses in `packaging/licenses/`; nothing may come from Homebrew or the user's system.
- Images: use `App::load_image` and check the owner's epoch in the callback; rows load
  images lazily (`lazy_image`) and memory must level off over long scrolls.
- Every clickable element gets `accessible-role` + `accessible-action-default`.
- Test with `scripts/dev-app.sh --demo` (computer use sees it as `dev.streambox.dev`).
- Packaging runs natively on each OS (`scripts/package.sh`; see the README's table). Docker
  (`scripts/build-docker.sh`) is only for Linux/Windows builds while developing on a Mac. Bundled
  libraries are declared in `packaging/bundle.env` and `packaging/windows/libs.txt`; the Arch
  package (`packaging/arch/PKGBUILD`) depends on system packages instead.
- User-Agent: app name and version only.
