# Streambox

A small, fast, native desktop app for [Twitch](https://www.twitch.tv), for macOS, Linux and Windows.
Written in Rust with [Slint](https://slint.dev); no webview, no Electron.

Not affiliated with or endorsed by Twitch.

## Features

- __FEATURES__

Keyboard: <kbd>Ctrl/⌘ L</kbd> search, <kbd>Ctrl/⌘ R</kbd> reload, <kbd>Backspace</kbd> or <kbd>Alt ←</kbd> back, <kbd>Esc</kbd> close dialogs.

## Build

You need a recent stable [Rust](https://rustup.rs) toolchain. Build on the system you're on:

```sh
cargo run --release
cargo run --release -- --demo   # sample data, no network or sign-in
```

Linux (Debian/Ubuntu names) needs these development packages first:

```sh
sudo apt install pkg-config libdbus-1-dev libfontconfig1-dev libxkbcommon-dev libwayland-dev patchelf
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
| macOS, for Linux and Windows | `scripts/build-docker.sh` then `scripts/package.sh` (needs Docker) | Linux and Windows packages, cross-compiled |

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
| Image cache | `~/Library/Caches/streambox` | `~/.cache/streambox` | `%LOCALAPPDATA%\streambox` |

Sign-in data is stored only on your computer, readable by your user only.

## Status

Early beta. Builds are unsigned: on macOS open the app with right-click → Open the first time, and on Windows choose **More info → Run anyway** if SmartScreen warns.
