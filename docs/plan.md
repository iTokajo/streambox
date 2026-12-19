# Streambox: plan

## 1. Summary

Streambox is an unofficial, native desktop app (Rust + Slint, no webview) for
watching Twitch: several live streams at once in one window, with one click
choosing which stream you hear, plus its own clipping studio. Every open
stream keeps a rolling replay buffer on disk, so "clip that!" works after the
moment happened, at source quality, without Twitch's clip tool or an account.
For people who follow tournaments, co-streams and multi-POV events.

## 2. Screens

| Screen | Route | Layout | Data | Actions |
|---|---|---|---|---|
| Browse: live channels | `Nav("live")` | 16:9 grid, LIVE pill, viewers, avatar + title + category | `streams` (paged) | open channel, **add to multi-view** (+), favorite |
| Browse: categories | `Nav("categories")` | 3:4 box-art grid, viewer count | `games` (paged) | open category |
| Category | `Item("game:<name>")` | 16:9 grid | `game.streams` | as above |
| Favorites | `Nav("favorites")` | grid, live first | local list + `user(login)` per entry | add/remove |
| Search | `Search(q)` | sections: Channels (list), Live (grid), Categories (grid) | `searchUsers/Streams/Categories` | open, add |
| Channel | `Item("ch:<login>")` | header (avatar, name, followers, live title) + past broadcasts grid | `user(login)` | watch, add to multi-view, open VOD in clip studio |
| **Multi-view** (custom view) | `Nav("watch")` | 1–9 panes: auto grid (1, 1+1, 2×2, 1 big + 3, 3×3), optional chat column | usher HLS via libmpv, one player per pane | click pane = **audio focus** (others muted), per-pane volume, quality, swap/close, maximize, **Clip** (last N s) |
| **Clip studio** (custom view) | `Nav("clips")` | player + timeline with in/out handles + export panel; library list below | replay buffer / VOD HLS | scrub, frame step, set in/out, preview loop, crop, export |

## 3. Navigation

Like the site: top bar (Back, Browse tabs *Live · Categories · Favorites*,
centered search, Multi-view and Clip studio buttons with counts), left rail
with favorite channels' avatars and a live dot. Keyboard: `1`–`9` focus a
pane's audio, `M` mute all, `F` fullscreen/maximize pane, `C` clip the
focused pane (last 30 s), `Space` play/pause, `Cmd/Ctrl+F` search, `I`/`O`
set in/out in the studio, `,`/`.` frame step.

## 4. Look (from twitch.tv dark theme; see api-notes.md "Design")

Page `#0e0e10`, panels `#18181b`/`#1f1f23`, raised `#26262c`, borders
`#323239`, text `#efeff1`, dim `#adadb8`, accent purple `#9147ff` (light
`#bf94ff`), live red `#eb0400`. Inter embedded (OFL), 14 px base, 600 weight
titles. 6 px thumbnail radius, pill buttons, 50 px top bar, LIVE pills and
viewer counts on thumbnails, chat lines 14/22 px with colored names. Audio
focus is a purple ring + speaker badge on the pane. Dark only.
Original monogram icon (no Twitch glitch logo or wordmark).

## 5. Differences from the site

- **Added:** multi-view with audio focus; replay buffer per pane; clip studio
  with exports Twitch doesn't offer (vertical 9:16 crop, GIF, WebM, speed,
  multi-pane side-by-side clip later); clips stay local, no account.
- **Added:** per-pane automatic quality from pane size (so 4 panes don't
  each pull 1080p60) and "record at source while viewing at 480p".
- **Changed:** favorites are local (no sign-in needed).
- **Left out:** Prime/Turbo promos, sign-up nags, recommendations carousels,
  cookie banner. Ads stitched into playback by Twitch are *not* removed;
  ad segments are left out of clips only.

## 6. Desktop integration and bundling

- Integration: keyboard shortcuts, notifications when a favorite goes live
  (M3), media keys for play/pause of the focused pane (M3).
- Bundled: **libmpv** (+ its ffmpeg libraries) on macOS/Linux/Windows for
  playback; an **ffmpeg** binary for clip export (trim, remux to MP4,
  re-encode, crop, GIF). Both GPL builds; licenses shipped in `licenses/`
  with a source pointer. Inter font (OFL). Nothing downloaded at run time.

## 7. Distribution

Public GitHub repository `streambox`, MIT license (bundled GPL components
are listed separately). `.github/workflows/release.yml` builds macOS (Apple
Silicon), Windows, Linux (Debian 12 base tarball) and the Arch package
natively on GitHub runners for every `v*` tag. Locally only macOS is built
and run; other platforms are built and checked only in Actions.

## 8. Not included (and why)

- Sending chat, following, subscriptions, bits, predictions: need sign-in
  with a registered Twitch client id (device flow); later milestone.
- Twitch's own Clips creation: not used by design.
- Ad removal: not done (playback is Twitch's stream as served).
- Sub-only / geo-blocked streams: shown with Twitch's reason, not playable.

## 9. Terms

Twitch's Terms of Service forbid automated access and downloading beyond page
caching unless permitted. Streambox uses the website's own endpoints (like
streamlink/Chatterino) and records locally for personal clips. This is an
unofficial client used at the user's own risk.

## 10. Milestones

### M1: watch many, hear one, clip (first release v0.1.0)
- [ ] 2×2 multi-view playing live, CPU measured on this Mac (target: < 150% for 4×480p)
- [ ] libmpv players per pane, per-pane quality from size, audio focus (click / 1–9), volume
- [ ] Browse live + categories + category page, search, channel page; "+ add to multi-view"
- [ ] Local favorites + left rail
- [ ] Replay buffer per pane (default 2 min, source or viewing quality), ad segments dropped
- [ ] Clip studio: open buffer, scrub, in/out, preview loop, export MP4 (fast copy or precise re-encode)
- [ ] Twitch dark look, Inter, monogram icon, `--demo` for every screen
- [ ] macOS bundle with libmpv + ffmpeg; release workflow green on all platforms; v0.1.0 published

### M2: deeper clipping and chat
- [ ] Read-only chat column (anonymous IRC), per focused pane or tabbed
- [ ] Export: vertical 9:16 with draggable crop, square, GIF, WebM, speed, resolution
- [ ] Clip from VODs (past broadcasts) by range
- [ ] Clips library (rename, reveal in folder, delete)
- [ ] Multi-view layouts saved and restored

### M3: desktop integration and account
- [ ] Notifications when favorites go live; media keys
- [ ] Optional Twitch sign-in (device flow, own client id): followed channels, chat sending
- [ ] Side-by-side multi-POV clip from two panes' buffers
