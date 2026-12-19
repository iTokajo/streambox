# Twitch: API notes (recon, 2026-12-19)

No user data, IPs or signed tokens belong in this file or in test fixtures:
usher playlists embed the viewer's IP and country, and every playlist and
segment URL carries a signed token. Scrub them before committing.

## Data: GraphQL (the website's own)

`POST https://gql.twitch.tv/gql`, headers `Client-ID: kimne78kx3ncx6brgo4mv6wki5h1ko`
(the public web client id, the same one streamlink and yt-dlp send),
`Content-Type: application/json`, body `{"query": "...", "variables": {...}}`.
Raw queries work without sign-in for everything below.

| Screen | Query | Notes |
|---|---|---|
| Live channels (browse) | `streams(first:N, after:cursor){ edges{ cursor node{ id title viewersCount previewImageURL(width,height) type createdAt broadcaster{ login displayName profileImageURL(width) } game{ name displayName boxArtURL(width,height) } freeformTags{name} } } pageInfo{hasNextPage} }` | paging: last edge's `cursor` |
| Categories | `games(first:N, after:cursor){ edges{ cursor node{ name displayName viewersCount boxArtURL(width:144,height:192) } } }` | box art 3:4 |
| Category's streams | `game(name:"…"){ streams(first:N, after:…){ …same… } }` | |
| Channel | `user(login:"…"){ id login displayName description profileImageURL(width:150) followers{totalCount} stream{ id title viewersCount game{displayName} createdAt } videos(first:N, type:ARCHIVE){ edges{ node{ id title lengthSeconds createdAt previewThumbnailURL(width:320,height:180) viewCount } } } }` | VODs for clipping |
| Search | `searchUsers(userQuery:"…", first:N)`, `searchStreams(userQuery:"…", first:N)`, `searchCategories(query:"…", first:N)` | `searchFor` (the site's own) fails with `IntegrityCheckFailed`; these three don't |

## Playback (HLS)

1. Token: `streamPlaybackAccessToken(channelName:$login, params:{platform:"web", playerBackend:"mediaplayer", playerType:"site"}){ value signature }`
   (VODs: `videoPlaybackAccessToken(id:$id, params:{…}){ value signature }`).
2. Master playlist: `https://usher.ttvnw.net/api/channel/hls/<login>.m3u8?sig=<signature>&token=<value>&allow_source=true&allow_audio_only=true&fast_bwe=true&p=<random>`
   (VODs: `https://usher.ttvnw.net/vod/<id>.m3u8?…`).
3. Variants: `1080p60 (source)`, `720p60`, `480p`, `360p`, `160p`, `audio_only`
   (`#EXT-X-MEDIA NAME=…`, `#EXT-X-STREAM-INF RESOLUTION=…`, URL on the next line).
   Streambox picks the variant per pane from the pane's size.
4. Media playlist: HLS v3, MPEG-TS segments of 2 s, ~15 segments in the
   window, `#EXT-X-PROGRAM-DATE-TIME` per segment, `#EXTINF:2.000,live`.
   Stitched ad segments carry a different `EXTINF` title (not `live`) and
   ad `EXT-X-DATERANGE`s; the replay buffer leaves them out of clips.
   Signed-out viewers get Twitch's ads; Streambox does not remove them from playback.
5. Mature channels: the token still works; the site shows a content-classification
   gate first. Streambox doesn't show that gate yet (adding a channel is the choice).

## Chat (read-only, anonymous)

IRC over TCP `irc.chat.twitch.tv:6667` (TLS 6697), send
`CAP REQ :twitch.tv/tags twitch.tv/commands`, `PASS SCHMOOPIIE`,
`NICK justinfan<random>`, `JOIN #<login>`. Messages are `PRIVMSG` with
IRCv3 tags (`display-name`, `color`, `badges`, `emotes`). Answer `PING`
with `PONG`. Writing needs a signed-in token.

## Sign-in

`https://id.twitch.tv/oauth2/device` (device code flow, public clients) works
only with a client id registered at dev.twitch.tv; the web client id is
refused (`invalid client`). Sign-in therefore needs Streambox's own client id
(registered by the project owner, embedded at build time). Not in M1.

## Terms (legal.twitch.com, Terms of Service, modified 08/12/2026)

- Prohibits access to the services "by means of any robot, spider, scraper,
  crawler, or other automated means", and downloading "except page caching"
  unless expressly permitted.
- Twitch's trademarks, logos and "visual interfaces" are its own.
Streambox is an unofficial client in the same space as streamlink and
Chatterino: it uses the website's own endpoints, keeps requests modest, never
uses Twitch's logo or name as its own, and records only for the user's local,
personal clips. Whether to go ahead is the user's call (asked in the interview).

## Design (twitch.tv, dark theme)

| Token | Value |
|---|---|
| page bg | `#0e0e10` (hinted-grey-1) |
| panels (side nav, chat, cards) | `#18181b` (grey-2), `#1f1f23` (grey-3), raised `#26262c` (grey-4) |
| borders | `#323239`, `#3b3b44` |
| text / dim | `#efeff1` / `#adadb8` |
| accent (buttons, links, focus) | `#9147ff`; light accent text `#bf94ff` |
| live | `#eb0400` red, 4 px radius pill, 12 px bold |
| font | Inter (400/600/700); Roobert for display (proprietary: use Inter) |
| radius | 4 px small, 6 px cards/thumbnails, pill buttons (9000 px) |
| density | top bar 50 px, collapsed side nav 50 px (expanded 240), chat 340 px, chat lines 14 px / 22 px |

Layout: top bar (browse, search centered), left rail of live channels with
avatars, 16:9 thumbnails with LIVE pill top-left and viewer count bottom-left,
avatar + title + channel + category under the card, tag pills. Channel page:
player, info row under it, chat column on the right.
