#!/usr/bin/env bash
# Pocket for Linux — meeting capture + upload companion for the Pocket AI app.
#
# Pocket (heypocket.com) ships its desktop recorder only for macOS/Windows.
# It is a compiled Tauri/Rust app — NOT Electron — so it cannot be re-hosted
# on Linux the way Granola-for-Linux does. This script fills the gap using
# Pocket's official public API:
#
#   1. Record your microphone AND desktop/system audio locally via the
#      PulseAudio/PipeWire ".monitor" source, which captures everything you
#      hear (Google Meet, Zoom, Teams, any app) without touching your call.
#   2. Mix both tracks and encode them.
#   3. Upload via https://public.heypocketai.com/api/v1 so Pocket
#      transcribes/summarizes it like a desktop-app recording. It then
#      appears in your Pocket web/mobile apps and syncs to your device.
#
# One-time setup:
#   mkdir -p ~/.config
#   printf 'POCKET_API_KEY=pk_xxxxxxxx\n' > ~/.config/pocket-linux.conf
#   chmod 600 ~/.config/pocket-linux.conf
#   (Get a USER API key with the recordings:write scope from Pocket's
#    settings; organization keys are rejected by the upload endpoint.)
#
# Usage:
#   ./pocket-linux.sh doctor                # check deps + detect audio setup
#   ./pocket-linux.sh sources               # list mic and monitor sources
#   ./pocket-linux.sh record "Weekly sync"  # Ctrl-C stops, mixes, uploads
#   ./pocket-linux.sh record --no-system "Dictation"
#   ./pocket-linux.sh upload file.ogg "Weekly sync"
#   ./pocket-linux.sh list                  # recent recordings in your account
#
# Requirements: ffmpeg, curl, pulseaudio-utils (parecord/pactl) with a
# running PulseAudio or PipeWire (pipewire-pulse) session:
#   sudo apt install ffmpeg pulseaudio-utils   # Debian/Ubuntu
#   sudo dnf install ffmpeg pulseaudio-utils   # Fedora
#
# Optional config (env or ~/.config/pocket-linux.conf):
#   POCKET_MIC, POCKET_SYSTEM      source name overrides (see `sources`)
#   POCKET_FORMAT                  ogg (default) | wav | mp3
#   POCKET_OUT_DIR                 where recordings are kept (~/Pocket-recordings)
#   POCKET_POLL_MAX / POCKET_POLL_WAIT  how long to wait for processing

set -euo pipefail

API_BASE="${POCKET_API_BASE:-https://public.heypocketai.com/api/v1}"
CONF_FILE="${POCKET_CONF:-$HOME/.config/pocket-linux.conf}"
OUT_DIR="${POCKET_OUT_DIR:-$HOME/Pocket-recordings}"
FORMAT="${POCKET_FORMAT:-ogg}"
OPUS_BITRATE="${POCKET_OPUS_BITRATE:-96k}"
MIC_SOURCE="${POCKET_MIC:-}"
SYSTEM_SOURCE="${POCKET_SYSTEM:-}"
UPLOAD_TIMEOUT="${POCKET_UPLOAD_TIMEOUT:-600}"
POLL_WAIT="${POCKET_POLL_WAIT:-30}"
POLL_MAX="${POCKET_POLL_MAX:-0}"   # 0 = don't poll; e.g. 10 polls every 30s

[ -f "$CONF_FILE" ] && . "$CONF_FILE"

log() { printf '\033[1;34m[pocket]\033[0m %s\n' "$*"; }
err() { printf '\033[1;31m[pocket] ERROR:\033[0m %s\n' "$*" >&2; }
die() { err "$*"; exit 1; }

mime_for() {
  case "$1" in
    ogg) echo "audio/ogg" ;;
    wav) echo "audio/wav" ;;
    mp3) echo "audio/mpeg" ;;
    *)   echo "application/octet-stream" ;;
  esac
}

# ---------------------------------------------------------------- audio sources

pulse_sources() {
  pactl list sources short 2>/dev/null | awk -F'\t' '{print $2}'
}

