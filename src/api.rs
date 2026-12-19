//! The site's API, turned into `model` types. This is the only file that
//! knows how the website talks; replace the `live_*` functions with real
//! requests (see the skill's references/recon.md for how to find them).
//!
//! Rules that kept the reference apps reliable:
//! - Blocking calls on the shared `ureq::Agent`; callers run them on a
//!   background thread, never on the UI thread.
//! - Parse into `serde_json::Value` and pick fields defensively with the
//!   helpers below: sites change shape, and a missing field should drop one
//!   item, not fail the page.
//! - Send the headers the website's own client sends (User-Agent, client
//!   version headers, Accept-Language), or some endpoints answer differently.

use crate::model::{Item, Layout, Page, Route, Section};
use anyhow::{Result, bail};
use serde_json::Value;

pub const SITE_URL: &str = "https://www.twitch.tv";

/// Sidebar entries: (label, route key, SVG path of a 24x24 icon).
pub const NAV: [(&str, &str, &str); 4] = [
    ("Home", "home", "M10 20v-6h4v6h5v-8h3L12 3 2 12h3v8z"),
    ("Feed", "feed", "M4 6H2v14c0 1.1.9 2 2 2h14v-2H4V6zm16-4H8c-1.1 0-2 .9-2 2v12c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2zm0 14H8V4h12v12z"),
    ("Popular", "popular", "M16 6l2.29 2.29-4.88 4.88-4-4L2 16.59 3.41 18l6-6 4 4 6.3-6.29L22 12V6z"),
    ("Saved", "saved", "M17 3H7c-1.1 0-2 .9-2 2v16l7-3 7 3V5c0-1.1-.9-2-2-2z"),
];

pub struct Client {
    agent: ureq::Agent,
    demo: bool,
}

impl Client {
    pub fn new(agent: ureq::Agent, demo: bool) -> Self {
        Self { agent, demo }
    }

    /// Loads a page. `continuation` asks for the next part of a page that has one.
    pub fn page(&self, route: &Route, continuation: Option<&str>) -> Result<Page> {
        if self.demo {
            return Ok(crate::demo::page(route, continuation));
        }
        match route {
            Route::Nav(key) => self.live_nav(key, continuation),
            Route::Search(q) => self.live_search(q, continuation),
            Route::Item(id) => self.live_item(id),
        }
    }

    // ------------------------------------------------------------ live API
    // Replace these with the site's real endpoints.

    fn live_nav(&self, key: &str, _continuation: Option<&str>) -> Result<Page> {
        bail!("\"{key}\" is not connected to {SITE_URL} yet. Run with --demo to see sample data.")
    }

    fn live_search(&self, query: &str, _continuation: Option<&str>) -> Result<Page> {
        bail!("Search for \"{query}\" is not connected to {SITE_URL} yet.")
    }

    fn live_item(&self, id: &str) -> Result<Page> {
        bail!("Item {id} is not connected to {SITE_URL} yet.")
    }

    /// GET a JSON endpoint. Non-2xx answers become errors with the body's start,
    /// which is usually what explains them.
    #[allow(dead_code)]
    fn get_json(&self, url: &str) -> Result<Value> {
        let mut resp = self
            .agent
            .get(url)
            .header("Accept", "application/json")
            .config()
            .http_status_as_error(false)
            .build()
            .call()?;
        let status = resp.status();
        let text = resp.body_mut().with_config().limit(32 << 20).read_to_string()?;
        if !status.is_success() {
            bail!("{status} from {url}: {}", text.chars().take(300).collect::<String>());
        }
        Ok(serde_json::from_str(&text)?)
    }
}

// ------------------------------------------------------------ JSON helpers

/// Follows a path of object keys and array indices: `at(v, &["a", "0", "b"])`.
#[allow(dead_code)]
pub fn at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |v, k| match k.parse::<usize>() {
        Ok(i) if v.is_array() => v.get(i),
        _ => v.get(*k),
    })
}

/// A string at `path`, or "" (numbers are formatted).
#[allow(dead_code)]
pub fn s(v: &Value, path: &[&str]) -> String {
    match at(v, path) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Every object anywhere under `v` that has the key `key`. Handy for deeply
/// nested responses where the wrapper keys keep changing.
#[allow(dead_code)]
pub fn find_all<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            if let Some(x) = m.get(key) {
                out.push(x);
            }
            for x in m.values() {
                find_all(x, key, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| find_all(x, key, out)),
        _ => {}
    }
}

/// Builds a one-section page, the common case.
#[allow(dead_code)]
pub fn simple_page(title: &str, layout: Layout, items: Vec<Item>, web_url: String) -> Page {
    Page {
        title: title.to_string(),
        sections: vec![Section { title: String::new(), layout, image_aspect: 0.0, items }],
        web_url,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_paths() {
        let v: Value = serde_json::json!({"a": [{"b": "x"}, {"b": 2}], "c": {"d": {"b": "y"}}});
        assert_eq!(s(&v, &["a", "0", "b"]), "x");
        assert_eq!(s(&v, &["a", "1", "b"]), "2");
        assert_eq!(s(&v, &["missing"]), "");
        let mut found = Vec::new();
        find_all(&v, "b", &mut found);
        assert_eq!(found.len(), 3);
    }
}
