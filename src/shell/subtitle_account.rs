//! The OpenSubtitles API key and account the app finds subtitles with,
//! both typed in Settings: the key and the password in the system's
//! credential store, the user name with the settings.

use crate::library::Profile;
use crate::opensubtitles::{self, Account};
use crate::secrets;

use super::preferences::Preferences;

/// The credential store entry for the password.
fn password_entry(profile: &Profile) -> String {
    format!("opensubtitles:{}", profile.device_id)
}

/// The credential store entry for the API key.
fn key_entry(profile: &Profile) -> String {
    format!("opensubtitles-key:{}", profile.device_id)
}

/// The API key saved in Settings, if one is.
pub(super) fn api_key(profile: &Profile) -> Option<String> {
    secrets::load(&key_entry(profile))
        .unwrap_or_else(|e| {
            eprintln!("[subtitles] reading the API key: {e:#}");
            None
        })
        .filter(|key| !key.trim().is_empty())
}

/// The signed-in user's name, if someone is.
pub(super) fn username(profile: &Profile) -> Option<String> {
    Preferences::of(&profile.db).opensubtitles_user()
}

/// The signed-in account, with the API key; None if no one is signed in.
pub(super) fn account(profile: &Profile) -> Option<Account> {
    let username = username(profile)?;
    let api_key = api_key(profile)?;
    let password = secrets::load(&password_entry(profile)).unwrap_or_else(|e| {
        eprintln!("[subtitles] reading the password: {e:#}");
        None
    })?;
    Some(Account {
        api_key,
        username,
        password,
    })
}

/// Keeps a key that OpenSubtitles took, and the account that signed in
/// with it, if any (forgetting an earlier one if not).
pub(super) fn save(
    profile: &Profile,
    api_key: &str,
    account: Option<&Account>,
) -> anyhow::Result<()> {
    secrets::save(&key_entry(profile), api_key.trim())?;
    match account {
        Some(account) => {
            secrets::save(&password_entry(profile), &account.password)?;
            Preferences::of(&profile.db).set_opensubtitles_user(Some(&account.username));
        }
        None => forget_account(profile),
    }
    Ok(())
}

/// "Remove": forgets the key and the account.
pub(super) fn forget(profile: &Profile) {
    forget_account(profile);
    if let Err(e) = secrets::delete(&key_entry(profile)) {
        eprintln!("[subtitles] forgetting the API key: {e:#}");
    }
}

fn forget_account(profile: &Profile) {
    if let Some(username) = username(profile) {
        opensubtitles::Client::forget(&username);
    }
    Preferences::of(&profile.db).set_opensubtitles_user(None);
    if let Err(e) = secrets::delete(&password_entry(profile)) {
        eprintln!("[subtitles] forgetting the password: {e:#}");
    }
}
