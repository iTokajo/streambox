//! Twitch, turned into `model` types. This is the only file that knows how
//! the website talks: its own GraphQL endpoint (the queries the web player
//! and directory use), the usher HLS service for playback tokens, and the
//! page URLs for "Open in browser". See docs/api-notes.md.
//!
//! Rules that kept the reference apps reliable:
//! - Blocking calls on the shared `ureq::Agent`; callers run them on a
//!   background thread, never on the UI thread.
//! - Parse into `serde_json::Value` and pick fields defensively: a missing
//!   field drops one item, not the page.

use crate::model::{Item, Layout, Page, Route, Section};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

pub const SITE_URL: &str = "https://www.twitch.tv";
const GQL_URL: &str = "https://gql.twitch.tv/gql";
/// The public client id of Twitch's own web player (streamlink and yt-dlp send it too).
const CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
/// Divisible by 2, 3, 4, 6 and 8, so each loaded page fills whole grid rows.
const PAGE_SIZE: usize = 24;

/// Top navigation: (label, route key, SVG path of a 24x24 icon).
pub const NAV: [(&str, &str, &str); 4] = [
    ("Following", "following", "M16.5 3c-1.74 0-3.41.81-4.5 2.09C10.91 3.81 9.24 3 7.5 3 4.42 3 2 5.42 2 8.5c0 3.78 3.4 6.86 8.55 11.54L12 21.35l1.45-1.32C18.6 15.36 22 12.28 22 8.5 22 5.42 19.58 3 16.5 3z"),
    ("Live", "live", "M21 6h-7.59l3.29-3.29L16 2l-4 4-4-4-.71.71L10.59 6H3a2 2 0 0 0-2 2v12c0 1.1.9 2 2 2h18c1.1 0 2-.9 2-2V8a2 2 0 0 0-2-2zm0 14H3V8h18v12z"),
    ("Categories", "categories", "M4 8h4V4H4v4zm6 12h4v-4h-4v4zm-6 0h4v-4H4v4zm0-6h4v-4H4v4zm6 0h4v-4h-4v4zm6-10v4h4V4h-4zm-6 4h4V4h-4v4zm6 6h4v-4h-4v4zm0 6h4v-4h-4v4z"),
    ("Favorites", "favorites", "M12 17.27L18.18 21l-1.64-7.03L22 9.24l-7.19-.61L12 2 9.19 8.63 2 9.24l5.46 4.73L5.82 21z"),
];

const STREAM_FIELDS: &str = "id title viewersCount previewImageURL(width:440,height:248) createdAt \
    broadcaster{ login displayName profileImageURL(width:50) } game{ name displayName } freeformTags{ name }";

pub struct Client {
    agent: ureq::Agent,
    demo: bool,
    session: std::sync::Mutex<Option<Session>>,
    spade_url: std::sync::Mutex<Option<String>>,
}

/// The signed-in user (see auth.rs).
#[derive(Clone, Debug, Default)]
pub struct Session {
    pub token: String,
    pub user_id: String,
    pub login: String,
    pub device_id: String,
}

/// A channel's points for the signed-in user.
#[derive(Clone, Debug, Default)]
pub struct Points {
    pub channel_id: String,
    pub balance: Option<u64>,
    /// A bonus chest ready to claim.
    pub claim: Option<String>,
}

/// What a minute-watched report needs about a live stream.
#[derive(Clone, Debug, Default)]
pub struct StreamIds {
    pub channel_id: String,
    pub broadcast_id: String,
    pub game: String,
    pub game_id: String,
}

/// A channel's playable state, for the multi-view.
#[derive(Clone, Debug, Default)]
pub struct ChannelInfo {
    pub login: String,
    pub display_name: String,
    pub title: String,
    pub game: String,
    pub viewers: u64,
    pub live: bool,
}

/// A past broadcast, for the clip studio.
#[derive(Clone, Debug, Default)]
pub struct VodInfo {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub length_secs: f64,
}

impl Client {
    pub fn new(agent: ureq::Agent, demo: bool) -> Self {
        Self { agent, demo, session: Default::default(), spade_url: Default::default() }
    }

    pub fn set_session(&self, s: Option<Session>) {
        *self.session.lock().unwrap() = s;
    }

    pub fn session(&self) -> Option<Session> {
        self.session.lock().unwrap().clone()
    }

    pub fn is_demo(&self) -> bool {
        self.demo
    }

    pub fn agent(&self) -> &ureq::Agent {
        &self.agent
    }

    /// Loads a page. `continuation` asks for the next part of a page that has one.
    pub fn page(&self, route: &Route, continuation: Option<&str>, favorites: &[String]) -> Result<Page> {
        if self.demo {
            return Ok(crate::demo::page(route, continuation, favorites));
        }
        match route {
            Route::Nav(key) => match key.as_str() {
                "live" => self.live_streams(continuation),
                "categories" => self.categories(continuation),
                "favorites" => self.favorites(favorites),
                "following" => self.following(),
                _ => bail!("Unknown section {key}"),
            },
            Route::Search(q) => self.search(q),
            Route::Item(id) => match id.split_once(':') {
                Some(("game", name)) => self.game(name, continuation),
                Some(("ch", login)) => self.channel(login, continuation),
                _ => bail!("Unknown item {id}"),
            },
        }
    }

