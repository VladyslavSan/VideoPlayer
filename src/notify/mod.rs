//! The system's notifications: a note that pops up over other apps, and
//! stays in the notification centre. Windows only for now; elsewhere a
//! notice is only logged, and the app's own pages say the same.

#[cfg(windows)]
mod win;

/// What a notification says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
}

/// Shows a notification; `clicked` runs (on another thread) when it's
/// clicked while the app runs.
pub fn show(notice: &Notice, clicked: impl Fn() + Send + Sync + 'static) {
    eprintln!("[notify] {}: {}", notice.title, notice.body);
    #[cfg(windows)]
    if let Err(e) = win::show(notice, clicked) {
        eprintln!("[notify] couldn't show it: {e:#}");
    }
    #[cfg(not(windows))]
    drop(clicked);
}
