//! pocket-core: client for Pocket's public API (https://public.heypocketai.com/api/v1).
//!
//! Auth is a user API key (`pk_...`) sent as a Bearer token. All responses use
//! the envelope { success, data, error, error_code, pagination }. Parsing is
//! deliberately tolerant: Pocket's own app is closed-source and the public API
//! docs don't pin every field, so unknown/renamed fields must not break us.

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
        eprintln!("[test] test arc ptr: {:p}", std::sync::Arc::as_ptr(&hits));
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

    // --- minimal mock: serves canned JSON bodies in order, counts requests ---
    async fn mock_server(
        bodies: Vec<serde_json::Value>,
    ) -> (std::net::SocketAddr, std::sync::Arc<std::sync::Mutex<usize>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = std::sync::Arc::new(std::sync::Mutex::new(0usize));
        let hits_clone = hits.clone();
        eprintln!("[mock] server arc ptr: {:p}", std::sync::Arc::as_ptr(&hits));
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
                        eprintln!("[mock] served body, hits now {} (ptr {:p})", hits.lock().unwrap(), std::sync::Arc::as_ptr(&hits));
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