    // ------------------------------------------------------------ pages

    fn live_streams(&self, after: Option<&str>) -> Result<Page> {
        let q = format!(
            "query($n:Int,$after:Cursor){{ streams(first:$n, after:$after){{ edges{{ cursor node{{ {STREAM_FIELDS} }} }} pageInfo{{ hasNextPage }} }} }}"
        );
        let v = self.gql(&q, json!({ "n": PAGE_SIZE, "after": after }))?;
        let (items, cont) = parse_stream_edges(at(&v, &["data", "streams"]));
        Ok(Page {
            title: "Live channels".into(),
            sections: vec![Section { layout: Layout::Grid, image_aspect: 0.5625, items, ..Default::default() }],
            continuation: cont,
            web_url: format!("{SITE_URL}/directory/all"),
            ..Default::default()
        })
    }

    fn categories(&self, after: Option<&str>) -> Result<Page> {
        let q = "query($n:Int,$after:Cursor){ games(first:$n, after:$after){ edges{ cursor node{ name displayName viewersCount boxArtURL(width:285,height:380) } } pageInfo{ hasNextPage } } }";
        let v = self.gql(q, json!({ "n": PAGE_SIZE, "after": after }))?;
        let (items, cont) = parse_game_edges(at(&v, &["data", "games"]));
        Ok(Page {
            title: "Categories".into(),
            sections: vec![Section { layout: Layout::Grid, image_aspect: 4.0 / 3.0, items, ..Default::default() }],
            continuation: cont,
            web_url: format!("{SITE_URL}/directory"),
            ..Default::default()
        })
    }

    fn game(&self, name: &str, after: Option<&str>) -> Result<Page> {
        let q = format!(
            "query($name:String!,$n:Int,$after:Cursor){{ game(name:$name){{ displayName viewersCount streams(first:$n, after:$after){{ edges{{ cursor node{{ {STREAM_FIELDS} }} }} pageInfo{{ hasNextPage }} }} }} }}"
        );
        let v = self.gql(&q, json!({ "name": name, "n": PAGE_SIZE, "after": after }))?;
        let g = at(&v, &["data", "game"]).filter(|g| !g.is_null()).ok_or_else(|| anyhow!("Category not found"))?;
        let (items, cont) = parse_stream_edges(g.get("streams"));
        let title = s(g, &["displayName"]);
        Ok(Page {
            subtitle: format!("{} viewers", fmt_count(n(g, &["viewersCount"]))),
            title: title.clone(),
            sections: vec![Section { layout: Layout::Grid, image_aspect: 0.5625, items, ..Default::default() }],
            continuation: cont,
            web_url: format!("{SITE_URL}/directory/category/{}", slug(name)),
            ..Default::default()
        })
    }

    fn channel(&self, login: &str, after: Option<&str>) -> Result<Page> {
        let q = format!(
            "query($login:String!,$n:Int,$after:Cursor){{ user(login:$login){{ id login displayName description profileImageURL(width:300) \
             followers{{ totalCount }} stream{{ {STREAM_FIELDS} }} \
             videos(first:$n, after:$after, type:ARCHIVE, sort:TIME){{ edges{{ cursor node{{ id title lengthSeconds createdAt viewCount previewThumbnailURL(width:320,height:180) game{{ displayName }} }} }} pageInfo{{ hasNextPage }} }} }} }}"
        );
        let v = self.gql(&q, json!({ "login": login, "n": PAGE_SIZE, "after": after }))?;
        let u = at(&v, &["data", "user"]).filter(|u| !u.is_null()).ok_or_else(|| anyhow!("Channel not found"))?;
        let (vods, cont) = parse_vod_edges(u.get("videos"), &s(u, &["displayName"]));
        if after.is_some() {
            return Ok(Page {
                sections: vec![Section { layout: Layout::Grid, image_aspect: 0.5625, items: vods, ..Default::default() }],
                continuation: cont,
                ..Default::default()
            });
        }
        let mut sections = Vec::new();
        if let Some(st) = u.get("stream").filter(|x| !x.is_null()) {
            let mut node = st.clone();
            node["broadcaster"] = json!({ "login": s(u, &["login"]), "displayName": s(u, &["displayName"]), "profileImageURL": s(u, &["profileImageURL"]) });
            if let Some(it) = stream_item(&node) {
                sections.push(Section { title: "Live now".into(), layout: Layout::Grid, image_aspect: 0.5625, items: vec![it] });
            }
        }
        sections.push(Section {
            title: if vods.is_empty() { "No past broadcasts".into() } else { "Past broadcasts · open one to clip it".into() },
            layout: Layout::Grid,
            image_aspect: 0.5625,
            items: vods,
        });
        let live = u.get("stream").is_some_and(|x| !x.is_null());
        Ok(Page {
            title: s(u, &["displayName"]),
            subtitle: format!(
                "{} followers{}",
                fmt_count(n(u, &["followers", "totalCount"])),
                if live { " · LIVE now" } else { " · offline" }
            ),
            body: s(u, &["description"]),
            image: s(u, &["profileImageURL"]),
            key: s(u, &["login"]),
            sections,
            continuation: cont,
            web_url: format!("{SITE_URL}/{login}"),
        })
    }

