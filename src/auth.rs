//! Signing in to Twitch with the device flow of Twitch's own TV app: the
//! user types a short code at twitch.tv/activate in their browser, and the
//! app only ever holds the resulting token (saved 0600 in the config, never
//! a password). The token is first-party, which is what lets the signed-in
//! features work: chat, followed channels, watch-time credit and channel
//! points (see points.rs).

use anyhow::{Result, anyhow, bail};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Twitch's Android TV app.
pub const TV_CLIENT_ID: &str = "ue6666qo983tsx6so1t0vnawi233wa";
pub const TV_USER_AGENT: &str =
    "Mozilla/5.0 (Linux; Android 7.1; Smart Box C1) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36";
pub const TV_ORIGIN: &str = "https://android.tv.twitch.tv";

#[derive(Clone, Debug)]
pub struct DeviceCode {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub interval: u64,
    pub expires_in: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Identity {
    pub access_token: String,
    pub refresh_token: String,
    pub user_id: String,
    pub login: String,
}

/// A random device id (hex), kept with the session like Twitch's apps do.
pub fn new_device_id() -> String {
    format!("{:08x}{:08x}{:08x}{:08x}", crate::api::rand_u32(), crate::api::rand_u32(), crate::api::rand_u32(), crate::api::rand_u32())
}

fn form(agent: &ureq::Agent, url: &str, device_id: &str, fields: &[(&str, &str)]) -> Result<(u16, Value)> {
    let body: String =
        fields.iter().map(|(k, v)| format!("{k}={}", crate::api::urlencode(v))).collect::<Vec<_>>().join("&");
    let mut resp = agent
        .post(url)
        .header("Client-Id", TV_CLIENT_ID)
        .header("User-Agent", TV_USER_AGENT)
        .header("Origin", TV_ORIGIN)
        .header("Referer", TV_ORIGIN)
        .header("X-Device-Id", device_id)
        .header("Accept", "application/json")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .config()
        .http_status_as_error(false)
        .build()
        .send(body)?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string()?;
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

pub fn start(agent: &ureq::Agent, device_id: &str) -> Result<DeviceCode> {
    let (status, v) = form(agent, "https://id.twitch.tv/oauth2/device", device_id, &[("client_id", TV_CLIENT_ID), ("scopes", "")])?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
    if status != 200 || s("device_code").is_empty() {
        bail!("Twitch refused the sign-in request ({status}): {}", s("message"));
    }
    Ok(DeviceCode {
        device_code: s("device_code"),
        user_code: s("user_code"),
        verification_uri: s("verification_uri"),
        interval: v.get("interval").and_then(|x| x.as_u64()).unwrap_or(5).max(1),
        expires_in: v.get("expires_in").and_then(|x| x.as_u64()).unwrap_or(1800),
    })
}

/// Waits until the user has entered the code (or `cancel` is set).
pub fn poll(agent: &ureq::Agent, device_id: &str, code: &DeviceCode, cancel: &Arc<AtomicBool>) -> Result<Identity> {
    let deadline = Instant::now() + Duration::from_secs(code.expires_in);
    let mut interval = code.interval;
    loop {
        for _ in 0..interval * 4 {
            if cancel.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if Instant::now() > deadline {
            bail!("The code expired. Try again.");
        }
        let (status, v) = form(
            agent,
            "https://id.twitch.tv/oauth2/token",
            device_id,
            &[
                ("client_id", TV_CLIENT_ID),
                ("device_code", &code.device_code),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ],
        )?;
        if status == 200 {
            let token = v.get("access_token").and_then(|x| x.as_str()).unwrap_or_default().to_string();
            let refresh = v.get("refresh_token").and_then(|x| x.as_str()).unwrap_or_default().to_string();
            let mut id = validate(agent, &token)?;
            id.refresh_token = refresh;
            return Ok(id);
        }
        let msg = v.get("message").and_then(|x| x.as_str()).unwrap_or_default();
        match msg {
            "authorization_pending" | "" => {}
            "slow_down" => interval += 5,
            "access_denied" => bail!("Sign-in was declined."),
            "expired_token" | "invalid device code" => bail!("The code expired. Try again."),
            _ if status == 400 => {}
            other => bail!("Sign-in failed: {other}"),
        }
    }
}

/// Checks a token and returns who it belongs to.
pub fn validate(agent: &ureq::Agent, token: &str) -> Result<Identity> {
    let mut resp = agent
        .get("https://id.twitch.tv/oauth2/validate")
        .header("Authorization", &format!("OAuth {token}"))
        .config()
        .http_status_as_error(false)
        .build()
        .call()?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string()?;
    if status == 401 {
        bail!("signed out");
    }
    let v: Value = serde_json::from_str(&text).map_err(|_| anyhow!("Unexpected answer from Twitch ({status})"))?;
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
    if s("user_id").is_empty() {
        bail!("Twitch did not accept the token ({status})");
    }
    Ok(Identity { access_token: token.to_string(), refresh_token: String::new(), user_id: s("user_id"), login: s("login") })
}

/// Tells Twitch to invalidate the token (best effort).
pub fn revoke(agent: &ureq::Agent, token: &str) {
    let body = format!("client_id={TV_CLIENT_ID}&token={}", crate::api::urlencode(token));
    let _ = agent
        .post("https://id.twitch.tv/oauth2/revoke")
        .header("Content-Type", "application/x-www-form-urlencoded")
        .config()
        .http_status_as_error(false)
        .build()
        .send(body);
}
