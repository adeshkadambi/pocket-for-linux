//! Local capture pipeline helpers: encode/mix recordings with ffmpeg, the
//! same steps as pocket-linux.sh but callable from the desktop app.

use crate::{Error, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

fn run(cmd: &mut Command) -> Result<()> {
    let out = cmd.output().map_err(Error::Io)?;
    if out.status.success() {
        Ok(())
    } else {
        Err(Error::Malformed(format!(
            "{} {:?} failed: {}",
            cmd.get_program().to_string_lossy(),
            cmd.get_args().collect::<Vec<_>>(),
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// Duration of an audio file in seconds, via ffprobe.
pub fn duration(path: &Path) -> Result<f64> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
        .arg(path)
        .output()
        .map_err(Error::Io)?;
    let s = String::from_utf8_lossy(&out.stdout);
    s.trim().parse::<f64>().map_err(|_| {
        Error::Malformed(format!("could not read duration of {}", path.display()))
    })
}

/// Mix mic + system WAV tracks into a mono Opus/OGG file (Pocket's native
/// format). Pass `None` to encode the mic track alone.
pub fn mix_to_ogg(mic_wav: &Path, sys_wav: Option<&Path>, out: &Path) -> Result<()> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"])
        .arg("-i").arg(mic_wav);
    if let Some(sys) = sys_wav {
        cmd.arg("-i").arg(sys).args([
            "-filter_complex",
            "[0:a][1:a]amix=inputs=2:duration=longest:normalize=0[m]",
            "-map",
            "[m]",
        ]);
    }
    cmd.args(["-c:a", "libopus", "-b:a", "96k", "-ar", "48000", "-ac", "1"]).arg(out);
    run(&mut cmd)
}

/// Detect usable audio sources via pactl: (mic, system monitor).
/// Returns Err with a human-readable message when no session exists.
pub fn detect_sources() -> Result<(String, Option<String>)> {
    let sink_out = Command::new("pactl")
        .arg("get-default-sink")
        .output()
        .map_err(|_| Error::Malformed("pactl not found — install pulseaudio-utils".into()))?;
    let sink = String::from_utf8_lossy(&sink_out.stdout).trim().to_string();
    if !sink_out.status.success() || sink.is_empty() {
        return Err(Error::Malformed(
            "no PulseAudio/PipeWire session found (pactl get-default-sink failed)".into(),
        ));
    }
    let monitor = if sink.ends_with(".monitor") {
        sink.clone()
    } else {
        format!("{sink}.monitor")
    };
    let mic_out = Command::new("pactl")
        .arg("get-default-source")
        .output()
        .map_err(Error::Io)?;
    let mic_raw = String::from_utf8_lossy(&mic_out.stdout).trim().to_string();
    let mic = if mic_raw.ends_with(".monitor") || mic_raw.is_empty() {
        // Fall back to the first non-monitor source.
        let list = Command::new("pactl")
            .args(["list", "sources", "short"])
            .output()
            .map_err(Error::Io)?;
        String::from_utf8_lossy(&list.stdout)
            .lines()
            .filter_map(|l| l.split('\t').nth(1))
            .find(|s| !s.ends_with(".monitor"))
            .unwrap_or(&mic_raw)
            .to_string()
    } else {
        mic_raw
    };
    if mic.is_empty() {
        return Err(Error::Malformed("no microphone source found".into()));
    }
    Ok((mic, Some(monitor)))
}

pub fn temp_wav(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.wav"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn have_ffmpeg() -> bool {
        Command::new("ffmpeg").arg("-version").output().is_ok()
    }

    #[test]
    fn mix_two_sine_tracks() {
        if !have_ffmpeg() {
            eprintln!("skipping: ffmpeg not installed");
            return;
        }
        let dir = std::env::temp_dir().join(format!("pocket-audio-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mic = dir.join("mic.wav");
        let sys = dir.join("sys.wav");
        let out = dir.join("out.ogg");
        for (f, freq) in [(&mic, 440.0), (&sys, 220.0)] {
            let st = freq.to_string();
            run(Command::new("ffmpeg").args(["-y", "-hide_banner", "-loglevel", "error"])
                .arg("-f").arg("lavfi").arg("-i").arg(format!("sine=frequency={st}:duration=2"))
                .arg("-ac").arg("2").arg("-ar").arg("48000").arg(f)).unwrap();
        }
        mix_to_ogg(&mic, Some(&sys), &out).unwrap();
        let d = duration(&out).unwrap();
        assert!((d - 2.0).abs() < 0.5, "expected ~2s, got {d}");
        assert!(std::fs::metadata(&out).unwrap().len() > 1000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mix_mic_only() {
        if !have_ffmpeg() {
            eprintln!("skipping: ffmpeg not installed");
            return;
        }
        let dir = std::env::temp_dir().join(format!("pocket-audio-test2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mic = dir.join("mic.wav");
        let out = dir.join("out.ogg");
        run(Command::new("ffmpeg").args(["-y", "-hide_banner", "-loglevel", "error"])
            .arg("-f").arg("lavfi").arg("-i").arg("sine=frequency=440:duration=1")
            .arg("-ac").arg("2").arg("-ar").arg("48000").arg(&mic)).unwrap();
        mix_to_ogg(&mic, None, &out).unwrap();
        assert!(std::fs::metadata(&out).unwrap().len() > 500);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