    fn favorites(&self, logins: &[String]) -> Result<Page> {
        let mut items = Vec::new();
        for chunk in logins.chunks(50) {
            let q = format!(
                "query($logins:[String!]){{ users(logins:$logins){{ login displayName profileImageURL(width:300) stream{{ {STREAM_FIELDS} }} }} }}"
            );
            let v = self.gql(&q, json!({ "logins": chunk }))?;
            for u in arr(at(&v, &["data", "users"])) {
                if u.is_null() {
                    continue;
                }
                items.push(user_item(u));
            }
        }
        // Live channels first, by viewers.
        items.sort_by(|a, b| b.live.cmp(&a.live).then(b.viewers.cmp(&a.viewers)));
        Ok(Page {
            title: "Favorites".into(),
            subtitle: if logins.is_empty() { "Star a channel on its page to keep it here and in the left rail.".into() } else { String::new() },
            sections: vec![Section { layout: Layout::Grid, image_aspect: 0.5625, items, ..Default::default() }],
            web_url: format!("{SITE_URL}/directory/following"),
            ..Default::default()
        })
    }

    fn search(&self, query: &str) -> Result<Page> {
        let q = format!(
            "query($q:String!){{ \
             searchUsers(userQuery:$q, first:8){{ edges{{ node{{ login displayName profileImageURL(width:300) followers{{ totalCount }} stream{{ {STREAM_FIELDS} }} }} }} }} \
             searchStreams(userQuery:$q, first:24){{ edges{{ node{{ {STREAM_FIELDS} }} }} }} \
             searchCategories(query:$q, first:12){{ edges{{ node{{ name displayName viewersCount boxArtURL(width:285,height:380) }} }} }} }}"
        );
        let v = self.gql(&q, json!({ "q": query }))?;
        let channels: Vec<Item> = arr(at(&v, &["data", "searchUsers", "edges"]))
            .iter()
            .filter_map(|e| e.get("node"))
            .map(user_item)
            .collect();
        let live: Vec<Item> =
            arr(at(&v, &["data", "searchStreams", "edges"])).iter().filter_map(|e| e.get("node")).filter_map(stream_item).collect();
        let mut seen = std::collections::HashSet::new();
        let games: Vec<Item> = arr(at(&v, &["data", "searchCategories", "edges"]))
            .iter()
            .filter_map(|e| e.get("node"))
            .filter_map(game_item)
            .filter(|g| seen.insert(g.id.clone()))
            .collect();
        let mut sections = Vec::new();
        if !channels.is_empty() {
            sections.push(Section { title: "Channels".into(), layout: Layout::Shelf, image_aspect: 0.5625, items: channels });
        }
        if !live.is_empty() {
            sections.push(Section { title: "Live".into(), layout: Layout::Grid, image_aspect: 0.5625, items: live });
        }
        if !games.is_empty() {
            sections.push(Section { title: "Categories".into(), layout: Layout::Shelf, image_aspect: 4.0 / 3.0, items: games });
        }
        Ok(Page {
            title: format!("Search: {query}"),
            sections,
            web_url: format!("{SITE_URL}/search?term={}", urlencode(query)),
            ..Default::default()
        })
    }

    fn following(&self) -> Result<Page> {
        if self.session().is_none() {
            return Ok(Page {
                title: "Following".into(),
                subtitle: "Log in (top right) to see the live channels you follow.".into(),
                ..Default::default()
            });
        }
        let q = format!(
            "query{{ currentUser{{ followedLiveUsers(first:100){{ edges{{ node{{ login displayName profileImageURL(width:300) stream{{ {STREAM_FIELDS} }} }} }} }} }} }}"
        );
        let v = self.gql_user(json!({ "query": q }))?;
        if at(&v, &["data", "currentUser", "followedLiveUsers"]).is_none_or(|x| x.is_null()) {
            let msg = s(&v, &["errors", "0", "message"]);
            bail!("Twitch couldn't list the channels you follow right now ({}). Try again later.", if msg.is_empty() { "no answer" } else { &msg });
        }
        let mut items: Vec<Item> = arr(at(&v, &["data", "currentUser", "followedLiveUsers", "edges"]))
            .iter()
            .filter_map(|e| e.get("node"))
            .map(user_item)
            .collect();
        items.sort_by(|a, b| b.viewers.cmp(&a.viewers));
        Ok(Page {
            title: "Following".into(),
            subtitle: if items.is_empty() { "None of the channels you follow are live right now.".into() } else { format!("{} live", items.len()) },
            sections: vec![Section { layout: Layout::Grid, image_aspect: 0.5625, items, ..Default::default() }],
            web_url: format!("{SITE_URL}/directory/following"),
            ..Default::default()
        })
    }

