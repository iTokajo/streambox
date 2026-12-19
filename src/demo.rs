//! Sample data for `--demo`: every screen works with no network, in the same
//! shapes `api.rs` returns. Images are `demo:` placeholders (letter tiles).

use crate::api::{ChannelInfo, fmt_count};
use crate::model::{Item, Layout, Page, Route, Section};

const CHANNELS: [(&str, &str, &str); 12] = [
    ("pgl", "PGL Major — Playoffs Day 2 · !bracket", "Counter-Strike"),
    ("pgl_b", "B stream — Playoffs Day 2", "Counter-Strike"),
    ("lumen_plays", "ranked grind, then viewer games", "VALORANT"),
    ("basalt", "ZIMOWA ZADYMKA / SPAWN ENJOYERS", "League of Legends"),
    ("kestrel_runs", "Speedrun any% WR attempts all day", "Super Mario 64"),
    ("emberfps", "first person mode is actually good??", "Fortnite"),
    ("meadow_art", "Just Chatting & art later", "Just Chatting"),
    ("cinder_souls", "DARK SOULS marathon", "Dark Souls: Remastered"),
    ("harbor_tv", "LAN finals co-stream — all POVs", "League of Legends"),
    ("orchard", "cozy farming, chat picks the crops", "Stardew Valley"),
    ("nimbus", "bullet hell no-hit runs", "Touhou"),
    ("prairie_dj", "vinyl only DJ set", "Music"),
];
const GAMES: [&str; 10] = [
    "Just Chatting", "Counter-Strike", "League of Legends", "VALORANT", "Fortnite", "Grand Theft Auto V",
    "Dota 2", "Minecraft", "Music", "Art",
];

fn channel(n: usize) -> Item {
    let (login, title, game) = CHANNELS[n % CHANNELS.len()];
    let viewers = (48_213u64 / (n as u64 + 1)) + (n as u64 * 137) % 900;
    Item {
        id: format!("ch:{login}"),
        title: title.into(),
        subtitle: login.into(),
        meta: game.into(),
        badge: format!("{} viewers", fmt_count(viewers)),
        image: format!("demo:{n}"),
        avatar: format!("demo:a{n}"),
        tags: ["English", "esports", "Polski", "speedrun"][n % 4].into(),
        live: true,
        viewers,
        channel: login.into(),
        web_url: format!("{}/{login}", crate::api::SITE_URL),
        ..Default::default()
    }
}

pub fn page(route: &Route, continuation: Option<&str>, favorites: &[String]) -> Page {
    std::thread::sleep(std::time::Duration::from_millis(250)); // keep loading states honest
    let part: usize = continuation.and_then(|c| c.parse().ok()).unwrap_or(0);
    match route {
        Route::Nav(k) if k == "categories" => Page {
            title: "Categories".into(),
            sections: vec![Section {
                layout: Layout::Grid,
                image_aspect: 4.0 / 3.0,
                items: (0..20)
                    .map(|i| Item {
                        id: format!("game:{}", GAMES[i % GAMES.len()]),
                        title: GAMES[i % GAMES.len()].into(),
                        subtitle: format!("{} viewers", fmt_count(213_250 / (i as u64 + 1))),
                        image: format!("demo:g{i}"),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }],
            ..Default::default()
        },
        Route::Nav(k) if k == "favorites" => Page {
            title: "Favorites".into(),
            subtitle: if favorites.is_empty() { "Star a channel on its page to keep it here and in the left rail.".into() } else { String::new() },
            sections: vec![Section {
                layout: Layout::Grid,
                image_aspect: 0.5625,
                items: favorites
                    .iter()
                    .map(|f| {
                        let n = CHANNELS.iter().position(|c| c.0 == f).unwrap_or(0);
                        Item { id: format!("ch:{f}"), subtitle: f.clone(), channel: f.clone(), ..channel(n) }
                    })
                    .collect(),
                ..Default::default()
            }],
            ..Default::default()
        },
        Route::Item(id) if id.starts_with("ch:") => {
            let login = &id[3..];
            let n = CHANNELS.iter().position(|c| c.0 == login).unwrap_or(0);
            Page {
                title: login.into(),
                subtitle: "1.7M followers · LIVE now".into(),
                body: "Tournaments, co-streams and all the POVs. Demo channel.".into(),
                image: format!("demo:a{n}"),
                key: login.into(),
                sections: vec![
                    Section { title: "Live now".into(), layout: Layout::Grid, image_aspect: 0.5625, items: vec![channel(n)] },
                    Section {
                        title: "Past broadcasts · open one to clip it".into(),
                        layout: Layout::Grid,
                        image_aspect: 0.5625,
                        items: (0..8)
                            .map(|i| Item {
                                id: format!("vod:{}", 1000 + i),
                                title: format!("Day {} — full broadcast", 8 - i),
                                subtitle: login.into(),
                                meta: format!("{} views", fmt_count(28_000 / (i as u64 + 1))),
                                badge: format!("{}:{:02}:00", 3 + i % 5, (i * 7) % 60),
                                image: format!("demo:v{i}"),
                                ..Default::default()
                            })
                            .collect(),
                    },
                ],
                ..Default::default()
            }
        }
        Route::Item(id) => Page {
            title: id.trim_start_matches("game:").into(),
            subtitle: "45.9K viewers".into(),
            sections: vec![Section {
                layout: Layout::Grid,
                image_aspect: 0.5625,
                items: (0..12).map(|i| channel(i + part * 12)).collect(),
                ..Default::default()
            }],
            continuation: (part < 2).then(|| (part + 1).to_string()),
            ..Default::default()
        },
        Route::Search(q) => Page {
            title: format!("Search: {q}"),
            sections: vec![
                Section { title: "Channels".into(), layout: Layout::Shelf, image_aspect: 0.5625, items: (0..5).map(channel).collect() },
                Section { title: "Live".into(), layout: Layout::Grid, image_aspect: 0.5625, items: (5..12).map(channel).collect() },
            ],
            ..Default::default()
        },
        Route::Nav(_) => Page {
            title: "Live channels".into(),
            sections: vec![Section {
                layout: Layout::Grid,
                image_aspect: 0.5625,
                items: (0..12).map(|i| channel(i + part * 12)).collect(),
                ..Default::default()
            }],
            continuation: (part < 3).then(|| (part + 1).to_string()),
            ..Default::default()
        },
    }
}

pub fn channel_info(login: &str) -> ChannelInfo {
    let n = CHANNELS.iter().position(|c| c.0 == login).unwrap_or(0);
    let (_, title, game) = CHANNELS[n];
    ChannelInfo { login: login.into(), display_name: login.into(), title: title.into(), game: game.into(), viewers: 12_000, live: true }
}

const CHAT: [(&str, &str, &str); 10] = [
    ("kenta3110", "#FF7E00", "that clutch was insane"),
    ("okoge2", "#00D8FF", "CLIP IT"),
    ("nap125", "#B5FB29", "1v3 with 12 hp lmao"),
    ("motokura", "#9ACD32", "B stream has the better angle"),
    ("pokemotii", "#8A2BE2", "GG"),
    ("reolemon", "#FF4500", "map 3 next?"),
    ("hiron_3", "#DAA520", "who's casting today"),
    ("jbeleven", "#00D8FF", "the POV cam is a different game entirely"),
    ("ada_park", "", "first time catching this live"),
    ("femi", "#1E90FF", "replay that round pls"),
];

pub fn chat_message(n: usize) -> crate::chat::Message {
    let (name, color, text) = CHAT[n % CHAT.len()];
    crate::chat::Message { name: name.into(), color: color.into(), text: text.into() }
}
