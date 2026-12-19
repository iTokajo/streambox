# mpv (libmpv) and FFmpeg

Streambox plays video with **libmpv** and exports clips with **FFmpeg**.
Both are bundled unmodified in every package (Arch uses the system's
`mpv` and `ffmpeg` packages instead).

- mpv: https://mpv.io, source https://github.com/mpv-player/mpv.
  Licensed under GPL-2.0-or-later (LGPL-2.1-or-later when built without GPL
  parts); the bundled builds include GPL components, so treat them as GPL.
- FFmpeg: https://ffmpeg.org, source https://ffmpeg.org/download.html and
  https://git.ffmpeg.org/ffmpeg.git. The bundled builds enable GPL
  components (libx264 and others), so they are distributed under the GPL
  (GPL-2.0-or-later, GPL-3.0 for builds with version-3 components).

Where each bundled build comes from:

- macOS: Homebrew's `mpv` and `ffmpeg` bottles (https://formulae.brew.sh);
  the formula pages link the exact sources and patches.
- Linux: Debian 12 packages `libmpv2` and `ffmpeg`
  (https://packages.debian.org/bookworm/libmpv2,
  https://packages.debian.org/bookworm/ffmpeg); sources with
  `apt-get source mpv ffmpeg`.
- Windows: libmpv from https://github.com/shinchiro/mpv-winbuild-cmake
  (release 20261210) and ffmpeg.exe from https://www.gyan.dev/ffmpeg/builds/
  (release 9.1, https://github.com/GyanD/codexffmpeg/releases/tag/9.1).

The license texts are in this folder: GPL-2.0.txt, GPL-3.0.txt, LGPL-2.1.txt.
Their libraries' own dependencies (x264, libvpx, opus, dav1d, and others)
are covered by the same licenses or more permissive ones; see each project.
