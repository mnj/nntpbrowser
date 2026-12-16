//! In-app playback of a video held in memory. ffmpeg reads the bytes from a
//! pipe and writes fixed-size RGBA frames to another; a windowless ffplay
//! plays the sound from the same bytes. No temporary files, no network
//! protocols. A truncated video simply ends early.

use super::video::ffmpeg_command;
use super::ThumbError;
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Frames per second requested from ffmpeg.
pub const STREAM_FPS: u32 = 15;
const MAX_EDGE: u32 = 640;

pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// A running decoder. Dropping it stops playback and reaps the process.
pub struct VideoStream {
    frames: Receiver<Vec<u8>>,
    child: Child,
    audio: Option<Child>,
    ended: Arc<AtomicBool>,
    width: u32,
    height: u32,
}

impl VideoStream {
    /// Decode `bytes` at real-time pace into letterboxed `width`×`height`
    /// frames. Fails when ffmpeg is not installed. With `sound`, the audio
    /// track plays through ffplay when that helper exists; otherwise, or
    /// when the video has no audio, playback is silent.
    pub fn start(
        bytes: Arc<[u8]>,
        width: u32,
        height: u32,
        sound: bool,
    ) -> Result<Self, ThumbError> {
        // yuv-friendly even dimensions within a small, bounded frame.
        let width = width.clamp(64, MAX_EDGE) & !1;
        let height = height.clamp(64, MAX_EDGE) & !1;
        if bytes.is_empty() || bytes.len() > 64 * 1024 * 1024 {
            return Err(ThumbError::Video(
                "video exceeds RAM playback limits".into(),
            ));
        }
        let mut child = ffmpeg_command()
            .args([
                "-nostdin",
                "-hide_banner",
                "-loglevel",
                "error",
                "-max_alloc",
                "67108864",
                "-protocol_whitelist",
                "pipe",
                "-i",
                "pipe:0",
                "-map",
                "0:v:0",
                "-an",
                "-sn",
                "-dn",
                "-vf",
            ])
            .arg(format!(
                "fps={STREAM_FPS},scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2:black"
            ))
            .args([
                "-threads", "2", "-f", "rawvideo", "-pix_fmt", "rgba", "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    ThumbError::Video("ffmpeg is not installed".into())
                } else {
                    ThumbError::Io(error)
                }
            })?;
        let mut stdin = child.stdin.take().expect("piped ffmpeg stdin");
        let mut stdout = child.stdout.take().expect("piped ffmpeg stdout");
        let audio = sound.then(|| play_audio(bytes.clone())).flatten();
        // A closed pipe after Stop is the normal end of both workers.
        std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
        let (sender, frames) = sync_channel(2);
        let ended = Arc::new(AtomicBool::new(false));
        let finished = ended.clone();
        let frame_bytes = width as usize * height as usize * 4;
        std::thread::spawn(move || {
            // Frames are released on a fixed clock that starts with the first
            // one, keeping pace with the separately decoded sound. The pipe
            // holds ffmpeg back, so at most a few frames wait in memory.
            let mut clock: Option<Instant> = None;
            let mut index = 0u32;
            loop {
                let mut frame = vec![0; frame_bytes];
                if stdout.read_exact(&mut frame).is_err() {
                    break;
                }
                let start = *clock.get_or_insert_with(Instant::now);
                let due = start + Duration::from_secs_f64(f64::from(index) / f64::from(STREAM_FPS));
                index = index.saturating_add(1);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                match sender.try_send(frame) {
                    // A late viewer skips this frame instead of slowing the clock.
                    Ok(()) | Err(std::sync::mpsc::TrySendError::Full(_)) => {}
                    Err(std::sync::mpsc::TrySendError::Disconnected(_)) => break,
                }
            }
            finished.store(true, Ordering::Release);
        });
        Ok(Self {
            frames,
            child,
            audio,
            ended,
            width,
            height,
        })
    }

    /// The newest decoded frame since the last call, if any.
    pub fn latest(&self) -> Option<VideoFrame> {
        self.frames.try_iter().last().map(|rgba| VideoFrame {
            width: self.width,
            height: self.height,
            rgba,
        })
    }

    /// True once every frame has been produced and taken.
    pub fn finished(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }
}

impl Drop for VideoStream {
    fn drop(&mut self) {
        for child in std::iter::once(&mut self.child).chain(self.audio.as_mut()) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Play only the audio track, without a window, from a pipe. `None` when
/// ffplay is not installed; a video without sound makes it exit at once.
fn play_audio(bytes: Arc<[u8]>) -> Option<Child> {
    #[allow(unused_mut)]
    let mut command = Command::new("ffplay");
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .args([
            "-nodisp",
            "-autoexit",
            "-vn",
            "-sn",
            "-nostats",
            "-hide_banner",
            "-loglevel",
            "quiet",
            "-protocol_whitelist",
            "pipe",
            "-i",
            "pipe:0",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take().expect("piped ffplay stdin");
    std::thread::spawn(move || {
        let _ = stdin.write_all(&bytes);
    });
    Some(child)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn ffmpeg_available() -> bool {
        std::process::Command::new("ffmpeg")
            .arg("-version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn sample_video() -> Option<Vec<u8>> {
        // A one-second Matroska test pattern, produced through a pipe.
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=96x64:rate=10:duration=1",
                "-c:v",
                "mjpeg",
                "-f",
                "matroska",
                "pipe:1",
            ])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        (output.status.success() && !output.stdout.is_empty()).then_some(output.stdout)
    }

    #[test]
    fn stream_decodes_whole_and_truncated_video_from_memory_and_stops_on_drop() {
        if !ffmpeg_available() {
            return; // Optional helper: playback is unavailable without it.
        }
        let Some(video) = sample_video() else {
            return;
        };
        for bytes in [video.clone(), video[..video.len() * 2 / 3].to_vec()] {
            let stream = VideoStream::start(Arc::from(bytes), 96, 64, false).unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut frames = 0;
            while !(stream.finished() && frames > 0) {
                if let Some(frame) = stream.latest() {
                    assert_eq!((frame.width, frame.height), (96, 64));
                    assert_eq!(frame.rgba.len(), 96 * 64 * 4);
                    frames += 1;
                }
                assert!(Instant::now() < deadline, "no frames were decoded");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        // Dropping a stream that is still running must not hang.
        // The fixture has no audio track, so requesting sound stays inaudible
        // while still starting and reaping the audio helper.
        let stream = VideoStream::start(Arc::from(video), 96, 64, true).unwrap();
        drop(stream);
        assert!(VideoStream::start(Arc::from(Vec::new()), 96, 64, false).is_err());
    }
}
