# Pocket for Linux

A thin, native-feeling **desktop app for [Pocket](https://www.heypocket.com/) on Linux** (Tauri 2),
plus a script-only fallback. Sign in with your Pocket user API key, sync all your meetings, and
read transcripts, summaries, and action items locally — no macOS, no Windows, no Wine.

| Sign in | Library | Transcript |
|---|---|---|
| ![Sign-in screen](docs/screenshot-login.png) | ![Meeting library](docs/screenshot-library.png) | ![Transcript view](docs/screenshot-transcript.png) |

Structured summaries (overview / key points / decisions) render natively too:

![Structured summary](docs/screenshot-structured-summary.png)

## Desktop app (recommended)

```bash
# from a release (once available) or build it yourself:
cargo tauri build        # produces .deb and AppImage
```

- **Login** — paste your Pocket user API key (`pk_…`, `recordings:write` scope); it's stored
  locally with `0600` permissions and sent only to Pocket's official API.
- **Sync** — walks every page of your recordings into a local cache, so browsing works offline.
- **Read** — transcripts (with speakers), summaries, and action items in a clean reading view.

## Script-only capture (`pocket-linux.sh`)

The original workflow: record your microphone **and desktop/system audio** (Google Meet, Zoom,
Teams — anything you hear) via the PulseAudio/PipeWire `.monitor` source, then upload through
Pocket's public API so it gets transcribed/summarized and synced to your device and apps.

## Why not a Granola-for-Linux-style rebuild?

The [Granola-for-Linux](https://github.com/tirtha4/Granola-for-Linux) trick only works because
Granola is **Electron**: its `.dmg` ships all the app logic as portable JavaScript (`app.asar`),
so the macOS runtime can be swapped for a Linux one.

**Pocket's desktop app is not Electron — it's [Tauri](https://tauri.app/) 2.x** (verified by
unpacking both the macOS `.dmg` and the Windows NSIS installer, v0.3.173):

- No `app.asar` and no Electron framework — just two compiled Rust binaries (`Pocket`, `pocket-recorder`).
- The frontend and all logic (Firebase auth, SQLite with encryption, upload pipeline) are compiled
  into the machine-code binary per-platform.
- The recorder sidecar does audio capture via `cpal` + CoreAudio taps + WebRTC audio processing and
  encodes Opus/OGG — also compiled, closed-source.

There is nothing portable to swap a Linux runtime into, so a direct rebuild is impossible without
Pocket's source code.

**But the same end result is achievable another way.** Pocket exposes an official public API
([docs](https://docs.heypocketai.com/docs/api)) with an authenticated recording-upload endpoint
(user API key with `recordings:write` scope). This project uses it:

```
Linux: parecord (mic) ─┐
                       ├─> ffmpeg amix -> Opus/OGG -> POST upload-url -> PUT to S3 -> Pocket
       parecord (monitor) ──┘
```

The `.monitor` source of your default output device carries **everything playing on the machine**,
which is exactly the "system audio" the official macOS/Windows app captures.

## Setup

1. Install dependencies:
   ```bash
   sudo apt install ffmpeg pulseaudio-utils    # Debian/Ubuntu
   sudo dnf install ffmpeg pulseaudio-utils    # Fedora
   ```
   (PipeWire users already have compatibility via `pipewire-pulse` — no extra packages.)

2. Get a Pocket **user** API key with the `recordings:write` scope. Look in Pocket's settings
   (app or [app.heypocket.com](https://app.heypocket.com)) for API keys; note the upload endpoint
   explicitly rejects *organization* keys. Depending on your plan this may require Pocket Pro.

3. Store the key:
   ```bash
   mkdir -p ~/.config
   printf 'POCKET_API_KEY=pk_xxxxxxxx\n' > ~/.config/pocket-linux.conf
   chmod 600 ~/.config/pocket-linux.conf
   ```

4. Sanity-check:
   ```bash
   ./pocket-linux.sh doctor
   ./pocket-linux.sh sources
   ```

## Use it

```bash
./pocket-linux.sh record "Weekly sync"    # Ctrl-C stops -> mixes -> uploads
./pocket-linux.sh record --no-system "Dictation"
./pocket-linux.sh upload ~/somefile.ogg "Imported talk"
./pocket-linux.sh list                    # recent recordings in your account
```

Recordings are kept in `~/Pocket-recordings/` (so nothing is lost if an upload fails — re-run
`upload` on the file). After upload, Pocket processes the audio and the transcript, summary, and
action items appear everywhere your account is signed in, including the physical device.

### Options (env or `~/.config/pocket-linux.conf`)

| Variable | Default | Meaning |
|---|---|---|
| `POCKET_MIC` | auto-detected default source | microphone PulseAudio/PipeWire source name |
| `POCKET_SYSTEM` | `.monitor` of default sink | system-audio source name |
| `POCKET_FORMAT` | `ogg` | `ogg` (recommended, matches Pocket's native format) / `wav` / `mp3` |
| `POCKET_OUT_DIR` | `~/Pocket-recordings` | where recordings are stored |
| `POCKET_POLL_MAX` / `POCKET_POLL_WAIT` | `0` / `30` | poll for processing completion after upload |

## Status / caveats

- ✅ Tested here: mixing/encoding pipeline, API request shape, pre-signed-URL upload flow,
  and error handling (against a mock server, since this build environment has no audio hardware).
- ⚠️ Not yet tested against the live API (needs your real API key) or with real desktop audio.
  First-run items to verify: that the upload-url response field is where the pre-signed URL
  actually lives (the script tries the likely names and prints the raw response if not), that
  `audio/ogg` is accepted, and whether uploading triggers transcription automatically. If
  something is off, the script prints the exact API response — open an issue with that output.
- The `record` command needs a running PulseAudio/PipeWire session (any normal desktop has one).
- Like the official app, no bot joins your call; recording happens locally.
- Pocket's recorder binary uses the cross-platform `cpal` library, so a native Linux port would
  be straightforward *for Pocket's team* — a Linux app request on their feedback board is
  worth upvoting too.
