#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use pocket_core::{self as core, Client, Recording, RecordingDetail};
use std::path::PathBuf;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager, State};

struct AppState {
    client: Mutex<Option<Arc<Client>>>,
    recording: Mutex<Option<LiveRecording>>,
}

struct LiveRecording {
    mic: Child,
    sys: Option<Child>,
    mic_wav: PathBuf,
    sys_wav: PathBuf,
    work_dir: PathBuf,
    title: String,
    started: Instant,
    system_source: Option<String>,
}

fn api_base() -> String {
    std::env::var("POCKET_API_BASE").unwrap_or_else(|_| core::DEFAULT_BASE.to_string())
}

fn key_file(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
    Ok(dir.join("api_key"))
}

fn load_saved_client(app: &AppHandle) -> Option<Arc<Client>> {
    let path = key_file(app).ok()?;
    let key = std::fs::read_to_string(path).ok()?.trim().to_string();
    if key.is_empty() {
        return None;
    }
    Some(Arc::new(Client::new(api_base(), key)))
}

fn client_or_err(state: &State<AppState>) -> Result<Arc<Client>, String> {
    state
        .client
        .lock()
        .map_err(|e| e.to_string())?
        .clone()
        .ok_or_else(|| "not logged in".to_string())
}

fn cache_dir(app: &AppHandle) -> Result<PathBuf, String> {
    app.path().app_data_dir().map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_login(app: AppHandle, state: State<'_, AppState>) -> Result<bool, String> {
    let mut guard = state.client.lock().map_err(|e| e.to_string())?;
    if guard.is_none() {
        *guard = load_saved_client(&app);
    }
    Ok(guard.is_some())
}

#[tauri::command]
async fn login(
    app: AppHandle,
    state: State<'_, AppState>,
    api_key: String,
) -> Result<(), String> {
    let key = api_key.trim().to_string();
    if key.is_empty() {
        return Err("API key is empty".into());
    }
    let client = Arc::new(Client::new(api_base(), key.clone()));
    client.validate().await.map_err(|e| e.to_string())?;

    let path = key_file(&app)?;
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(&path, &key).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    *state.client.lock().map_err(|e| e.to_string())? = Some(client);
    Ok(())
}

#[tauri::command]
async fn logout(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let path = key_file(&app)?;
    let _ = std::fs::remove_file(path);
    *state.client.lock().map_err(|e| e.to_string())? = None;
    Ok(())
}

#[derive(serde::Serialize)]
struct SyncReport {
    count: usize,
    synced_at: String,
}

/// Walk all pages of recordings and cache them locally.
#[tauri::command]
async fn sync(app: AppHandle, state: State<'_, AppState>) -> Result<SyncReport, String> {
    let client = client_or_err(&state)?;
    let all = client
        .fetch_all(|page, total| {
            let _ = app.emit(
                "sync-progress",
                serde_json::json!({ "page": page, "total": total }),
            );
        })
        .await
        .map_err(|e| e.to_string())?;
    let synced_at = chrono_now();
    let cache = core::Cache {
        synced_at: Some(synced_at.clone()),
        recordings: all,
    };
    core::save_cache(&cache_dir(&app)?, &cache).map_err(|e| e.to_string())?;
    Ok(SyncReport {
        count: cache.recordings.len(),
        synced_at,
    })
}

#[tauri::command]
async fn recordings(app: AppHandle) -> Result<Vec<Recording>, String> {
    Ok(core::load_cache(&cache_dir(&app)?).recordings)
}

#[tauri::command]
async fn last_sync(app: AppHandle) -> Result<Option<String>, String> {
    Ok(core::load_cache(&cache_dir(&app)?).synced_at)
}

/// Live details for one recording; falls back to the cached entry when the
/// network or API fails, so reading still works offline.
#[tauri::command]
async fn recording_detail(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<RecordingDetail, String> {
    let live = match client_or_err(&state) {
        Ok(client) => client.recording_detail(&id).await.ok(),
        Err(_) => None,
    };
    if let Some(d) = live {
        return Ok(d);
    }
    // Offline fallback: reconstruct a detail from the cached recording.
    let cached = core::load_cache(&cache_dir(&app)?)
        .recordings
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| format!("recording {id} not found in cache"))?;
    Ok(RecordingDetail {
        recording: cached,
        body: serde_json::json!({ "offline": true }),
    })
}

/// UTC timestamp as RFC 3339 (e.g. 2026-12-26T18:45:00Z) — no chrono needed.
fn chrono_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // Civil-from-days algorithm (Howard Hinnant).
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

#[derive(serde::Serialize)]
struct RecordInfo {
    mic_source: String,
    system_source: Option<String>,
}

/// Start capturing the microphone (and, when available, the system-audio
/// monitor) with parecord. `record_stop` mixes and uploads.
#[tauri::command]
async fn record_start(
    app: AppHandle,
    state: State<'_, AppState>,
    title: Option<String>,
) -> Result<RecordInfo, String> {
    let mut guard = state.recording.lock().map_err(|e| e.to_string())?;
    if guard.is_some() {
        return Err("a recording is already in progress".into());
    }
    let (mic_source, system_source) =
        core::audio::detect_sources().map_err(|e| e.to_string())?;

    let dir = cache_dir(&app)?.join("recordings");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mic_wav = dir.join(format!("mic-{ts}.wav"));
    let sys_wav = dir.join(format!("sys-{ts}.wav"));

    let mic = std::process::Command::new("parecord")
        .args(["--file-format=wav", &format!("--record-from={mic_source}")])
        .arg(&mic_wav)
        .spawn()
        .map_err(|e| format!("failed to start parecord ({e}) — is pulseaudio-utils installed?"))?;
    let sys = if let Some(src) = &system_source {
        match std::process::Command::new("parecord")
            .args(["--file-format=wav", &format!("--record-from={src}")])
            .arg(&sys_wav)
            .spawn()
        {
            Ok(child) => Some(child),
            Err(e) => {
                let _ = stop_child(&mic);
                return Err(format!("failed to start system-audio recorder ({e})"));
            }
        }
    } else {
        None
    };

    let title = title
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| format!("Recording {ts}"));
    *guard = Some(LiveRecording {
        mic,
        sys,
        mic_wav,
        sys_wav,
        work_dir: dir,
        title,
        started: Instant::now(),
        system_source: system_source.clone(),
    });
    Ok(RecordInfo {
        mic_source,
        system_source,
    })
}

