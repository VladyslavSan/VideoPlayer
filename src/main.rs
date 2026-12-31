// Release builds are GUI apps: no console window opens next to the player.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod arr;
#[cfg(test)]
#[path = "../build/layout.rs"]
mod build_layout;
mod introdb;
mod jellyfin;
mod library;
mod media_session;
mod motion;
mod net;
mod notify;
mod opensubtitles;
mod player;
mod secrets;
mod shell;
#[cfg(test)]
mod test_clip;
mod test_window;
mod ui;
mod video;

use gpui::{
    App, Application, KeyBinding, Menu, MenuItem, TitlebarOptions, WindowOptions, actions,
    prelude::*,
};
use library::Paths;
use shell::Shell;

actions!(video_player, [Quit]);

fn main() {
    // Optional path or URL to play immediately, bypassing the library.
    let source = std::env::args().nth(1);
    let paths = Paths::resolve().expect("couldn't locate the app data directory");
    #[cfg(not(debug_assertions))]
    log_to_file(&paths.log);

    Application::new()
        .with_assets(ui::icons::Assets)
        .run(move |cx: &mut App| {
            ui::text_input::bind_keys(cx);
            gpui::set_smooth_wheel_scrolling(motion::enabled());
            gpui::set_wheel_glide_time(motion::WHEEL.time());
            // macOS apps need their own menu, Cmd+Q, and quitting when the
            // window closes; Windows does the equivalent by itself.
            if cfg!(target_os = "macos") {
                cx.on_action(|_: &Quit, cx| cx.quit());
                cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
                cx.set_menus(vec![Menu {
                    name: "Video Player".into(),
                    items: vec![MenuItem::action("Quit Video Player", Quit)],
                }]);
                cx.on_window_closed(|cx| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                })
                .detach();
            }
            let place = shell::WindowPlace::open(&paths);
            let testing = test_window::enabled();
            let options = WindowOptions {
                window_bounds: Some(place.bounds(cx)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Video Player".into()),
                    // The app's own bars stand in for the title bar.
                    appears_transparent: ui::window_controls::NO_TITLE_BAR,
                    // The Mac's own buttons stay where it puts them: they
                    // fade in the player, and AppKit lays them out again.
                    ..Default::default()
                }),
                // A test window is shown by `test_window::show` instead.
                focus: !testing,
                show: !testing,
                ..Default::default()
            };
            let handle = cx
                .open_window(options, |window, cx| {
                    cx.new(|cx| {
                        Shell::new(paths.clone(), source.clone(), place, window, cx)
                            .expect("failed to open the library")
                    })
                })
                .expect("failed to open the window");
            if testing {
                // Outside any update of the app, so that GPUI takes in the
                // size the window is given.
                if let Ok(Some(hwnd)) =
                    handle.update(cx, |_, window, _| test_window::handle(window))
                {
                    cx.spawn(async move |_| test_window::show(hwnd)).detach();
                }
            } else {
                cx.activate(true);
            }
        });
}

/// Release builds have no console (and a macOS app's output goes nowhere),
/// so stderr (diagnostics and panic messages) goes to a log file instead.
/// The previous run's log is kept beside it.
#[cfg(not(debug_assertions))]
fn log_to_file(path: &std::path::Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::rename(path, path.with_extension("previous.log"));
    if let Ok(file) = std::fs::File::create(path) {
        redirect_stderr(file);
    }
}

#[cfg(all(not(debug_assertions), windows))]
fn redirect_stderr(file: std::fs::File) {
    use std::os::windows::io::IntoRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Console::{STD_ERROR_HANDLE, SetStdHandle};

    // Rust looks the handle up on every write, so this redirects eprintln!.
    let handle = HANDLE(file.into_raw_handle());
    unsafe {
        let _ = SetStdHandle(STD_ERROR_HANDLE, handle);
    }
}

#[cfg(all(not(debug_assertions), unix))]
fn redirect_stderr(file: std::fs::File) {
    use std::os::fd::AsRawFd;

    unsafe extern "C" {
        fn dup2(from: i32, to: i32) -> i32;
    }
    let fd = file.as_raw_fd();
    if fd == 2 {
        std::mem::forget(file);
        return;
    }
    // Descriptor 2 now refers to the file; it stays open after `file` closes.
    unsafe {
        dup2(fd, 2);
    }
}