    /// Logins of followed channels that are live (for the left rail).
    pub fn followed_live_logins(&self) -> Vec<String> {
        self.following()
            .map(|p| p.sections.into_iter().flat_map(|s| s.items).map(|i| i.channel).collect())
            .unwrap_or_default()
    }

    // ------------------------------------------------------------ signed in

    /// The signed-in user's points on a channel (and a bonus chest, if one is waiting).
    pub fn points(&self, login: &str) -> Result<Points> {
        let v = self.gql_user(json!({
            "operationName": "ChannelPointsContext",
            "variables": { "channelLogin": login },
            "extensions": { "persistedQuery": { "version": 1, "sha256Hash": "374314de591e69925fce3ddc2bcf085796f56ebb8cad67a0daa3165c03adc345" } }
        }))?;
        Ok(parse_points(&v))
    }

    pub fn claim_points(&self, channel_id: &str, claim_id: &str) -> Result<()> {
        self.gql_user(json!({
            "operationName": "ClaimCommunityPoints",
            "variables": { "input": { "claimID": claim_id, "channelID": channel_id } },
            "extensions": { "persistedQuery": { "version": 1, "sha256Hash": "46aaeebe02c99afdf4fc97c7c0cba964124bf6b0af229395f1f6d1feed05b3d0" } }
        }))?;
        Ok(())
    }

    pub fn stream_ids(&self, login: &str) -> Result<StreamIds> {
        let q = "query($login:String!){ user(login:$login){ id stream{ id game{ id name } } } }";
        let v = self.gql(q, json!({ "login": login }))?;
        let u = at(&v, &["data", "user"]).filter(|u| !u.is_null()).ok_or_else(|| anyhow!("Channel {login} not found"))?;
        let st = u.get("stream").filter(|x| !x.is_null()).ok_or_else(|| anyhow!("{login} is offline"))?;
        Ok(StreamIds {
            channel_id: s(u, &["id"]),
            broadcast_id: s(st, &["id"]),
            game: s(st, &["game", "name"]),
            game_id: s(st, &["game", "id"]),
        })
    }

    /// Reports one minute of watching, as Twitch's player does every minute.
    /// It is what credits watch time and channel points to the signed-in user.
    pub fn minute_watched(&self, login: &str, ids: &StreamIds) -> Result<()> {
        let sess = self.session().ok_or_else(|| anyhow!("not signed in"))?;
        let url = self.spade_url(login)?;
        let event = json!([{
            "event": "minute-watched",
            "properties": {
                "broadcast_id": ids.broadcast_id,
                "channel_id": ids.channel_id,
                "channel": login,
                "client_time": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                "game": ids.game,
                "game_id": ids.game_id,
                "hidden": false,
                "is_live": true,
                "live": true,
                "logged_in": true,
                "minutes_logged": 1,
                "muted": false,
                "player": "site",
                "user_id": sess.user_id,
            }
        }]);
        let data = base64(serde_json::to_string(&event)?.as_bytes());
        let resp = self
            .agent
            .post(&url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .config()
            .http_status_as_error(false)
            .build()
            .send(format!("data={}", urlencode(&data)))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            bail!("watch report answered {status}");
        }
        Ok(())
    }

    /// The event endpoint named in the site's settings script (cached).
    fn spade_url(&self, login: &str) -> Result<String> {
        if let Some(u) = self.spade_url.lock().unwrap().clone() {
            return Ok(u);
        }
        let html = self.get_text(&format!("{SITE_URL}/{login}"))?;
        let find_spade = |t: &str| -> Option<String> {
            let i = t.find("\"spade_url\":\"").or_else(|| t.find("\"spadeUrl\":\""))?;
            let rest = &t[i..];
            let start = rest.find("https://")?;
            let end = rest[start..].find('"')?;
            Some(rest[start..start + end].to_string())
        };
        let url = match find_spade(&html) {
            Some(u) => u,
            None => {
                let i = html.find("/config/settings.").ok_or_else(|| anyhow!("watch endpoint not found"))?;
                let start = html[..i].rfind("https://").ok_or_else(|| anyhow!("watch endpoint not found"))?;
                let end = i + html[i..].find(".js").ok_or_else(|| anyhow!("watch endpoint not found"))? + 3;
                let js = self.get_text(&html[start..end])?;
                find_spade(&js).ok_or_else(|| anyhow!("watch endpoint not found"))?
            }
        };
        *self.spade_url.lock().unwrap() = Some(url.clone());
        Ok(url)
    }

