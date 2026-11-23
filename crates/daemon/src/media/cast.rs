//! ThingCast receiver: parses YouTube / direct video URLs, manages the cast playback queue,
//! and stores temporary LAN-uploaded video clips for offline casting.

use std::fs;
use std::path::PathBuf;

use anyhow::{bail, Result};
use superbird_protocol::{CastItem, CastMediaKind, CastState};
use tokio::sync::Mutex;
use url::Url;
use uuid::Uuid;

pub const YOUTUBE_CAST_APP_ID: &str = "019a4f12-8b3c-7000-8000-000000000005";
/// Max size of a locally uploaded cast clip (64 MB).
pub const MAX_CAST_UPLOAD_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCastTarget {
    pub kind: CastMediaKind,
    pub canonical_url: String,
    pub video_id: Option<String>,
    pub default_title: String,
    pub thumbnail_url: Option<String>,
    pub start_sec: u32,
}

/// Parses a YouTube URL (`watch?v=`, `youtu.be/`, `shorts/`, `live/`, `embed/`), bare 11-char
/// YouTube video ID, or a safe `http(s)://` / `/api/cast/media/...` direct video URL.
pub fn parse_cast_url(raw: &str) -> Result<ParsedCastTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("cast URL must not be empty");
    }

    // Bare 11-character YouTube video ID (e.g. `jfKfPfyJRdk`).
    if is_youtube_id(trimmed) {
        return Ok(youtube_target(trimmed, 0));
    }

    // Relative LAN-uploaded media path served by superbirdd.
    if trimmed.starts_with("/api/cast/media/") {
        let name = trimmed.rsplit('/').next().unwrap_or("Local Video");
        return Ok(ParsedCastTarget {
            kind: CastMediaKind::DirectVideo,
            canonical_url: trimmed.to_string(),
            video_id: None,
            default_title: name.to_string(),
            thumbnail_url: None,
            start_sec: 0,
        });
    }

    let url = Url::parse(trimmed).map_err(|_| anyhow::anyhow!("invalid URL: {trimmed}"))?;
    match url.scheme() {
        "http" | "https" => {}
        other => bail!("unsupported URL scheme `{other}`; only http/https allowed"),
    }

    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let start_sec = extract_start_seconds(&url);

    if host == "youtu.be" || host == "www.youtu.be" {
        let seg = url
            .path_segments()
            .and_then(|mut s| s.next())
            .unwrap_or("");
        if is_youtube_id(seg) {
            return Ok(youtube_target(seg, start_sec));
        }
        bail!("invalid youtu.be video ID");
    }

    if host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtube-nocookie.com"
        || host.ends_with(".youtube-nocookie.com")
    {
        if let Some((_, v)) = url.query_pairs().find(|(k, _)| k == "v") {
            if is_youtube_id(&v) {
                return Ok(youtube_target(&v, start_sec));
            }
        }
        let segs: Vec<&str> = url
            .path_segments()
            .map(|s| s.filter(|p| !p.is_empty()).collect())
            .unwrap_or_default();
        if segs.len() >= 2 && matches!(segs[0], "shorts" | "live" | "embed" | "v") {
            if is_youtube_id(segs[1]) {
                return Ok(youtube_target(segs[1], start_sec));
            }
        }
        bail!("could not extract a YouTube video ID from `{trimmed}`");
    }

    let title = url
        .path_segments()
        .and_then(|s| s.filter(|p| !p.is_empty()).next_back())
        .unwrap_or(host.as_str())
        .to_string();

    Ok(ParsedCastTarget {
        kind: CastMediaKind::DirectVideo,
        canonical_url: url.into(),
        video_id: None,
        default_title: title,
        thumbnail_url: None,
        start_sec,
    })
}

fn youtube_target(id: &str, start_sec: u32) -> ParsedCastTarget {
    ParsedCastTarget {
        kind: CastMediaKind::Youtube,
        canonical_url: format!("https://www.youtube.com/watch?v={id}"),
        video_id: Some(id.to_string()),
        default_title: format!("YouTube · {id}"),
        thumbnail_url: Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
        start_sec,
    }
}

fn is_youtube_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn extract_start_seconds(url: &Url) -> u32 {
    let Some((_, val)) = url.query_pairs().find(|(k, _)| k == "t" || k == "start") else {
        return 0;
    };
    parse_time_spec(&val)
}

