//! pocket-core: client for Pocket's public API (https://public.heypocketai.com/api/v1).
//!
//! Auth is a user API key (`pk_...`) sent as a Bearer token. All responses use
//! the envelope { success, data, error, error_code, pagination }. Parsing is
//! deliberately tolerant: Pocket's own app is closed-source and the public API
//! docs don't pin every field, so unknown/renamed fields must not break us.

pub mod audio;

use reqwest::Client as Http;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const DEFAULT_BASE: &str = "https://public.heypocketai.com/api/v1";

#[derive(Debug, Error)]
pub enum Error {
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("API error ({code}): {message}")]
    Api { code: String, message: String },
    #[error("not logged in")]
    NoKey,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("malformed API response: {0}")]
    Malformed(String),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// A recording as listed by the API. Every field is optional except `id`:
/// the API shape isn't fully documented, so we render whatever is present.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Recording {
    pub id: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default, alias = "name")]
    pub summary: Option<Value>,
    #[serde(default, alias = "recorded_at", alias = "started_at")]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default, alias = "duration_seconds")]
    pub duration: Option<f64>,
    #[serde(default, alias = "transcript")]
    pub transcript_preview: Option<Value>,
    #[serde(default, flatten)]
    pub extra: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Pagination {
    #[serde(default)]
    pub page: u32,
    #[serde(default)]
    pub limit: u32,
    #[serde(default, alias = "total_items")]
    pub total: u32,
    #[serde(default, alias = "totalPages")]
    pub total_pages: u32,
    #[serde(default, alias = "hasMore")]
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Page {
    #[serde(default)]
    pub recordings: Vec<Recording>,
    #[serde(default)]
    pub pagination: Pagination,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingDetail {
    #[serde(flatten)]
    pub recording: Recording,
    /// Everything else the detail endpoint returns: transcript, summary,
    /// action items, notes... kept raw so the UI can render it generically.
    #[serde(default, flatten)]
    pub body: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Cache {
    #[serde(default)]
    pub synced_at: Option<String>,
    #[serde(default)]
    pub recordings: Vec<Recording>,
}

pub struct Client {
    http: Http,
    base: String,
    api_key: String,
}

impl Client {
    pub fn new(base: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            http: Http::builder()
                .user_agent("pocket-for-linux/0.1")
                .build()
                .expect("reqwest client"),
            base: base.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
        }
    }

    async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        let resp = self
            .http
            .get(format!("{}{}", self.base, path))
            .bearer_auth(&self.api_key)
            .query(query)
            .send()
            .await?;
        Self::parse(resp).await
    }

    async fn parse(resp: reqwest::Response) -> Result<Value> {
        let status = resp.status();
        let body: Value = resp.json().await.map_err(|e| Error::Malformed(e.to_string()))?;
        if !status.is_success() || body.get("success") == Some(&Value::Bool(false)) {
            let code = body
                .get("error_code")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let message = body
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("HTTP {status}"));
            // Special-case auth failures with a clearer message.
            let authish = status.as_u16() == 401
                || status.as_u16() == 403
                || ["key", "auth", "token", "permission", "forbidden", "unauthorized"]
                    .iter()
                    .any(|k| code.to_lowercase().contains(k));
            if authish {
                return Err(Error::Api {
                    code,
                    message: format!(
                        "{message} — is this a valid *user* API key (pk_...) with the right scopes?"
                    ),
                });
            }
            return Err(Error::Api { code, message });
        }
        Ok(body)
    }

    fn extract_data(value: Value) -> Value {
        match value.get("data") {
            Some(d) => d.clone(),
            None => value,
        }
    }

    /// Fetch one page of recordings. `page` is 1-based.
    pub async fn list_recordings(&self, page: u32, limit: u32) -> Result<Page> {
        let body = self
            .get("/public/recordings", &[("page", &page.to_string()), ("limit", &limit.to_string())])
            .await?;
        // The envelope carries `pagination` at the top level (a sibling of
        // `data`), but tolerate it nested inside `data` too.
        let envelope_pagination = body.get("pagination").cloned();
        let data = Self::extract_data(body);
        // data may be an array, or an object with the array nested (e.g. {recordings: [...]}).
        let (items, pagination) = match data {
            Value::Array(items) => (items, None),
            Value::Object(mut map) => {
                let pagination = map.remove("pagination");
                let items = map
                    .into_values()
                    .find(Value::is_array)
                    .unwrap_or(Value::Array(Vec::new()));
                (
                    match items {
                        Value::Array(a) => a,
                        _ => Vec::new(),
                    },
                    pagination,
                )
            }
            _ => (Vec::new(), None),
        };
        let recordings: Vec<Recording> = items
            .into_iter()
            .filter_map(|v| match serde_json::from_value::<Recording>(v) {
                Ok(r) => Some(r),
                Err(_) => None, // skip non-object entries rather than failing the page
            })
            .collect();
        Ok(Page {
            recordings,
            pagination: envelope_pagination
                .or(pagination)
                .and_then(|p| serde_json::from_value(p).ok())
                .unwrap_or_default(),
        })
    }

    /// Fetch ALL recordings by walking pagination.
    pub async fn fetch_all(&self, on_page: impl Fn(usize, usize)) -> Result<Vec<Recording>> {
        let mut all = Vec::new();
        let mut page = 1u32;
        loop {
            let p = self.list_recordings(page, 50).await?;
            let count = p.recordings.len();
            let total_so_far = all.len() + count;
            on_page(page as usize, total_so_far);
            all.extend(p.recordings);
            let has_more = p.pagination.has_more
                || (p.pagination.total_pages > 0 && page < p.pagination.total_pages);
            if !has_more || count == 0 || page > 500 {
                break;
            }
            page += 1;
        }
        Ok(all)
    }

    /// Full details for one recording (transcript, summary, action items...).
    pub async fn recording_detail(&self, id: &str) -> Result<RecordingDetail> {
        let body = self
            .get(&format!("/public/recordings/{}", urlencode(id)), &[])
            .await?;
        let data = Self::extract_data(body);
        serde_json::from_value::<RecordingDetail>(data)
            .map_err(|e| Error::Malformed(format!("recording detail: {e}")))
    }

    /// Cheap validity check for a stored key.
    pub async fn validate(&self) -> Result<()> {
        self.list_recordings(1, 1).await.map(|_| ())
    }

    /// Upload a recording: requests a pre-signed URL, then PUTs the file.
    /// Returns the recording id when the API provides one.
    pub async fn upload_file(
        &self,
        path: &Path,
        title: &str,
        content_type: &str,
        duration_secs: Option<f64>,
    ) -> Result<Option<String>> {
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "recording.ogg".to_string());
        let recording_at = now_rfc3339();
        let body = serde_json::json!({
            "content_type": content_type,
            "duration": duration_secs.unwrap_or(0.0),
            "file_name": file_name,
            "recording_at": recording_at,
            "title": title,
        });
        let resp = self
            .http
            .post(format!("{}/public/recordings/upload-url", self.base))
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await?;
        let envelope = Self::parse(resp).await?;
        if envelope.get("success") == Some(&Value::Bool(false)) {
            let code = envelope
                .get("error_code")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let message = envelope
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("upload-url request rejected");
            return Err(Error::Api { code: code.to_string(), message: message.to_string() });
        }
        let find_str = |v: &Value, keys: &[&str]| -> Option<String> {
            let lower = |s: &str| s.to_lowercase().replace(['-', '_'], "");
            v.as_object().and_then(|o| {
                o.iter()
                    .find(|(k, _)| keys.iter().any(|key| lower(k) == lower(key)))
                    .and_then(|(_, val)| val.as_str().map(str::to_string))
            })
        };
        let scan = |v: &Value, keys: &[&str]| -> Option<String> {
            let data = v.get("data");
            find_str(v, keys).or_else(|| data.and_then(|d| find_str(d, keys))).or_else(|| {
                data.and_then(|d| d.as_object())
                    .and_then(|o| o.values().find_map(|inner| find_str(inner, keys)))
            })
        };
        let upload_url = scan(
            &envelope,
            &["upload_url", "uploadurl", "presigned_url", "url"],
        )
        .ok_or_else(|| {
            Error::Malformed(format!(
                "no upload URL in response: {}",
                serde_json::to_string(&envelope).unwrap_or_default()
            ))
        })?;
        let bytes = std::fs::read(path)?;
        let http = self
            .http
            .put(&upload_url)
            .header("Content-Type", content_type)
            .body(bytes)
            .send()
            .await?;
        if !http.status().is_success() {
            return Err(Error::Malformed(format!(
                "audio upload failed with HTTP {}",
                http.status()
            )));
        }
        Ok(scan(&envelope, &["recording_id", "recordingid", "id"]))
    }
}