    /// Sends a chat message as the signed-in user.
    pub fn send_chat(&self, channel_id: &str, message: &str) -> Result<()> {
        let q = "mutation($input: SendChatMessageInput!){ sendChatMessage(input:$input){ dropReason message{ id } } }";
        let nonce = format!("{:08x}{:08x}", rand_u32(), rand_u32());
        let v = self.gql_user(json!({ "query": q, "variables": { "input": { "channelID": channel_id, "message": message, "nonce": nonce } } }))?;
        let reason = s(&v, &["data", "sendChatMessage", "dropReason"]);
        if !reason.is_empty() {
            bail!("Twitch dropped the message: {}", reason.to_lowercase().replace('_', " "));
        }
        if at(&v, &["data", "sendChatMessage"]).is_none_or(|x| x.is_null()) {
            bail!("Twitch did not accept the message");
        }
        Ok(())
    }

    pub fn channel_id(&self, login: &str) -> Result<String> {
        let v = self.gql("query($login:String!){ user(login:$login){ id } }", json!({ "login": login }))?;
        let id = s(&v, &["data", "user", "id"]);
        if id.is_empty() { bail!("Channel {login} not found") } else { Ok(id) }
    }

    /// GQL as the signed-in user, with the TV app's client id that issued the token.
    fn gql_user(&self, body: Value) -> Result<Value> {
        let sess = self.session().ok_or_else(|| anyhow!("Log in first"))?;
        let mut resp = self
            .agent
            .post(GQL_URL)
            .header("Client-Id", crate::auth::TV_CLIENT_ID)
            .header("User-Agent", crate::auth::TV_USER_AGENT)
            .header("Origin", crate::auth::TV_ORIGIN)
            .header("Referer", crate::auth::TV_ORIGIN)
            .header("X-Device-Id", &sess.device_id)
            .header("Authorization", &format!("OAuth {}", sess.token))
            .header("Content-Type", "application/json")
            .config()
            .http_status_as_error(false)
            .build()
            .send(serde_json::to_vec(&body)?)?;
        let status = resp.status();
        let text = resp.body_mut().with_config().limit(16 << 20).read_to_string()?;
        if status.as_u16() == 401 {
            bail!("Your Twitch sign-in has expired. Log in again.");
        }
        if !status.is_success() {
            bail!("Twitch answered {status}: {}", text.chars().take(200).collect::<String>());
        }
        let v: Value = serde_json::from_str(&text)?;
        if let Some(msg) = at(&v, &["errors", "0", "message"]).and_then(|m| m.as_str())
            && v.get("data").is_none_or(|d| d.is_null() || d.as_object().is_some_and(|o| o.values().all(|x| x.is_null())))
        {
            bail!("Twitch: {msg}");
        }
        Ok(v)
    }

    // ------------------------------------------------------------ playback

    /// Title, category and viewers of a channel, for a pane's header.
    pub fn channel_info(&self, login: &str) -> Result<ChannelInfo> {
        if self.demo {
            return Ok(crate::demo::channel_info(login));
        }
        let q = "query($login:String!){ user(login:$login){ login displayName stream{ title viewersCount game{ displayName } } } }";
        let v = self.gql(q, json!({ "login": login }))?;
        let u = at(&v, &["data", "user"]).filter(|u| !u.is_null()).ok_or_else(|| anyhow!("Channel {login} not found"))?;
        let st = u.get("stream").filter(|x| !x.is_null());
        Ok(ChannelInfo {
            login: s(u, &["login"]),
            display_name: s(u, &["displayName"]),
            title: st.map(|x| s(x, &["title"])).unwrap_or_default(),
            game: st.map(|x| s(x, &["game", "displayName"])).unwrap_or_default(),
            viewers: st.map(|x| n(x, &["viewersCount"])).unwrap_or(0),
            live: st.is_some(),
        })
    }

    pub fn vod_info(&self, id: &str) -> Result<VodInfo> {
        if self.demo {
            return Ok(VodInfo { id: id.into(), title: "Demo broadcast".into(), channel: "demo".into(), length_secs: 3600.0 });
        }
        let q = "query($id:ID!){ video(id:$id){ id title lengthSeconds owner{ displayName } } }";
        let v = self.gql(q, json!({ "id": id }))?;
        let x = at(&v, &["data", "video"]).filter(|x| !x.is_null()).ok_or_else(|| anyhow!("Broadcast {id} not found"))?;
        Ok(VodInfo {
            id: s(x, &["id"]),
            title: s(x, &["title"]),
            channel: s(x, &["owner", "displayName"]),
            length_secs: n(x, &["lengthSeconds"]) as f64,
        })
    }