/// Parses `90`, `90s`, `1m30s`, `1h2m3s` into seconds.
fn parse_time_spec(raw: &str) -> u32 {
    if let Ok(n) = raw.parse::<u32>() {
        return n;
    }
    let mut total: u32 = 0;
    let mut num: u32 = 0;
    for ch in raw.chars() {
        if let Some(d) = ch.to_digit(10) {
            num = num.saturating_mul(10).saturating_add(d);
        } else {
            match ch {
                'h' | 'H' => total = total.saturating_add(num.saturating_mul(3600)),
                'm' | 'M' => total = total.saturating_add(num.saturating_mul(60)),
                's' | 'S' => total = total.saturating_add(num),
                _ => {}
            }
            num = 0;
        }
    }
    total.saturating_add(num)
}

pub struct CastManager {
    state: Mutex<CastState>,
    cache_dir: PathBuf,
}

impl CastManager {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self {
            state: Mutex::new(CastState::default()),
            cache_dir,
        }
    }

    pub async fn status(&self) -> CastState {
        self.state.lock().await.clone()
    }

    pub async fn play_or_enqueue(
        &self,
        url: &str,
        title: Option<String>,
        muted: Option<bool>,
        start_sec: Option<u32>,
        enqueue: bool,
    ) -> Result<CastState> {
        let parsed = parse_cast_url(url)?;
        let mut st = self.state.lock().await;
        let resolved_muted = muted.unwrap_or(st.muted);
        let item = CastItem {
            id: Uuid::now_v7().to_string(),
            url: parsed.canonical_url,
            video_id: parsed.video_id,
            kind: parsed.kind,
            title: title
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .unwrap_or(parsed.default_title),
            thumbnail_url: parsed.thumbnail_url,
            muted: resolved_muted,
            start_sec: start_sec.unwrap_or(parsed.start_sec),
        };

        if enqueue && st.active.is_some() {
            st.queue.push(item);
        } else {
            st.active = Some(item);
            st.is_playing = true;
            st.muted = resolved_muted;
            st.position_sec = start_sec.unwrap_or(parsed.start_sec);
        }
        Ok(st.clone())
    }

    pub async fn apply_control(&self, action: &str, value: Option<f64>) -> (CastState, bool) {
        let mut st = self.state.lock().await;
        let mut stopped = false;
        match action {
            "play" => st.is_playing = true,
            "pause" => st.is_playing = false,
            "toggle_play" => st.is_playing = !st.is_playing,
            "mute" => st.muted = true,
            "unmute" => st.muted = false,
            "toggle_mute" => st.muted = !st.muted,
            "seek" => {
                if let Some(sec) = value {
                    st.position_sec = sec.max(0.0) as u32;
                }
            }
            "next" => {
                if !st.queue.is_empty() {
                    let next = st.queue.remove(0);
                    st.position_sec = next.start_sec;
                    st.active = Some(next);
                    st.is_playing = true;
                } else {
                    st.active = None;
                    st.is_playing = false;
                    stopped = true;
                }
            }
            "stop" => {
                st.active = None;
                st.queue.clear();
                st.is_playing = false;
                st.position_sec = 0;
                stopped = true;
            }
            _ => {}
        }
        (st.clone(), stopped)
    }

    /// Saves a LAN-uploaded video clip into `<cache_dir>/<uuid>.<ext>` and returns its filename.
    pub fn store_upload(&self, bytes: &[u8], ext: &str) -> Result<String> {
        if bytes.is_empty() {
            bail!("empty video upload");
        }
        if bytes.len() > MAX_CAST_UPLOAD_BYTES {
            bail!("video upload exceeds {} MB limit", MAX_CAST_UPLOAD_BYTES / (1024 * 1024));
        }
        let clean_ext = match ext.to_ascii_lowercase().as_str() {
            "mp4" | "m4v" => "mp4",
            "webm" => "webm",
            "mov" => "mov",
            _ => "mp4",
        };
        fs::create_dir_all(&self.cache_dir)?;
        let filename = format!("{}.{clean_ext}", Uuid::now_v7());
        fs::write(self.cache_dir.join(&filename), bytes)?;
        Ok(filename)
    }

    pub fn upload_path(&self, filename: &str) -> Option<PathBuf> {
        if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
            return None;
        }
        let p = self.cache_dir.join(filename);
        p.is_file().then_some(p)
    }
}

