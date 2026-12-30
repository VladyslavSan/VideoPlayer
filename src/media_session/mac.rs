//! macOS: the Now Playing info center and remote commands (headphone
//! buttons, media keys, Control Center), through souvlaki.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::time::Duration;

use anyhow::{Result, anyhow};
use gpui::Window;
use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
    SeekDirection,
};

use super::{CommandSender, MediaCommand, NowPlaying};

const SKIP_SECONDS: f64 = 10.0;

struct Info {
    title: String,
    subtitle: Option<String>,
    cover_url: Option<String>,
}

pub struct Controls {
    controls: RefCell<MediaControls>,
    sender: CommandSender,
    attached: Cell<bool>,
    info: RefCell<Option<Info>>,
    /// Duration last sent with the metadata; it's only known after loading.
    duration: Cell<f64>,
}

fn command(event: MediaControlEvent) -> Option<MediaCommand> {
    let seek = |direction: SeekDirection, seconds: f64| match direction {
        SeekDirection::Forward => MediaCommand::SeekBy(seconds),
        SeekDirection::Backward => MediaCommand::SeekBy(-seconds),
    };
    Some(match event {
        MediaControlEvent::Play => MediaCommand::Play,
        MediaControlEvent::Pause => MediaCommand::Pause,
        MediaControlEvent::Toggle => MediaCommand::Toggle,
        MediaControlEvent::Next => MediaCommand::Next,
        MediaControlEvent::Previous => MediaCommand::Previous,
        MediaControlEvent::Seek(direction) => seek(direction, SKIP_SECONDS),
        MediaControlEvent::SeekBy(direction, by) => seek(direction, by.as_secs_f64()),
        MediaControlEvent::SetPosition(MediaPosition(at)) => MediaCommand::SeekTo(at.as_secs_f64()),
        _ => return None,
    })
}

impl Controls {
    pub fn new(_window: &Window, sender: CommandSender) -> Result<Self> {
        let controls = MediaControls::new(PlatformConfig {
            display_name: "Video Player",
            dbus_name: "video_player",
            hwnd: None,
        })
        .map_err(|e| anyhow!("{e}"))?;
        Ok(Self {
            controls: RefCell::new(controls),
            sender,
            attached: Cell::new(false),
            info: RefCell::new(None),
            duration: Cell::new(0.0),
        })
    }

    fn send_metadata(&self) -> Result<()> {
        let info = self.info.borrow();
        let Some(info) = info.as_ref() else {
            return Ok(());
        };
        let duration = self.duration.get();
        self.controls
            .borrow_mut()
            .set_metadata(MediaMetadata {
                title: Some(&info.title),
                artist: info.subtitle.as_deref(),
                cover_url: info.cover_url.as_deref(),
                duration: (duration > 0.0).then(|| safe_duration(duration)).flatten(),
                ..Default::default()
            })
            .map_err(|e| anyhow!("{e}"))
    }

    pub fn show(&self, now: NowPlaying) -> Result<()> {
        if !self.attached.get() {
            let sender = self.sender.clone();
            self.controls
                .borrow_mut()
                .attach(move |event| {
                    if let Some(command) = command(event) {
                        let _ = sender.send(command);
                    }
                })
                .map_err(|e| anyhow!("{e}"))?;
            self.attached.set(true);
        }
        *self.info.borrow_mut() = Some(Info {
            title: now.title.to_string(),
            subtitle: now.subtitle.map(str::to_string),
            cover_url: now.thumb.filter(|p| p.is_file()).map(file_url),
        });
        self.duration.set(0.0);
        self.send_metadata()
    }

    /// souvlaki can't turn single commands off; the session drops them.
    pub fn set_skip(&self, _previous: bool, _next: bool) -> Result<()> {
        Ok(())
    }

    pub fn update(&self, playing: bool, position: f64, duration: f64) -> Result<()> {
        if (duration - self.duration.get()).abs() > 0.5 {
            self.duration.set(duration);
            self.send_metadata()?;
        }
        let progress = safe_duration(position).map(MediaPosition);
        self.controls
            .borrow_mut()
            .set_playback(if playing {
                MediaPlayback::Playing { progress }
            } else {
                MediaPlayback::Paused { progress }
            })
            .map_err(|e| anyhow!("{e}"))
    }

    pub fn hide(&self) -> Result<()> {
        *self.info.borrow_mut() = None;
        let mut controls = self.controls.borrow_mut();
        controls
            .set_playback(MediaPlayback::Stopped)
            .map_err(|e| anyhow!("{e}"))?;
        if self.attached.replace(false) {
            controls.detach().map_err(|e| anyhow!("{e}"))?;
        }
        Ok(())
    }
}

fn safe_duration(seconds: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(seconds).ok()
}

/// Percent-encodes a local path into a `file://` URL so spaces (such as
/// `Application Support`) and reserved characters parse cleanly in `NSURL`.
fn file_url(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut out = String::with_capacity(raw.len() + 16);
    out.push_str("file://");
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_url_escapes_spaces_and_reserved_bytes() {
        assert_eq!(
            file_url(Path::new(
                "/Users/me/Library/Application Support/VideoPlayer/thumbs/a#1 50%.jpg"
            )),
            "file:///Users/me/Library/Application%20Support/VideoPlayer/thumbs/a%231%2050%25.jpg"
        );
    }

    #[test]
    fn safe_duration_rejects_non_finite_and_negative_values() {
        assert_eq!(safe_duration(f64::NAN), None);
        assert_eq!(safe_duration(f64::INFINITY), None);
        assert_eq!(safe_duration(-1.0), None);
        assert_eq!(safe_duration(1e300), None);
        assert_eq!(safe_duration(42.5), Some(Duration::from_secs_f64(42.5)));
    }
}