    /// The master HLS playlist of a live channel.
    pub fn live_master(&self, login: &str) -> Result<String> {
        let q = "query($login:String!){ streamPlaybackAccessToken(channelName:$login, params:{platform:\"web\", playerBackend:\"mediaplayer\", playerType:\"site\"}){ value signature } }";
        // Signed in, the playback session belongs to the user (counted as a logged-in viewer).
        let v = match self.session() {
            Some(_) => self
                .gql_user(json!({ "query": q, "variables": { "login": login } }))
                .or_else(|_| self.gql(q, json!({ "login": login })))?,
            None => self.gql(q, json!({ "login": login }))?,
        };
        let t = at(&v, &["data", "streamPlaybackAccessToken"]).filter(|t| !t.is_null()).ok_or_else(|| anyhow!("No playback token for {login}"))?;
        let url = format!(
            "https://usher.ttvnw.net/api/channel/hls/{}.m3u8?sig={}&token={}&allow_source=true&allow_audio_only=true&fast_bwe=true&p={}",
            login.to_lowercase(),
            s(t, &["signature"]),
            urlencode(&s(t, &["value"])),
            rand_u32() % 9_000_000 + 1_000_000
        );
        self.get_text(&url).map_err(|e| {
            if e.to_string().contains("404") { anyhow!("{login} is offline") } else { e }
        })
    }

    /// The master HLS playlist of a past broadcast.
    pub fn vod_master(&self, id: &str) -> Result<String> {
        let q = "query($id:ID!){ videoPlaybackAccessToken(id:$id, params:{platform:\"web\", playerBackend:\"mediaplayer\", playerType:\"site\"}){ value signature } }";
        let v = self.gql(q, json!({ "id": id }))?;
        let t = at(&v, &["data", "videoPlaybackAccessToken"]).filter(|t| !t.is_null()).ok_or_else(|| anyhow!("No playback token for broadcast {id}"))?;
        let url = format!(
            "https://usher.ttvnw.net/vod/{id}.m3u8?sig={}&token={}&allow_source=true&allow_audio_only=true&p={}",
            s(t, &["signature"]),
            urlencode(&s(t, &["value"])),
            rand_u32() % 9_000_000 + 1_000_000
        );
        self.get_text(&url)
    }

    pub fn get_text(&self, url: &str) -> Result<String> {
        let mut last = None;
        for attempt in 0..2 {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
            match self.agent.get(url).config().http_status_as_error(false).build().call() {
                Ok(mut resp) => {
                    let status = resp.status();
                    let text = resp.body_mut().with_config().limit(8 << 20).read_to_string()?;
                    if status.is_success() {
                        return Ok(text);
                    }
                    last = Some(anyhow!("{status}: {}", text.chars().take(200).collect::<String>()));
                    if status.as_u16() == 404 || status.as_u16() == 403 {
                        break;
                    }
                }
                Err(e) => last = Some(e.into()),
            }
        }
        Err(last.unwrap_or_else(|| anyhow!("request failed")))
    }

    pub fn get_bytes(&self, url: &str) -> Result<Vec<u8>> {
        let mut resp = self.agent.get(url).call()?;
        Ok(resp.body_mut().with_config().limit(64 << 20).read_to_vec()?)
    }

    fn gql(&self, query: &str, variables: Value) -> Result<Value> {
        let body = json!({ "query": query, "variables": variables });
        let mut resp = self
            .agent
            .post(GQL_URL)
            .header("Client-ID", CLIENT_ID)
            .header("Content-Type", "application/json")
            .config()
            .http_status_as_error(false)
            .build()
            .send(serde_json::to_vec(&body)?)?;
        let status = resp.status();
        let text = resp.body_mut().with_config().limit(16 << 20).read_to_string()?;
        if !status.is_success() {
            bail!("Twitch answered {status}: {}", text.chars().take(200).collect::<String>());
        }
        let v: Value = serde_json::from_str(&text)?;
        if v.get("data").is_none_or(|d| d.is_null()) {
            if let Some(msg) = at(&v, &["errors", "0", "message"]).and_then(|m| m.as_str()) {
                bail!("Twitch: {msg}");
            }
        }
        Ok(v)
    }
}

// ------------------------------------------------------------ parsing

fn parse_points(v: &Value) -> Points {
    let channel = at(v, &["data", "community", "channel"]);
    let cp = channel.and_then(|c| at(c, &["self", "communityPoints"])).filter(|x| !x.is_null());
    Points {
        channel_id: channel.map(|c| s(c, &["id"])).unwrap_or_default(),
        balance: cp.and_then(|c| c.get("balance")).and_then(|b| b.as_u64()),
        claim: cp.and_then(|c| at(c, &["availableClaim", "id"])).and_then(|x| x.as_str()).map(String::from),
    }
}