# The .monitor source of the default sink carries everything playing on the
# machine (what you hear), including Google Meet/Zoom/Teams audio.
default_monitor() {
  local sink
  sink="$(pactl get-default-sink 2>/dev/null || true)"
  [ -z "$sink" ] && sink="$(pactl list sinks short 2>/dev/null | awk -F'\t' 'NR==1{print $2}')"
  [ -z "$sink" ] && return 1
  if pulse_sources | grep -Fxq "${sink}.monitor"; then
    echo "${sink}.monitor"
    return 0
  fi
  pulse_sources | grep '\.monitor$' | head -n1
}

default_mic() {
  local src
  src="$(pactl get-default-source 2>/dev/null || true)"
  if [ -n "$src" ] && ! echo "$src" | grep -q '\.monitor$'; then
    echo "$src"
    return 0
  fi
  pulse_sources | grep -v '\.monitor$' | head -n1
}

cmd_sources() {
  need pactl
  log "Sources reported by PulseAudio/PipeWire:"
  pulse_sources || die "could not list sources — is PulseAudio or pipewire-pulse running?"
  echo
  log "Auto-detected microphone:    $(default_mic 2>/dev/null || echo '<none found>')"
  log "Auto-detected system audio:  $(default_monitor 2>/dev/null || echo '<none — no .monitor source>')"
  echo
  log "Override with POCKET_MIC / POCKET_SYSTEM in $CONF_FILE if needed."
}

cmd_doctor() {
  log "Checking dependencies..."
  local missing=0
  local dep
  for dep in ffmpeg ffprobe curl parecord pactl; do
    if command -v "$dep" >/dev/null 2>&1; then
      log "  ok: $dep"
    else
      err "  missing: $dep"
      missing=1
    fi
  done
  if command -v pactl >/dev/null 2>&1 && pactl info >/dev/null 2>&1; then
    log "  ok: pulse/pipewire session reachable"
  else
    err "  no reachable PulseAudio/PipeWire session (pipewire-pulse or pulseaudio must be running)"
    missing=1
  fi
  if [ -n "${POCKET_API_KEY:-}" ]; then
    log "  ok: POCKET_API_KEY is set"
  else
    err "  POCKET_API_KEY not set — put 'POCKET_API_KEY=pk_...' in $CONF_FILE"
    missing=1
  fi
  if [ "$missing" -eq 0 ]; then
    log "All good. Next: $0 sources"
  else
    die "fix the issues above and re-run doctor"
  fi
}

# ---------------------------------------------------------------- recording

# start_recorder SOURCE OUTFILE -> echoes parecord PID
start_recorder() {
  parecord --file-format=wav --record-from="$1" "$2" >/dev/null 2>&1 &
  echo $!
}

stop_recorder() {
  local pid="$1"
  [ -n "$pid" ] || return 0
  kill -INT "$pid" 2>/dev/null || true
  local i
  for i in 1 2 3 4 5; do
    kill -0 "$pid" 2>/dev/null || return 0
    sleep 0.3
  done
  kill -KILL "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  return 0
}

# mix_and_encode MIC_WAV SYS_WAV_OR_EMPTY OUTPUT_FILE
mix_and_encode() {
  local mic="$1" sys="$2" out="$3"
  local codec_args
  case "$FORMAT" in
    ogg) codec_args=(-c:a libopus -b:a "$OPUS_BITRATE" -ar 48000 -ac 1) ;;
    wav) codec_args=(-c:a pcm_s16le) ;;
    mp3) codec_args=(-c:a libmp3lame -b:a 128k) ;;
    *)   die "unsupported POCKET_FORMAT: $FORMAT" ;;
  esac
  if [ -n "$sys" ]; then
    ffmpeg -y -hide_banner -loglevel error \
      -i "$mic" -i "$sys" \
      -filter_complex "[0:a][1:a]amix=inputs=2:duration=longest:normalize=0[m]" \
      -map "[m]" "${codec_args[@]}" "$out"
  else
    ffmpeg -y -hide_banner -loglevel error -i "$mic" "${codec_args[@]}" "$out"
  fi
}