/// UTC timestamp as RFC 3339, no chrono dependency.
pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

// ------------------------------------------------------------------ cache

pub fn cache_file(cache_dir: &Path) -> PathBuf {
    cache_dir.join("recordings.json")
}

pub fn load_cache(cache_dir: &Path) -> Cache {
    std::fs::read(cache_file(cache_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save_cache(cache_dir: &Path, cache: &Cache) -> Result<()> {
    std::fs::create_dir_all(cache_dir)?;
    let bytes = serde_json::to_vec_pretty(cache)?;
    std::fs::write(cache_file(cache_dir), bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(base: &str) -> Client {
        Client::new(base, "pk_test")
    }

    #[test]
    fn urlencode_basic() {
        assert_eq!(urlencode("rec_1/a b"), "rec_1%2Fa%20b");
    }

    #[tokio::test]
    async fn list_parses_envelope() {
        let (addr, hits) = mock_server(vec![serde_json::json!({
            "success": true,
            "data": {"recordings": [
                {"id": "r1", "title": "Weekly sync", "created_at": "2026-12-24T10:00:00Z", "duration": 1800.5},
                {"id": "r2", "title": "1:1"}
            ]},
            "pagination": {"page": 1, "limit": 50, "total": 2, "total_pages": 1, "has_more": false}
        })])
        .await;
        let c = client(&format!("http://{addr}"));
        let page = c.list_recordings(1, 50).await.unwrap();
        assert_eq!(page.recordings.len(), 2);
        assert_eq!(page.recordings[0].title.as_deref(), Some("Weekly sync"));
        assert_eq!(page.pagination.total_pages, 1);
        assert_eq!(*hits.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn list_tolerates_bare_array_data() {
        let (addr, _) = mock_server(vec![serde_json::json!({
            "success": true,
            "data": [{"id": "r1", "title": "x"}]
        })])
        .await;
        let c = client(&format!("http://{addr}"));
        let page = c.list_recordings(1, 50).await.unwrap();
        assert_eq!(page.recordings.len(), 1);
    }

    #[tokio::test]
    async fn auth_error_is_clear() {
        let (addr, _) = mock_server(vec![serde_json::json!({
            "success": false, "error": "forbidden", "error_code": "org_key_not_allowed"
        })])
        .await;
        let c = client(&format!("http://{addr}"));
        let err = c.list_recordings(1, 50).await.unwrap_err();
        assert!(err.to_string().contains("user"), "got: {err}");
    }

    #[tokio::test]
    async fn fetch_all_walks_pages() {
        let (addr, hits) = mock_server(vec![
            serde_json::json!({
                "success": true,
                "data": {"recordings": [{"id": "r1"}, {"id": "r2"}]},
                "pagination": {"page": 1, "total_pages": 2, "has_more": true}
            }),
            serde_json::json!({
                "success": true,
                "data": {"recordings": [{"id": "r3"}]},
                "pagination": {"page": 2, "total_pages": 2, "has_more": false}
            }),
        ])
        .await;
        let c = client(&format!("http://{addr}"));
        let all = c.fetch_all(|_, _| {}).await.unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(*hits.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn detail_flattens_body() {
        let (addr, _) = mock_server(vec![serde_json::json!({
            "success": true,
            "data": {
                "id": "r1",
                "title": "Weekly sync",
                "transcript": [{"speaker": "Ada", "text": "Hello"}],
                "summary": "We talked.",
                "action_items": [{"text": "Ship it"}]
            }
        })])
        .await;
        let c = client(&format!("http://{addr}"));
        let d = c.recording_detail("r1").await.unwrap();
        assert_eq!(d.recording.title.as_deref(), Some("Weekly sync"));
        assert!(d.body.get("transcript").is_some());
        assert!(d.body.get("summary").is_some());
    }

    #[tokio::test]
    async fn cache_roundtrip() {
        let dir = std::env::temp_dir().join(format!("pocket-core-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = Cache {
            synced_at: Some("now".into()),
            recordings: vec![Recording {
                id: "r1".into(),
                title: Some("t".into()),
                ..Default::default()
            }],
        };
        save_cache(&dir, &cache).unwrap();
        let loaded = load_cache(&dir);
        assert_eq!(loaded.recordings.len(), 1);
        assert_eq!(loaded.recordings[0].id, "r1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn upload_two_step_flow() {
        let (addr, hits) = mock_server_fn(|addr| {
            vec![
                serde_json::json!({
                    "success": true,
                    "data": {"recording_id": "rec_new", "upload_url": format!("http://{addr}/put-here")}
                }),
                serde_json::json!({}),
            ]
        })
        .await;
        let c = client(&format!("http://{addr}"));
        let dir = std::env::temp_dir().join(format!("pocket-up-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("test.ogg");
        std::fs::write(&file, b"fake-audio-bytes").unwrap();
        let rid = c
            .upload_file(&file, "Test meeting", "audio/ogg", Some(61.5))
            .await
            .unwrap();
        assert_eq!(rid.as_deref(), Some("rec_new"));
        assert_eq!(*hits.lock().unwrap(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn upload_url_extraction_variants() {
        for (url_key, id_key) in [
            ("upload_url", "recording_id"),
            ("uploadUrl", "id"),
            ("presigned_url", "recordingId"),
        ] {
            let (addr, hits) = mock_server_fn(move |addr| {
                vec![
                    serde_json::json!({
                        "success": true,
                        "data": {url_key: format!("http://{addr}/put"), id_key: "r9"}
                    }),
                    serde_json::json!({}),
                ]
            })
            .await;
            let c = client(&format!("http://{addr}"));
            let dir = std::env::temp_dir().join(format!(
                "pocket-up-variant-{}-{}",
                std::process::id(),
                url_key
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join("t.ogg");
            std::fs::write(&file, b"x").unwrap();
            let rid = c.upload_file(&file, "t", "audio/ogg", None).await.unwrap();
            assert_eq!(rid.as_deref(), Some("r9"), "variant {url_key}");
            assert_eq!(*hits.lock().unwrap(), 2);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    // --- minimal mock: serves canned JSON bodies in order, counts requests ---
    async fn mock_server_fn(
        build: impl FnOnce(std::net::SocketAddr) -> Vec<serde_json::Value>,
    ) -> (std::net::SocketAddr, std::sync::Arc<std::sync::Mutex<usize>>) {
        // Bind first so `build` can embed the address into its canned bodies.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let bodies = build(addr);
        spawn_mock(listener, bodies).await
    }

    async fn mock_server(
        bodies: Vec<serde_json::Value>,
    ) -> (std::net::SocketAddr, std::sync::Arc<std::sync::Mutex<usize>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        spawn_mock(listener, bodies).await
    }

    async fn spawn_mock(
        listener: tokio::net::TcpListener,
        bodies: Vec<serde_json::Value>,
    ) -> (std::net::SocketAddr, std::sync::Arc<std::sync::Mutex<usize>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let addr = listener.local_addr().unwrap();
        let hits = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let hits_clone = hits.clone();
        tokio::spawn(async move {
            let mut iter = bodies.into_iter();
            loop {
                let (mut sock, _) = match listener.accept().await {
                    Ok(x) => x,
                    Err(_) => break,
                };
                let hits = hits_clone.clone();
                let body = iter.next();
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let mut n = 0;
                    loop {
                        match sock.read(&mut buf[n..]).await {
                            Ok(0) => break,
                            Ok(k) => {
                                n += k;
                                if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    if let Some(body) = body {
                        *hits.lock().unwrap() += 1;
                        let bytes = serde_json::to_vec(&body).unwrap();
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                        let _ = sock.write_all(&bytes).await;
                    } else {
                        let _ = sock
                            .write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                    let _ = sock.flush().await;
                });
            }
        });
        (addr, hits)
    }
}
