//! HLS playlists as Twitch serves them: the master playlist (one variant per
//! quality) and media playlists (2-second MPEG-TS segments).

#[derive(Clone, Debug, PartialEq)]
pub struct Variant {
    /// "1080p60 (source)", "720p60", "480p", "audio_only".
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub bandwidth: u64,
    pub url: String,
}

impl Variant {
    pub fn is_source(&self) -> bool {
        self.name.contains("source")
    }
    pub fn is_audio(&self) -> bool {
        self.height == 0
    }
    /// A short label for the pane header: "1080p60", "480p".
    pub fn label(&self) -> String {
        self.name.split_whitespace().next().unwrap_or(&self.name).to_string()
    }
}

pub fn parse_master(text: &str) -> Vec<Variant> {
    let mut out = Vec::new();
    let mut names = std::collections::HashMap::new();
    let mut pending: Option<Variant> = None;
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
            if let (Some(g), Some(n)) = (attr(rest, "GROUP-ID"), attr(rest, "NAME")) {
                names.insert(g, n);
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let (width, height) = attr(rest, "RESOLUTION")
                .and_then(|r| r.split_once('x').map(|(w, h)| (w.parse().unwrap_or(0), h.parse().unwrap_or(0))))
                .unwrap_or((0, 0));
            let group = attr(rest, "VIDEO").unwrap_or_default();
            pending = Some(Variant {
                name: names.get(&group).cloned().unwrap_or(group),
                width,
                height,
                bandwidth: attr(rest, "BANDWIDTH").and_then(|b| b.parse().ok()).unwrap_or(0),
                url: String::new(),
            });
        } else if !line.is_empty() && !line.starts_with('#') {
            if let Some(mut v) = pending.take() {
                v.url = line.to_string();
                out.push(v);
            }
        }
    }
    out
}

/// The variant to show in an area `height` physical pixels tall: the smallest
/// one at least that tall (so 4 small panes don't each pull 1080p60), or the
/// biggest if none is. `max_height` caps it (0 = no cap).
pub fn pick_for_height(variants: &[Variant], height: u32, max_height: u32) -> Option<&Variant> {
    let mut video: Vec<&Variant> = variants.iter().filter(|v| !v.is_audio()).collect();
    if max_height > 0 {
        let capped: Vec<&Variant> = video.iter().copied().filter(|v| v.height <= max_height).collect();
        if !capped.is_empty() {
            video = capped;
        }
    }
    video.sort_by_key(|v| (v.height, v.bandwidth));
    video.iter().copied().find(|v| v.height >= height).or_else(|| video.last().copied())
}

/// The source (best) variant, for recording.
pub fn best(variants: &[Variant]) -> Option<&Variant> {
    variants.iter().filter(|v| !v.is_audio()).max_by_key(|v| (v.is_source(), v.height, v.bandwidth))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub seq: u64,
    pub duration: f64,
    pub url: String,
    /// Stitched ad (Twitch marks live content with the title "live").
    pub ad: bool,
    /// Wall-clock start (unix seconds), from EXT-X-PROGRAM-DATE-TIME.
    pub time: Option<f64>,
    /// Fragmented-MP4 streams: the init segment (EXT-X-MAP) this piece needs
    /// in front of it. None for MPEG-TS, whose segments stand alone.
    pub map: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct MediaPlaylist {
    pub segments: Vec<Segment>,
    pub ended: bool,
    pub target_duration: f64,
}

pub fn parse_media(text: &str) -> MediaPlaylist {
    let mut pl = MediaPlaylist::default();
    let mut seq = 0u64;
    let mut dur = 0.0;
    let mut title = String::new();
    let mut time = None;
    let mut in_ad_range = false;
    let mut map: Option<String> = None;
    for line in text.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("#EXT-X-MAP:") {
            map = attr(v, "URI");
        } else if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            seq = v.parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            pl.target_duration = v.parse().unwrap_or(2.0);
        } else if let Some(v) = line.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:") {
            time = parse_iso_time(v);
        } else if let Some(v) = line.strip_prefix("#EXT-X-DATERANGE:") {
            if v.contains("stitched-ad") || v.contains("twitch-ad-quartile") {
                in_ad_range = true;
            } else if v.contains("CLASS=\"twitch-stream-source\"") {
                in_ad_range = false;
            }
        } else if let Some(v) = line.strip_prefix("#EXTINF:") {
            let (d, t) = v.split_once(',').unwrap_or((v, ""));
            dur = d.parse().unwrap_or(2.0);
            title = t.to_string();
        } else if line == "#EXT-X-ENDLIST" {
            pl.ended = true;
        } else if line == "#EXT-X-DISCONTINUITY" {
            // Ads are bracketed by discontinuities; the title decides.
        } else if !line.is_empty() && !line.starts_with('#') {
            let ad = if title.is_empty() { in_ad_range } else { title != "live" };
            pl.segments.push(Segment { seq, duration: dur, url: line.to_string(), ad, time: time.take(), map: map.clone() });
            seq += 1;
            title.clear();
        }
    }
    pl
}

fn attr(line: &str, key: &str) -> Option<String> {
    // KEY=value or KEY="value, with commas"
    let mut rest = line;
    while !rest.is_empty() {
        let eq = rest.find('=')?;
        let k = rest[..eq].trim_start_matches(',').trim();
        let after = &rest[eq + 1..];
        let (val, next) = if let Some(stripped) = after.strip_prefix('"') {
            let end = stripped.find('"').unwrap_or(stripped.len());
            (&stripped[..end], stripped.get(end + 1..).unwrap_or(""))
        } else {
            let end = after.find(',').unwrap_or(after.len());
            (&after[..end], &after[end..])
        };
        if k == key {
            return Some(val.to_string());
        }
        rest = next.trim_start_matches(',');
    }
    None
}