audio_duration() {
  ffprobe -v error -show_entries format=duration -of default=nw=1:nk=1 "$1" 2>/dev/null | cut -d. -f1
}

cmd_record() {
  need parecord; need pactl

  local no_system=0
  local args=()
  local a
  for a in "$@"; do
    case "$a" in
      --no-system) no_system=1 ;;
      *) args+=("$a") ;;
    esac
  done
  local title
  if [ "${#args[@]}" -gt 0 ]; then
    title="${args[*]}"
  else
    title="Recording $(date '+%Y-%m-%d %H:%M')"
  fi

  local mic sys
  mic="${MIC_SOURCE:-$(default_mic)}" || die "no microphone source found (is your audio session running?)"
  sys=""
  if [ "$no_system" -eq 0 ]; then
    sys="${SYSTEM_SOURCE:-$(default_monitor 2>/dev/null || true)}"
    if [ -z "$sys" ]; then
      err "no .monitor source found — continuing with microphone only"
    fi
  fi

  mkdir -p "$OUT_DIR"
  local ts base mic_wav sys_wav out_file
  ts="$(date '+%Y%m%d-%H%M%S')"
  base="$OUT_DIR/$ts"
  mic_wav="$base-mic.wav"
  sys_wav="$base-system.wav"
  out_file="$base.$FORMAT"

  log "Recording STARTED"
  log "  microphone:    $mic"
  if [ -n "$sys" ]; then log "  system audio:  $sys"; else log "  system audio:  (disabled)"; fi
  log "  press Ctrl-C to stop, mix, and upload as: $title"

  local mic_pid sys_pid=""
  mic_pid="$(start_recorder "$mic" "$mic_wav")" || die "failed to start microphone recorder"
  if [ -n "$sys" ]; then
    sys_pid="$(start_recorder "$sys" "$sys_wav")" || { stop_recorder "$mic_pid"; die "failed to start system audio recorder"; }
  fi

  stop_all() {
    log "stopping recorders..."
    if [ -n "$sys_pid" ]; then stop_recorder "$sys_pid"; fi
    stop_recorder "$mic_pid"
  }
  trap stop_all INT TERM

  # Block until Ctrl-C arrives or parecord exits on its own.
  while kill -0 "$mic_pid" 2>/dev/null; do sleep 1; done

  if [ -n "$sys_pid" ]; then stop_recorder "$sys_pid"; fi
  wait "$mic_pid" 2>/dev/null || true
  trap - INT TERM

  if [ ! -s "$mic_wav" ]; then
    die "microphone recording is empty — check POCKET_MIC ($mic) via: $0 sources"
  fi

  log "mixing + encoding to $FORMAT..."
  if [ -n "$sys" ] && [ -s "$sys_wav" ]; then
    mix_and_encode "$mic_wav" "$sys_wav" "$out_file"
  else
    log "system track missing/empty — using microphone only"
    mix_and_encode "$mic_wav" "" "$out_file"
  fi
  rm -f "$mic_wav" "$sys_wav"

  local secs
  secs="$(audio_duration "$out_file")"
  log "done: $out_file (${secs:-?}s, $(du -h "$out_file" | cut -f1))"
  cmd_upload "$out_file" "$title"
}

# ---------------------------------------------------------------- API

api_call() {
  local method="$1" path="$2"
  shift 2
  [ -n "${POCKET_API_KEY:-}" ] || die "POCKET_API_KEY not set — put it in $CONF_FILE"
  curl -sS -X "$method" "$API_BASE$path" \
    -H "Authorization: Bearer $POCKET_API_KEY" \
    -H "Content-Type: application/json" \
    "$@"
}

# Extract a pre-signed upload URL from an unknown response shape.
find_upload_url() {
  printf '%s' "$1" | grep -oE '"(upload_?url|presigned_url|uploadUrl|url)"\s*:\s*"[^"]+"' \
    | head -n1 | sed -E 's/^[^:]*:[[:space:]]*"//; s/"$//'
}

