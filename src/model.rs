//! The app's own data model. `api.rs` turns the site's responses into these;
//! the UI only ever sees them (through `main.rs`), never raw JSON or HTML.
//!
//! Almost every content site fits this shape: a page is a list of sections,
//! a section is a titled list of items, and an item opens another page.
//! Extend `Item` with the fields your site needs (price, score, author...)
//! rather than inventing a parallel model.

/// Where a page comes from. Every navigation is a `Route`, so back/forward,
/// reload and "open in browser" all work the same way.
#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    /// A top-level sidebar entry, by its key in `api::NAV`.
    Nav(String),
    Search(String),
    /// An item's own page (article, product, thread, profile...).
    Item(String),
}

#[derive(Clone, Debug, Default)]
pub struct Page {
    pub title: String,
    /// Optional text shown under the title (a description, a byline).
    pub subtitle: String,
    /// Long text for detail pages (article body, post text), shown before the sections.
    pub body: String,
    /// Header image for detail pages.
    pub image: String,
    pub sections: Vec<Section>,
    /// Opaque token for the next part of the page, if the site paginates.
    pub continuation: Option<String>,
    /// The page on the website, for "Open in browser" and "Copy link".
    pub web_url: String,
    /// Channel login for channel pages (enables "Watch" and "Favorite").
    pub key: String,
}

#[derive(Clone, Debug, Default)]
pub struct Section {
    pub title: String,
    pub layout: Layout,
    /// Image height / width for this section: 0.5625 (16:9) for video,
    /// 1.0 for products, avatars and album art, 0.75 for photos. 0 = 16:9.
    pub image_aspect: f32,
    pub items: Vec<Item>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Layout {
    /// Wrapping grid of cards with images.
    #[default]
    Grid,
    /// Horizontal strip of cards (a "shelf").
    Shelf,
    /// One item per row: image on the left, text on the right.
    List,
    /// Full-width posts (Reddit, 9GAG, forums, blogs): title, meta, the image at
    /// its own shape (`Item::image_aspect`), then body text.
    Feed,
}

#[derive(Clone, Debug, Default)]
pub struct Item {
    /// Stable id understood by `api::Client::page(&Route::Item(id))`.
    pub id: String,
    pub title: String,
    /// Second line: author, channel, shop, subreddit...
    pub subtitle: String,
    /// Third line: date, views, price, comment count...
    pub meta: String,
    /// Short label drawn on the image (duration, "NEW", "LIVE").
    pub badge: String,
    /// Image URL, or empty for text-only items (no image box is drawn).
    pub image: String,
    /// This item's own image height / width, for `Layout::Feed` (0 = the section's).
    pub image_aspect: f32,
    /// Longer text shown under the image in `Layout::Feed`.
    pub body: String,
    /// The item on the website.
    pub web_url: String,
    /// Channel avatar (round, next to the title).
    pub avatar: String,
    /// Tag pills, joined with " · ".
    pub tags: String,
    /// A live stream: draws the LIVE pill and allows "+ add to multi-view".
    pub live: bool,
    pub viewers: u64,
    /// Channel login, when the item belongs to a channel.
    pub channel: String,
}