/// Standard base64 (with padding).
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            if k <= c.len() {
                out.push(T[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn parse_stream_edges(conn: Option<&Value>) -> (Vec<Item>, Option<String>) {
    let Some(conn) = conn.filter(|c| !c.is_null()) else { return (vec![], None) };
    let edges = arr(conn.get("edges"));
    let items = edges.iter().filter_map(|e| e.get("node")).filter_map(stream_item).collect();
    (items, next_cursor(conn))
}

fn parse_game_edges(conn: Option<&Value>) -> (Vec<Item>, Option<String>) {
    let Some(conn) = conn.filter(|c| !c.is_null()) else { return (vec![], None) };
    let items = arr(conn.get("edges")).iter().filter_map(|e| e.get("node")).filter_map(game_item).collect();
    (items, next_cursor(conn))
}

fn parse_vod_edges(conn: Option<&Value>, channel: &str) -> (Vec<Item>, Option<String>) {
    let Some(conn) = conn.filter(|c| !c.is_null()) else { return (vec![], None) };
    let items = arr(conn.get("edges"))
        .iter()
        .filter_map(|e| e.get("node"))
        .filter_map(|v| {
            let id = s(v, &["id"]);
            if id.is_empty() {
                return None;
            }
            Some(Item {
                id: format!("vod:{id}"),
                title: s(v, &["title"]),
                subtitle: channel.to_string(),
                meta: format!("{} · {} views", s(v, &["game", "displayName"]), fmt_count(n(v, &["viewCount"])))
                    .trim_start_matches(" · ")
                    .to_string(),
                badge: fmt_duration(n(v, &["lengthSeconds"]) as f64),
                image: s(v, &["previewThumbnailURL"]),
                web_url: format!("{SITE_URL}/videos/{id}"),
                ..Default::default()
            })
        })
        .collect();
    (items, next_cursor(conn))
}

fn next_cursor(conn: &Value) -> Option<String> {
    if !conn.pointer("/pageInfo/hasNextPage").and_then(|b| b.as_bool()).unwrap_or(false) {
        return None;
    }
    arr(conn.get("edges")).last().map(|e| s(e, &["cursor"])).filter(|c| !c.is_empty())
}

/// A live stream card.
pub fn stream_item(v: &Value) -> Option<Item> {
    let login = s(v, &["broadcaster", "login"]);
    if login.is_empty() {
        return None;
    }
    let viewers = n(v, &["viewersCount"]);
    let tags: Vec<String> = arr(v.get("freeformTags")).iter().map(|t| s(t, &["name"])).filter(|t| !t.is_empty()).take(3).collect();
    Some(Item {
        id: format!("ch:{login}"),
        title: s(v, &["title"]),
        subtitle: s(v, &["broadcaster", "displayName"]),
        meta: s(v, &["game", "displayName"]),
        badge: format!("{} viewers", fmt_count(viewers)),
        image: s(v, &["previewImageURL"]),
        avatar: s(v, &["broadcaster", "profileImageURL"]),
        tags: tags.join(" · "),
        live: true,
        viewers,
        channel: login.clone(),
        web_url: format!("{SITE_URL}/{login}"),
        ..Default::default()
    })
}

/// A channel card (search results, favorites): its live stream if any, else its picture.
fn user_item(u: &Value) -> Item {
    let login = s(u, &["login"]);
    if let Some(st) = u.get("stream").filter(|x| !x.is_null()) {
        let mut node = st.clone();
        node["broadcaster"] = json!({ "login": login, "displayName": s(u, &["displayName"]), "profileImageURL": s(u, &["profileImageURL"]) });
        if let Some(it) = stream_item(&node) {
            return it;
        }
    }
    let followers = n(u, &["followers", "totalCount"]);
    Item {
        id: format!("ch:{login}"),
        title: s(u, &["displayName"]),
        subtitle: "Offline".into(),
        meta: if followers > 0 { format!("{} followers", fmt_count(followers)) } else { String::new() },
        image: s(u, &["profileImageURL"]),
        avatar: s(u, &["profileImageURL"]),
        channel: login.clone(),
        web_url: format!("{SITE_URL}/{login}"),
        ..Default::default()
    }
}

fn game_item(v: &Value) -> Option<Item> {
    let name = s(v, &["name"]);
    if name.is_empty() {
        return None;
    }
    Some(Item {
        id: format!("game:{name}"),
        title: s(v, &["displayName"]),
        subtitle: format!("{} viewers", fmt_count(n(v, &["viewersCount"]))),
        image: s(v, &["boxArtURL"]),
        web_url: format!("{SITE_URL}/directory/category/{}", slug(&name)),
        ..Default::default()
    })
}

// ------------------------------------------------------------ helpers

/// Follows a path of object keys and array indices: `at(v, &["a", "0", "b"])`.
pub fn at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |v, k| match k.parse::<usize>() {
        Ok(i) if v.is_array() => v.get(i),
        _ => v.get(*k),
    })
}

/// A string at `path`, or "" (numbers are formatted).
pub fn s(v: &Value, path: &[&str]) -> String {
    match at(v, path) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn n(v: &Value, path: &[&str]) -> u64 {
    at(v, path).and_then(|x| x.as_u64().or_else(|| x.as_f64().map(|f| f as u64))).unwrap_or(0)
}

fn arr(v: Option<&Value>) -> &[Value] {
    v.and_then(|x| x.as_array()).map(|a| a.as_slice()).unwrap_or(&[])
}

/// 1234 → "1.2K", like the site.
pub fn fmt_count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => trim_decimal(n as f64 / 1_000.0, "K"),
        _ => trim_decimal(n as f64 / 1_000_000.0, "M"),
    }
}