find_recording_id() {
  printf '%s' "$1" | grep -oE '"(recording_?id|id)"\s*:\s*"[^"]+"' \
    | head -n1 | sed -E 's/^[^:]*:[[:space:]]*"//; s/"$//'
}

cmd_upload() {
  need curl
  local file="${1:?usage: upload FILE [TITLE]}"
  local title="${2:-$(basename "$file")}"
  [ -f "$file" ] || die "file not found: $file"
  [ -n "${POCKET_API_KEY:-}" ] || die "POCKET_API_KEY not set — put it in $CONF_FILE"

  local ext mime secs recording_at
  ext="$(echo "$file" | awk -F. '{print tolower($NF)}')"
  mime="$(mime_for "$ext")"
  secs="$(audio_duration "$file")"
  recording_at="$(date -u '+%Y-%m-%dT%H:%M:%SZ')"

  log "requesting upload URL for '$title' ($mime, ${secs:-?}s)..."
  local resp url rid http
  resp="$(api_call POST /public/recordings/upload-url \
    -d "$(printf '{"content_type":"%s","duration":%s,"file_name":"%s","recording_at":"%s","title":"%s"}' \
         "$mime" "${secs:-0}" "$(basename "$file")" "$recording_at" "$title")")" \
    || die "API request failed"

  if printf '%s' "$resp" | grep -q '"success":false'; then
    err "Pocket API rejected the request. Raw response:"
    printf '%s\n' "$resp" >&2
    die "check your API key (user key with recordings:write scope) and plan"
  fi

  url="$(find_upload_url "$resp")"
  if [ -z "$url" ]; then
    err "could not find an upload URL in the response:"
    printf '%s\n' "$resp" >&2
    die "the API response shape may differ from expected — please report this output"
  fi

  log "uploading $(du -h "$file" | cut -f1)..."
  http="$(curl -sS -o /dev/null -w '%{http_code}' --max-time "$UPLOAD_TIMEOUT" \
    -X PUT "$url" -H "Content-Type: $mime" --data-binary "@$file")"
  if [ "$http" != "200" ] && [ "$http" != "201" ]; then
    die "audio upload failed with HTTP $http"
  fi

  rid="$(find_recording_id "$resp")"
  if [ -n "$rid" ]; then log "recording id: $rid"; fi
  log "UPLOADED. Pocket is transcribing/summarizing — it will appear in your Pocket apps shortly."
  poll_status "$rid"
}

poll_status() {
  local rid="$1"
  if [ -z "$rid" ] || [ "$POLL_MAX" -le 0 ]; then return 0; fi
  local i resp
  for i in $(seq 1 "$POLL_MAX"); do
    sleep "$POLL_WAIT"
    resp="$(api_call GET "/public/recordings/$rid" 2>/dev/null || true)"
    if printf '%s' "$resp" | grep -qE '"(transcript|summary)"'; then
      log "recording $rid has been processed."
      return 0
    fi
    log "waiting for processing... ($i/$POLL_MAX)"
  done
  log "still processing — check the Pocket app or web later."
}

cmd_list() {
  local resp
  resp="$(api_call GET /public/recordings)"
  if command -v jq >/dev/null 2>&1; then
    printf '%s' "$resp" | jq -r '.data[]? | "\(.created_at // "")  \(.title // .name // "(untitled)")  \(.id // "")"' | head -n 30
  else
    printf '%s\n' "$resp"
  fi
}

# ---------------------------------------------------------------- main

need() { command -v "$1" >/dev/null 2>&1 || die "missing dependency: $1 (see header of $0)"; }

case "${1:-}" in
  doctor)  shift; cmd_doctor "$@" ;;
  sources) shift; cmd_sources "$@" ;;
  record)  shift; cmd_record "$@" ;;
  upload)  shift; cmd_upload "$@" ;;
  list)    shift; cmd_list "$@" ;;
  *)       sed -n '2,52p' "$0"; exit 1 ;;
esac
