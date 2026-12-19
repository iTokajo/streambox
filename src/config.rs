//! Persistent settings, saved as JSON in the OS config folder.
//! Writes are atomic (temp file + rename) and the file is readable only by
//! the user, because it is also where sign-in tokens live.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const APP_DIR_NAME: &str = "streambox";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Window size in logical pixels, restored on the next start.
    pub window: Option<(f32, f32)>,
    /// Sidebar entry shown on start.
    pub start_nav: usize,
    /// Session for the site (tokens, cookies). Empty when signed out.
    pub session: Session,
    /// Favorite channels (logins), shown in the left rail and Favorites.
    pub favorites: Vec<String>,
    /// Channels open in the multi-view, restored on start.
    pub panes: Vec<String>,
    /// Multi-view layout: 0 grid, 1 one big + small.
    pub layout: i32,
    pub chat_visible: bool,
    /// Replay buffer length per pane, in seconds.
    pub buffer_secs: u32,
    /// Replay buffer quality: "source", "720", "480", or "off".
    pub record_quality: String,
    /// Highest quality a pane plays (0 = by pane size only).
    pub max_pane_height: u32,
    pub volume: f32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// Twitch login of the signed-in user.
    pub user_name: String,
    pub user_id: String,
    /// Sent with every signed-in request, like Twitch's own apps do.
    pub device_id: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds.
    pub expires_at: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            window: None,
            start_nav: 1,
            session: Session::default(),
            favorites: Vec::new(),
            panes: Vec::new(),
            layout: 0,
            chat_visible: true,
            buffer_secs: 120,
            record_quality: "source".into(),
            max_pane_height: 0,
            volume: 0.8,
        }
    }
}

/// Settings and sign-in: ~/Library/Application Support/<app>, ~/.config/<app>, %APPDATA%\<app>.
pub fn app_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join(APP_DIR_NAME)
}

/// Throwaway data (image cache): ~/Library/Caches/<app>, ~/.cache/<app>, %LOCALAPPDATA%\<app>.
pub fn cache_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join(APP_DIR_NAME)
}

fn path() -> PathBuf {
    app_dir().join("config.json")
}

impl Config {
    pub fn load() -> Self {
        std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let Ok(json) = serde_json::to_string_pretty(self) else { return };
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}