fn trim_decimal(x: f64, unit: &str) -> String {
    if x >= 100.0 { format!("{x:.0}{unit}") } else { format!("{:.1}{unit}", x).replace(".0", "") }
}

/// Seconds → "1:02:03" or "2:03".
pub fn fmt_duration(secs: f64) -> String {
    let t = secs.max(0.0) as u64;
    let (h, m, s) = (t / 3600, (t / 60) % 60, t % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// Category URLs use lower-case, dash-separated names.
fn slug(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

pub fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn rand_u32() -> u32 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.finish() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_paths() {
        let v: Value = serde_json::json!({"a": [{"b": "x"}, {"b": 2}]});
        assert_eq!(s(&v, &["a", "0", "b"]), "x");
        assert_eq!(s(&v, &["a", "1", "b"]), "2");
        assert_eq!(s(&v, &["missing"]), "");
    }

    #[test]
    fn parses_streams_page() {
        // Trimmed real response of `streams(first:…)`.
        let v: Value = serde_json::from_str(r#"{"data":{"streams":{"edges":[
            {"cursor":"eyJzIjo0MDY4NX0=","node":{"id":"316878860402","title":"Day 6","viewersCount":40685,
             "previewImageURL":"https://static-cdn.jtvnw.net/previews-ttv/live_user_a-440x248.jpg","type":"live",
             "broadcaster":{"login":"some_channel","displayName":"Some Channel","profileImageURL":"https://x/p-50x50.png"},
             "game":{"name":"Attack on Titan 3","displayName":"Attack on Titan 3"},"freeformTags":[{"name":"English"}]}},
            {"cursor":"c2","node":{"id":"2","title":"no broadcaster","broadcaster":null}}],
            "pageInfo":{"hasNextPage":true}}}}"#).unwrap();
        let (items, cont) = parse_stream_edges(at(&v, &["data", "streams"]));
        assert_eq!(items.len(), 1);
        let it = &items[0];
        assert_eq!(it.id, "ch:some_channel");
        assert_eq!(it.subtitle, "Some Channel");
        assert_eq!(it.meta, "Attack on Titan 3");
        assert_eq!(it.badge, "40.7K viewers");
        assert!(it.live);
        assert_eq!(it.tags, "English");
        assert_eq!(cont.as_deref(), Some("c2"));
    }

    #[test]
    fn parses_games_and_vods() {
        let v: Value = serde_json::from_str(r#"{"edges":[{"cursor":"a","node":{"name":"Just Chatting","displayName":"Just Chatting","viewersCount":213250,"boxArtURL":"https://x/509658-285x380.jpg"}}],"pageInfo":{"hasNextPage":false}}"#).unwrap();
        let (games, cont) = parse_game_edges(Some(&v));
        assert_eq!(games[0].id, "game:Just Chatting");
        assert_eq!(games[0].subtitle, "213K viewers");
        assert!(cont.is_none());
        let v: Value = serde_json::from_str(r#"{"edges":[{"cursor":"a","node":{"id":"2962393040","title":"long one","lengthSeconds":50077,"viewCount":288958,"previewThumbnailURL":"https://x/thumb0-320x180.jpg","game":{"displayName":"Fortnite"}}}],"pageInfo":{"hasNextPage":true}}"#).unwrap();
        let (vods, cont) = parse_vod_edges(Some(&v), "shroud");
        assert_eq!(vods[0].id, "vod:2962393040");
        assert_eq!(vods[0].badge, "13:54:37");
        assert_eq!(vods[0].meta, "Fortnite · 289K views");
        assert_eq!(cont.as_deref(), Some("a"));
    }

    #[test]
    fn points_and_base64() {
        let v: Value = serde_json::from_str(r#"{"data":{"community":{"id":"49207184","channel":{"id":"49207184","self":{"communityPoints":{"balance":12345,"availableClaim":{"id":"abc-1"}}}}}}}"#).unwrap();
        let p = parse_points(&v);
        assert_eq!((p.channel_id.as_str(), p.balance, p.claim.as_deref()), ("49207184", Some(12345), Some("abc-1")));
        let v: Value = serde_json::from_str(r#"{"data":{"community":{"channel":{"id":"1","self":{"communityPoints":null}}}}}"#).unwrap();
        assert_eq!(parse_points(&v).balance, None);
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
    }

    #[test]
    fn formats() {
        assert_eq!(fmt_count(999), "999");
        assert_eq!(fmt_count(1000), "1K");
        assert_eq!(fmt_count(11_280_763), "11.3M");
        assert_eq!(fmt_duration(65.0), "1:05");
        assert_eq!(slug("Grand Theft Auto V"), "grand-theft-auto-v");
        assert_eq!(urlencode("a b&c"), "a%20b%26c");
    }
}
