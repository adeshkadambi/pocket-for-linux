//! Dumps fixture JSON for headless UI screenshots: runs the REAL API client
//! against a mock Pocket server and prints exactly what the Tauri commands
//! hand to the UI (recordings list + detail per recording).
//!
//! Usage:
//!   POCKET_API_BASE=http://127.0.0.1:8901/api/v1 \
//!   POCKET_API_KEY=pk_fixture cargo run --example dump_fixture > fixture.json

use pocket_core::Client;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let base = std::env::var("POCKET_API_BASE")?;
    let key = std::env::var("POCKET_API_KEY")?;
    let client = Client::new(base, key);

    client.validate().await?; // login check
    let recordings = client.fetch_all(|_, _| {}).await?;

    let mut details = serde_json::Map::new();
    for r in &recordings {
        if let Ok(d) = client.recording_detail(&r.id).await {
            details.insert(r.id.clone(), serde_json::to_value(&d)?);
        }
    }

    let out = serde_json::json!({
        "recordings": recordings,
        "details": details,
        "sync_report": { "count": recordings.len(), "synced_at": "2026-12-26T12:00:00Z" },
    });
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}