fn stop_child(child: &Child) -> std::io::Result<()> {
    // SIGINT lets parecord finalize the WAV header cleanly.
    unsafe { libc::kill(child.id(), libc::SIGINT) };
    Ok(())
}

#[derive(serde::Serialize)]
struct UploadReport {
    recording_id: Option<String>,
    title: String,
    duration_secs: f64,
    file: String,
}

/// Stop the live recording, mix mic + system tracks, and upload to Pocket.
#[tauri::command]
async fn record_stop(app: AppHandle, state: State<'_, AppState>) -> Result<UploadReport, String> {
    let rec = {
        let mut guard = state.recording.lock().map_err(|e| e.to_string())?;
        guard
            .take()
            .ok_or_else(|| "no recording in progress".to_string())?
    };
    let _ = stop_child(&rec.mic);
    let mic_status = rec.mic.wait().map_err(|e| e.to_string())?;
    if let Some(sys) = &rec.sys {
        let _ = stop_child(sys);
        let _ = sys.wait();
    }
    if !mic_status.success() {
        return Err(format!("microphone recorder exited abnormally: {mic_status}"));
    }

    let sys_wav = if let Some(sys) = &rec.sys {
        match sys.try_wait() {
            Ok(Some(st)) if st.success() && rec.sys_wav.exists() => Some(rec.sys_wav.clone()),
            _ => {
                if rec.system_source.is_some() {
                    eprintln!("system track unusable — uploading mic only");
                }
                None
            }
        }
    } else {
        None
    };

    // Encoding is CPU-bound; push it off the async runtime.
    let out_ogg = rec.work_dir.join(format!(
        "{}.ogg",
        rec.title.replace(['/', ':'], "-").replace(' ', "_")
    ));
    let mic_wav = rec.mic_wav.clone();
    let out = out_ogg.clone();
    let sys_for_mix = sys_wav.clone();
    tauri::async_runtime::spawn_blocking(move || {
        core::audio::mix_to_ogg(&mic_wav, sys_for_mix.as_deref(), &out)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;

    let secs = core::audio::duration(&out_ogg).map_err(|e| e.to_string())?;
    let client = client_or_err(&state)?;
    let rid = client
        .upload_file(&out_ogg, &rec.title, "audio/ogg", Some(secs))
        .await
        .map_err(|e| e.to_string())?;

    // Keep the uploaded file; clean up the intermediate WAVs.
    let _ = std::fs::remove_file(&rec.mic_wav);
    if let Some(sys) = &rec.sys_wav {
        let _ = std::fs::remove_file(sys);
    }

    Ok(UploadReport {
        recording_id: rid,
        title: rec.title,
        duration_secs: secs,
        file: out_ogg.display().to_string(),
    })
}

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            if let Some(client) = load_saved_client(&app.handle()) {
                *app.state::<AppState>().client.lock().unwrap() = Some(client);
            }
            Ok(())
        })
        .manage(AppState {
            client: Mutex::new(None),
            recording: Mutex::new(None),
        })
        .invoke_handler(tauri::generate_handler![
            check_login,
            login,
            logout,
            sync,
            recordings,
            last_sync,
            recording_detail,
            record_start,
            record_stop
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
