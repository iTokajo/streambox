# Streambox

Watch several [Twitch](https://www.twitch.tv) streams at once, hear the one you pick, and cut your own
clips without Twitch's clip tool. Works signed out; log in to chat and earn channel points. A native desktop app for macOS, Linux and Windows,
written in Rust with [Slint](https://slint.dev); no webview, no Electron.

Not affiliated with or endorsed by Twitch.

## Features

- **Multi-view**: up to 4 live streams side by side (grid, or one big + small ones). Click a stream to
  hear it; the others stay muted. Each stream plays the quality that fits its pane, so four streams
  don't each decode 1080p60.
- **Read-only chat** next to the streams, following the one you hear.
- **Replay buffer**: every open stream keeps its last 30 s – 5 min on disk at source quality (even when
  the pane shows 480p). Ad breaks are left out.
- **Clip studio**: press **Clip** on a stream to freeze all buffers at that moment, then trim on a
  timeline (frame steps, in/out handles, preview loop, "last 15/30/60 s").
- **Layouts with a live preview**: a clip is a 16:9, 9:16 or 1:1 canvas of layers, each an area you pick
  from a buffer, placed anywhere: facecam on top + gameplay below for Shorts, two channels side by
  side or stacked, picture-in-picture. Presets, drag to move/resize, Source view to pick the area.
- **Multi-POV**: every stream open when you press Clip is grabbed at that moment; layers from different
  channels line up by wall-clock time (ad breaks accounted for), with ±0.1 s / ±1 s nudges and a choice
  of whose audio to use.
- **Join several moments** into one clip (segments from one or more buffers).
- **Exports** with the bundled ffmpeg: MP4 (fast keyframe copy or precise re-encode), WebM, GIF,
  audio; size and speed.
- **Log in** (optional) with a code at twitch.tv/activate: chat, Following, and watch-time credit with
  channel points (bonus chests claimed for you).
- **Clips from past broadcasts**: open any VOD from a channel page and cut a range of it.
- Browse live channels and categories, search channels/streams/categories, channel pages with past
  broadcasts, local favorites in the left rail (no sign-in).
- Twitch's dark look, Inter font, about one CPU core for four live streams (Apple Silicon, release build).

Keyboard: <kbd>Ctrl/⌘ L</kbd> search, <kbd>Ctrl/⌘ 1/2/3</kbd> browse / multi-view / clip studio.
Multi-view: <kbd>1</kbd>–<kbd>4</kbd> hear a stream, <kbd>M</kbd> mute all, <kbd>C</kbd> clip,
<kbd>F</kbd> make big, <kbd>Space</kbd> pause. Studio: <kbd>Space</kbd> play, <kbd>I</kbd>/<kbd>O</kbd>
in/out, <kbd>,</kbd>/<kbd>.</kbd> frame step, <kbd>L</kbd> loop, <kbd>←</kbd>/<kbd>→</kbd> 5 s.

Command line: `streambox [--demo] [channel …]` opens those channels in the multi-view.

Clips are saved to `~/Movies/Streambox` (macOS), `~/Videos/Streambox` (Linux, Windows).

## How it works, and Twitch's terms

Streambox talks to the same endpoints the twitch.tv website uses (its GraphQL API with the web
player's public client id, and the usher HLS service), plays streams with libmpv, records the HLS
segments of open streams for the replay buffer, and reads chat anonymously over IRC.
Signing in uses the device-code flow of Twitch's own TV app (Streambox never sees your password);
while signed in, Streambox plays streams as you and sends Twitch's "minute watched" reports for at most
two streams that are actually playing, which is what credits watch time and channel points. Signed-out
viewers see Twitch's ads; Streambox does not remove them (ad segments are only left out of clips).
Twitch's Terms of Service restrict automated access and downloading; this is an unofficial client,
used at your own risk. Clips are for your own use: respect the streamers' rights.

## Build

You need a recent stable [Rust](https://rustup.rs) toolchain. Build on the system you're on:

```sh
cargo run --release
cargo run --release -- --demo   # sample data, no network or sign-in
```

Linux (Debian/Ubuntu names) needs these development packages first:

```sh
sudo apt install pkg-config libdbus-1-dev libfontconfig1-dev libxkbcommon-dev libwayland-dev patchelf libmpv2 ffmpeg
```

Windows: install Rust with the MSVC toolchain (Visual Studio Build Tools), then build from Git Bash or
PowerShell.

## Package

Packages bundle every native library the app needs (listed in `packaging/bundle.env` and
`packaging/windows/libs.txt`), so they run on a clean machine.

| On | Commands | Result in `dist/` |
|---|---|---|
| macOS | `scripts/bundle-macos.sh` then `scripts/package.sh` | `.app` in a zip |
| Linux | `cargo build --release`, `scripts/collect-linux-libs.sh`, `scripts/package.sh` | tarball with `lib/` and `install.sh` |
| Windows (Git Bash) | `scripts/fetch-windows-libs.sh`, `cargo build --release`, `scripts/package.sh` | zip with the `.exe` and DLLs |
| Arch Linux | `scripts/build-arch.sh` (on Arch, or anywhere with Docker) | `dist/arch/`: `.pkg.tar.zst`, PKGBUILD, .SRCINFO |

The Arch package uses the system's libraries instead of bundling them (`depends` in
`packaging/arch/PKGBUILD`), as Arch packages do.

## Releases

Pushing a version tag builds every platform natively on GitHub Actions and publishes a release with the
packages, the Arch package and SHA-256 sums (`.github/workflows/release.yml`):

```sh
git tag v0.1.0 && git push origin v0.1.0
```

Keep the tag equal to `version` in `Cargo.toml`.

Icons: `scripts/make-icons.py --from art.png` (or `--letter X --color '#hex'`) regenerates `assets/icon/`.

## Where things are stored

| | macOS | Linux | Windows |
|---|---|---|---|
| Settings and sign-in | `~/Library/Application Support/streambox` | `~/.config/streambox` | `%APPDATA%\streambox` |
| Image cache, replay buffers | `~/Library/Caches/streambox` | `~/.cache/streambox` | `%LOCALAPPDATA%\streambox` |

Everything stays on your computer: the sign-in token (if you log in) is in the settings file, readable
only by your user. No telemetry.

## Third-party software

Packages bundle libmpv and FFmpeg (GPL) and the Inter font (OFL); see `packaging/licenses/`.
Streambox's own code is MIT-licensed.

## Status

Early beta. Builds are unsigned: on macOS open the app with right-click → Open the first time, and on Windows choose **More info → Run anyway** if SmartScreen warns.
