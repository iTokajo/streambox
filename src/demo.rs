//! Sample data for `--demo`: lets the UI be built, checked and screenshotted
//! with no network and no sign-in. Keep it working as the app grows; it is
//! how the app is verified after every change.
//!
//! It deliberately mixes the kinds of content sites have (products, articles,
//! text-only discussions), so every layout gets exercised. Once `api.rs` is
//! real, reshape this into sample data that looks like your site.

use crate::model::{Item, Layout, Page, Route, Section};

const WORDS: [&str; 16] = [
    "Aurora", "Basalt", "Cinder", "Delta", "Ember", "Fjord", "Granite", "Harbor", "Isle", "Juniper", "Kestrel",
    "Lumen", "Meadow", "Nimbus", "Orchard", "Prairie",
];
const PEOPLE: [&str; 6] = ["Ada Park", "Bo Nilsen", "Chidi Obi", "Dana Ruiz", "Emi Sato", "Femi Ade"];

fn w(n: usize) -> &'static str {
    WORDS[n % WORDS.len()]
}

/// A placeholder image URL: the app shows the letter tile instead of fetching it.
fn img(n: usize) -> String {
    format!("demo:{n}")
}

fn web(n: usize) -> String {
    format!("{}/item/{n}", crate::api::SITE_URL)
}

fn product(n: usize) -> Item {
    Item {
        id: format!("product-{n}"),
        title: format!("{} {} lamp", w(n), w(n * 3 + 1)),
        subtitle: format!("{} Goods", w(n * 5 + 2)),
        meta: format!("★ {}.{} · {} reviews", 3 + n % 2, (n * 7) % 10, (n * 37) % 400 + 5),
        badge: format!("${}", (n * 13) % 90 + 9),
        image: img(n),
        web_url: web(n),
        ..Default::default()
    }
}

fn article(n: usize) -> Item {
    Item {
        id: format!("article-{n}"),
        title: format!("{} and {}: notes from a year of building", w(n), w(n * 7 + 3)),
        subtitle: PEOPLE[n % PEOPLE.len()].into(),
        meta: format!("{} min read · {} days ago", n % 12 + 3, n % 30 + 1),
        badge: if n % 5 == 0 { "NEW".into() } else { String::new() },
        image: img(n),
        web_url: web(n),
        ..Default::default()
    }
}

/// Text-only, like a forum thread or a link aggregator entry.
fn post(n: usize) -> Item {
    Item {
        id: format!("post-{n}"),
        title: format!("Ask: how do you keep {} and {} in sync?", w(n).to_lowercase(), w(n * 3 + 5).to_lowercase()),
        subtitle: format!("by {} · {} points", PEOPLE[n % PEOPLE.len()], (n * 41) % 500 + 3),
        meta: format!("{} comments · {} hours ago", (n * 17) % 200, n % 23 + 1),
        badge: String::new(),
        image: String::new(),
        web_url: web(n),
        ..Default::default()
    }
}

/// A full-width post with its own image shape, like on a meme site or a forum.
fn feed_post(n: usize) -> Item {
    const ASPECTS: [f32; 6] = [0.5625, 1.0, 1.35, 0.75, 1.9, 0.5];
    Item {
        id: format!("article-{}", n + 500),
        title: format!("{} {} appreciation post", w(n * 3), w(n + 7)),
        subtitle: format!("{} · {} points", PEOPLE[(n + 2) % PEOPLE.len()], (n * 53) % 900 + 12),
        meta: format!("{} comments · {} hours ago", (n * 11) % 140, n % 23 + 1),
        badge: if n % 3 == 0 { "GIF".into() } else { String::new() },
        image: if n % 5 == 4 { String::new() } else { img(n + 500) },
        image_aspect: ASPECTS[n % ASPECTS.len()],
        body: if n % 2 == 0 {
            "Some posts have text under the image. It wraps to the width of the post and the row grows with it.".into()
        } else {
            String::new()
        },
        web_url: web(n + 500),
    }
}

fn section(title: &str, layout: Layout, image_aspect: f32, items: Vec<Item>) -> Section {
    Section { title: title.into(), layout, image_aspect, items }
}

pub fn page(route: &Route, continuation: Option<&str>) -> Page {
    // Simulate a slow network so loading states get exercised.
    std::thread::sleep(std::time::Duration::from_millis(250));
    let part: usize = continuation.and_then(|c| c.parse().ok()).unwrap_or(0);
    let next = |max: usize| (part < max).then(|| (part + 1).to_string());
    match route {
        Route::Nav(key) if key == "home" => Page {
            title: "Home".into(),
            sections: if part == 0 {
                vec![
                    section("Featured", Layout::Shelf, 1.0, (0..10).map(product).collect()),
                    section("Latest articles", Layout::Grid, 0.5625, (0..12).map(article).collect()),
                ]
            } else {
                // Untitled: continues the last section.
                vec![section("", Layout::Grid, 0.5625, (part * 12..part * 12 + 12).map(article).collect())]
            },
            continuation: next(3),
            web_url: crate::api::SITE_URL.into(),
            ..Default::default()
        },
        Route::Nav(key) if key == "popular" => Page {
            title: "Popular".into(),
            sections: vec![section("", Layout::List, 0.0, (part * 15..part * 15 + 15).map(post).collect())],
            continuation: next(4),
            ..Default::default()
        },
        Route::Nav(key) if key == "feed" => Page {
            title: "Feed".into(),
            sections: vec![section("", Layout::Feed, 0.0, (part * 8..part * 8 + 8).map(feed_post).collect())],
            continuation: next(5),
            ..Default::default()
        },
        Route::Nav(_) => Page {
            title: "Saved".into(),
            sections: vec![section("", Layout::List, 1.0, (0..6).map(product).collect())],
            ..Default::default()
        },
        Route::Search(q) => Page {
            title: format!("Results for \u{201c}{q}\u{201d}"),
            sections: vec![
                section("Products", Layout::Shelf, 1.0, (20..28).map(product).collect()),
                section("Articles", Layout::List, 0.5625, (20..26).map(article).collect()),
                section("Discussions", Layout::List, 0.0, (20..26).map(post).collect()),
            ],
            ..Default::default()
        },
        Route::Item(id) => {
            let (kind, n) = id.split_once('-').unwrap_or(("article", "0"));
            let n: usize = n.parse().unwrap_or(0);
            let it = match kind {
                "product" => product(n),
                "post" => post(n),
                _ => article(n),
            };
            Page {
                title: it.title.clone(),
                subtitle: format!("{} · {}", it.subtitle, it.meta),
                body: "This is an item's own page. A real app shows the article, post, product or \
                       profile here, with the actions the website offers. Long text wraps and the \
                       page scrolls."
                    .into(),
                image: it.image.clone(),
                sections: vec![match kind {
                    "product" => section("Similar", Layout::Shelf, 1.0, (n + 1..n + 9).map(product).collect()),
                    "post" => section("Replies", Layout::List, 0.0, (n + 1..n + 6).map(post).collect()),
                    _ => section("More to read", Layout::Shelf, 0.5625, (n + 1..n + 9).map(article).collect()),
                }],
                continuation: None,
                web_url: it.web_url,
            }
        }
    }
}
