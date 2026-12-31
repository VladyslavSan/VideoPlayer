//! Windows toasts. An app without a package names itself by an app id
//! registered under HKCU\Software\Classes\AppUserModelId, with the name
//! and picture its toasts show.

use std::sync::{Mutex, OnceLock};

use anyhow::{Context as _, Result};
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegSetValueExW,
};
use windows::core::{HSTRING, IInspectable, PCWSTR, Ref};

use super::Notice;

/// Toasts shown lately, kept so a click on one still reaches the app.
const KEPT: usize = 20;

/// The app id toasts go by, and the name they show; test runs have their own.
fn app() -> (&'static str, &'static str) {
    if crate::test_window::enabled() {
        ("VideoPlayer.Test", "Video Player (test)")
    } else {
        ("VideoPlayer.VideoPlayer", "Video Player")
    }
}

pub(super) fn show(notice: &Notice, clicked: impl Fn() + Send + Sync + 'static) -> Result<()> {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    static SHOWN: Mutex<Vec<ToastNotification>> = Mutex::new(Vec::new());
    let (id, name) = app();
    if REGISTERED.get().is_none() {
        register(id, name).context("registering the app's notifications")?;
        let _ = REGISTERED.set(());
    }
    let xml = XmlDocument::new()?;
    xml.LoadXml(&HSTRING::from(toast_xml(notice)))?;
    let toast = ToastNotification::CreateToastNotification(&xml)?;
    toast.Activated(&TypedEventHandler::new(
        move |_: Ref<'_, ToastNotification>, _: Ref<'_, IInspectable>| {
            clicked();
            Ok(())
        },
    ))?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(id))?.Show(&toast)?;
    let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
    shown.push(toast);
    if shown.len() > KEPT {
        shown.remove(0);
    }
    Ok(())
}

/// The toast: its title, then its text.
fn toast_xml(notice: &Notice) -> String {
    format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text>\
         </binding></visual></toast>",
        escape(&notice.title),
        escape(&notice.body)
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Registers the app id with its name and the app's picture.
fn register(id: &str, name: &str) -> Result<()> {
    let icon = crate::library::Paths::resolve()
        .map(|paths| paths.db.with_file_name("notice.png"))
        .unwrap_or_else(|_| std::env::temp_dir().join("video-player-notice.png"));
    if let Some(dir) = icon.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&icon, include_bytes!("../../assets/app.png"))?;
    let key_path = HSTRING::from(format!(r"Software\Classes\AppUserModelId\{id}"));
    let mut key = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_path.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
        .ok()?;
    }
    let values = [
        ("DisplayName", name.to_string()),
        ("IconUri", icon.display().to_string()),
    ];
    let result = values.iter().try_for_each(|(value, text)| {
        let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let bytes: Vec<u8> = wide.iter().flat_map(|c| c.to_le_bytes()).collect();
        let value = HSTRING::from(*value);
        unsafe { RegSetValueExW(key, PCWSTR(value.as_ptr()), None, REG_SZ, Some(&bytes)).ok() }
    });
    unsafe {
        let _ = RegCloseKey(key);
    }
    Ok(result?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toast_s_text_is_escaped() {
        let notice = Notice {
            title: "Tom & Jerry".into(),
            body: "<season 2> is \"out\"".into(),
        };
        let xml = toast_xml(&notice);
        assert!(xml.contains("<text>Tom &amp; Jerry</text>"));
        assert!(xml.contains("<text>&lt;season 2&gt; is &quot;out&quot;</text>"));
    }
}