/// Zero-install mobile/desktop ThingCast remote served at `GET /cast`.
pub const CAST_REMOTE_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>ThingCast — Cast to ThingOS</title>
  <style>
    * { box-sizing: border-box; margin: 0; padding: 0; }
    body {
      min-height: 100vh; background: radial-gradient(circle at top, #1e293b, #0a101d 70%);
      color: #f8fafc; font-family: -apple-system, BlinkMacSystemFont, system-ui, sans-serif;
      padding: 24px 16px; display: flex; justify-content: center;
    }
    .wrap { width: 100%; max-width: 520px; display: flex; flex-direction: column; gap: 16px; }
    h1 { font-size: 24px; font-weight: 700; }
    .sub { font-size: 13px; color: #94a3b8; margin-top: 4px; }
    .card {
      background: rgba(22, 27, 38, 0.82); border: 1px solid rgba(255,255,255,0.14);
      border-radius: 20px; padding: 18px; display: flex; flex-direction: column; gap: 12px;
    }
    input[type="text"], input[type="url"] {
      width: 100%; background: #0f172a; border: 1px solid rgba(255,255,255,0.2);
      color: #fff; border-radius: 12px; padding: 12px 14px; font-size: 15px;
    }
    .row { display: flex; gap: 10px; flex-wrap: wrap; }
    button {
      padding: 11px 16px; border-radius: 12px; border: none; font-size: 14px; font-weight: 600;
      cursor: pointer; background: rgba(255,255,255,0.12); color: #f8fafc;
    }
    button.primary { background: #ef4444; color: #fff; flex: 1; }
    button.accent { background: #38bdf8; color: #082f49; }
    .status { font-size: 13px; color: #34d399; min-height: 18px; }
    .now { font-size: 15px; font-weight: 600; }
    .muted { font-size: 12px; color: #94a3b8; }
    code { background: rgba(255,255,255,0.08); padding: 2px 6px; border-radius: 6px; font-size: 12px; }
  </style>
</head>
<body>
  <div class="wrap">
    <div>
      <h1>ThingCast</h1>
      <div class="sub">Cast YouTube videos, livestreams, or MP4 clips to your ThingOS Car Thing</div>
    </div>

    <div class="card">
      <input type="url" id="urlInput" placeholder="Paste YouTube URL (watch, youtu.be, shorts) or .mp4 URL" />
      <input type="text" id="titleInput" placeholder="Optional title" />
      <div class="row">
        <button class="primary" id="castBtn">▶ Cast Now</button>
        <button id="queueBtn">+ Queue</button>
      </div>
      <div class="status" id="msg"></div>
    </div>

    <div class="card">
      <div class="muted">NOW CASTING</div>
      <div class="now" id="nowTitle">Nothing playing</div>
      <div class="muted" id="queueInfo">Queue: 0 items</div>
      <div class="row">
        <button class="accent" onclick="ctrl('toggle_play')">⏯ Play/Pause</button>
        <button onclick="ctrl('toggle_mute')">🔇 Mute</button>
        <button onclick="ctrl('next')">⏭ Next</button>
        <button onclick="ctrl('stop')">⏹ Stop</button>
      </div>
    </div>

    <div class="card">
      <div class="muted">CAST LOCAL VIDEO (OFFLINE LAN)</div>
      <input type="file" id="fileInput" accept="video/mp4,video/webm,video/quicktime" />
      <button id="uploadBtn">Upload & Cast File</button>
    </div>

    <div class="card">
      <div class="muted">QUICK PRESETS</div>
      <div class="row">
        <button onclick="quickCast('https://www.youtube.com/watch?v=jfKfPfyJRdk', 'Lofi Girl Radio')">Lofi Girl</button>
        <button onclick="quickCast('https://www.youtube.com/watch?v=4xDzrJKXOOY', 'Synthwave Radio')">Synthwave</button>
      </div>
      <div class="muted">iOS Shortcut / CLI: POST <code>{"url":"..."}</code> to <code>/api/cast/play</code></div>
    </div>
  </div>
  <script>
    const msg = document.getElementById('msg');
    async function refresh() {
      try {
        const res = await fetch('/api/cast/status');
        const st = await res.json();
        document.getElementById('nowTitle').textContent = st.active
          ? `${st.is_playing ? '▶' : '❚❚'} ${st.active.title}${st.muted ? ' (Muted)' : ''}`
          : 'Nothing playing';
        document.getElementById('queueInfo').textContent = `Queue: ${(st.queue || []).length} item(s)`;
      } catch {}
    }
    async function castUrl(enqueue) {
      const url = document.getElementById('urlInput').value.trim();
      const title = document.getElementById('titleInput').value.trim() || undefined;
      if (!url) { msg.textContent = 'Enter a YouTube or video URL first.'; return; }
      const res = await fetch('/api/cast/play', {
        method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ url, title, enqueue })
      });
      const data = await res.json();
      msg.textContent = res.ok ? (enqueue ? 'Added to cast queue.' : 'Casting to ThingOS!') : (data.error || 'Cast failed');
      refresh();
    }
    async function quickCast(url, title) {
      document.getElementById('urlInput').value = url;
      document.getElementById('titleInput').value = title;
      await castUrl(false);
    }
    async function ctrl(action) {
      await fetch('/api/cast/control', {
        method: 'POST', headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ action })
      });
      refresh();
    }
    document.getElementById('castBtn').onclick = () => castUrl(false);
    document.getElementById('queueBtn').onclick = () => castUrl(true);
    document.getElementById('uploadBtn').onclick = async () => {
      const f = document.getElementById('fileInput').files[0];
      if (!f) { msg.textContent = 'Pick a video file first.'; return; }
      msg.textContent = 'Uploading…';
      const res = await fetch('/api/cast/upload?name=' + encodeURIComponent(f.name), {
        method: 'POST', headers: { 'content-type': f.type || 'video/mp4' }, body: f
      });
      const data = await res.json();
      msg.textContent = res.ok ? `Casting ${f.name}!` : (data.error || 'Upload failed');
      refresh();
    };
    refresh();
    setInterval(refresh, 4000);
  </script>
</body>
</html>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_youtube_variants_and_timestamps() {
        let p1 = parse_cast_url("https://www.youtube.com/watch?v=jfKfPfyJRdk&t=1m30s").unwrap();
        assert_eq!(p1.kind, CastMediaKind::Youtube);
        assert_eq!(p1.video_id.as_deref(), Some("jfKfPfyJRdk"));
        assert_eq!(p1.start_sec, 90);

        let p2 = parse_cast_url("https://youtu.be/4xDzrJKXOOY?t=45").unwrap();
        assert_eq!(p2.video_id.as_deref(), Some("4xDzrJKXOOY"));
        assert_eq!(p2.start_sec, 45);

        let p3 = parse_cast_url("https://www.youtube.com/shorts/dQw4w9WgXcQ").unwrap();
        assert_eq!(p3.video_id.as_deref(), Some("dQw4w9WgXcQ"));

        let p4 = parse_cast_url("jfKfPfyJRdk").unwrap();
        assert_eq!(p4.kind, CastMediaKind::Youtube);
    }

    #[test]
    fn parses_direct_video_and_rejects_unsafe_schemes() {
        let p = parse_cast_url("https://example.com/clips/demo.mp4").unwrap();
        assert_eq!(p.kind, CastMediaKind::DirectVideo);
        assert_eq!(p.default_title, "demo.mp4");

        assert!(parse_cast_url("javascript:alert(1)").is_err());
        assert!(parse_cast_url("file:///etc/passwd").is_err());
    }

    #[tokio::test]
    async fn cast_manager_queue_and_controls() {
        let dir = std::env::temp_dir().join(format!("thingcast-{}", Uuid::now_v7()));
        let mgr = CastManager::new(dir.clone());

        let st = mgr
            .play_or_enqueue("https://youtu.be/jfKfPfyJRdk", Some("Lofi".into()), None, None, false)
            .await
            .unwrap();
        assert_eq!(st.active.as_ref().unwrap().title, "Lofi");
        assert!(st.is_playing);

        let st = mgr
            .play_or_enqueue("https://youtu.be/4xDzrJKXOOY", Some("Synth".into()), None, None, true)
            .await
            .unwrap();
        assert_eq!(st.queue.len(), 1);

        let (st, stopped) = mgr.apply_control("next", None).await;
        assert!(!stopped);
        assert_eq!(st.active.as_ref().unwrap().title, "Synth");
        assert!(st.queue.is_empty());

        let (st, stopped) = mgr.apply_control("stop", None).await;
        assert!(stopped);
        assert!(st.active.is_none());
        let _ = fs::remove_dir_all(dir);
    }
}