/// "2026-12-19T13:53:56.717Z" → unix seconds.
pub fn parse_iso_time(s: &str) -> Option<f64> {
    let s = s.trim().trim_end_matches('Z');
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let time = time.split(['+']).next()?;
    let mut t = time.split(':');
    let (hh, mm): (i64, i64) = (t.next()?.parse().ok()?, t.next()?.parse().ok()?);
    let ss: f64 = t.next()?.parse().ok()?;
    // Days from civil (Howard Hinnant's algorithm).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some((days * 86400 + hh * 3600 + mm * 60) as f64 + ss)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Trimmed and scrubbed (no IPs, tokens or session ids).
    const MASTER: &str = r#"#EXTM3U
#EXT-X-TWITCH-INFO:NODE="x",CLUSTER="y"
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID="chunked",NAME="1080p60 (source)",AUTOSELECT=YES,DEFAULT=YES
#EXT-X-STREAM-INF:BANDWIDTH=4421259,RESOLUTION=1920x1080,CODECS="avc1.64002A,mp4a.40.2",VIDEO="chunked",FRAME-RATE=60.000
https://example.invalid/v1/playlist/source.m3u8
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID="720p60",NAME="720p60",AUTOSELECT=YES,DEFAULT=YES
#EXT-X-STREAM-INF:BANDWIDTH=3422999,RESOLUTION=1280x720,CODECS="avc1.4D4020,mp4a.40.2",VIDEO="720p60",FRAME-RATE=60.000
https://example.invalid/v1/playlist/720.m3u8
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID="480p30",NAME="480p",AUTOSELECT=YES,DEFAULT=YES
#EXT-X-STREAM-INF:BANDWIDTH=1427999,RESOLUTION=852x480,CODECS="avc1.4D401F,mp4a.40.2",VIDEO="480p30",FRAME-RATE=30.000
https://example.invalid/v1/playlist/480.m3u8
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID="audio_only",NAME="audio_only",AUTOSELECT=NO,DEFAULT=NO
#EXT-X-STREAM-INF:BANDWIDTH=160000,CODECS="mp4a.40.2",VIDEO="audio_only"
https://example.invalid/v1/playlist/audio.m3u8
"#;

    #[test]
    fn master_and_pick() {
        let v = parse_master(MASTER);
        assert_eq!(v.len(), 4);
        assert_eq!(v[0].name, "1080p60 (source)");
        assert_eq!(v[0].label(), "1080p60");
        assert_eq!(v[2].height, 480);
        assert!(v[3].is_audio());
        assert_eq!(pick_for_height(&v, 400, 0).unwrap().height, 480);
        assert_eq!(pick_for_height(&v, 700, 0).unwrap().height, 720);
        assert_eq!(pick_for_height(&v, 2000, 0).unwrap().height, 1080);
        assert_eq!(pick_for_height(&v, 2000, 720).unwrap().height, 720);
        assert!(best(&v).unwrap().is_source());
    }

    #[test]
    fn media_with_ad() {
        let text = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:8795\n\
            #EXT-X-PROGRAM-DATE-TIME:2026-12-19T13:53:56.717Z\n#EXTINF:2.000,live\nhttps://e.invalid/a.ts\n\
            #EXT-X-DISCONTINUITY\n#EXT-X-DATERANGE:ID=\"stitched-ad-1\",CLASS=\"twitch-stitched-ad\"\n\
            #EXTINF:2.002,Amazon|123\nhttps://e.invalid/ad.ts\n\
            #EXT-X-DISCONTINUITY\n#EXT-X-PROGRAM-DATE-TIME:2026-12-19T13:54:00.717Z\n#EXTINF:2.000,live\nhttps://e.invalid/b.ts\n";
        let pl = parse_media(text);
        assert_eq!(pl.segments.len(), 3);
        assert_eq!(pl.segments[0].seq, 8795);
        assert!(!pl.segments[0].ad && pl.segments[1].ad && !pl.segments[2].ad);
        assert_eq!(pl.segments[2].seq, 8797);
        let t0 = pl.segments[0].time.unwrap();
        assert!((pl.segments[2].time.unwrap() - t0 - 4.0).abs() < 1e-6);
        assert!(!pl.ended);
    }

    #[test]
    fn fmp4_init_segment() {
        let text = "#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:5\n#EXT-X-MAP:URI=\"https://e.invalid/init-0.mp4\"\n\
            #EXTINF:2.000,live\nhttps://e.invalid/5.mp4\n#EXT-X-MAP:URI=\"https://e.invalid/init-1.mp4\"\n#EXTINF:2.000,live\nhttps://e.invalid/6.mp4\n";
        let pl = parse_media(text);
        assert_eq!(pl.segments[0].map.as_deref(), Some("https://e.invalid/init-0.mp4"));
        assert_eq!(pl.segments[1].map.as_deref(), Some("https://e.invalid/init-1.mp4"));
        assert_eq!(parse_media("#EXTINF:2.0,live\nhttps://e.invalid/a.ts\n").segments[0].map, None);
    }

    #[test]
    fn times_and_urls() {
        assert_eq!(parse_iso_time("1970-01-02T00:00:01Z"), Some(86401.0));
        assert_eq!(parse_iso_time("2026-12-19T13:53:56.5Z").map(|t| t.fract()), Some(0.5));
    }
}
