//! Human-readable names for audio and subtitle tracks, and picking tracks
//! by remembered language and title.

use crate::library::{ChosenTrack, SubtitlePref};
use crate::video::{Track, TrackKind};

/// Whether two language codes mean the same language: files mix ISO 639-1
/// and 639-2 (`en`, `eng`), and 639-2 has two forms for some (`ger`, `deu`).
pub fn same_language(a: &str, b: &str) -> bool {
    match (language_name(a), language_name(b)) {
        (Some(x), Some(y)) => x == y,
        _ => a.eq_ignore_ascii_case(b),
    }
}

/// The audio track most like a remembered one: its language, then its
/// title (an untitled one if it had none).
pub fn pick_audio(tracks: &[Track], wanted: &ChosenTrack) -> Option<i64> {
    pick(tracks, TrackKind::Audio, wanted)
}

/// The subtitle track most like a remembered one, full rather than
/// forced-only when both match.
pub fn pick_subtitle(tracks: &[Track], wanted: &ChosenTrack) -> Option<i64> {
    pick(tracks, TrackKind::Subtitle, wanted)
}

/// The track of `kind` in the remembered one's language, with its title
/// if one has it: otherwise the first, full rather than forced-only.
fn pick(tracks: &[Track], kind: TrackKind, wanted: &ChosenTrack) -> Option<i64> {
    let lang = known_language(wanted.lang.as_deref());
    let title = wanted.title.as_deref().map(str::trim);
    let same_title = |track: &Track| match (own_title(track), title) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (a, b) => a.is_none() && b.is_none(),
    };
    tracks
        .iter()
        .filter(|t| t.kind == kind)
        .filter(|t| match (known_language(t.lang.as_deref()), lang) {
            (Some(a), Some(b)) => same_language(a, b),
            (a, b) => a.is_none() && b.is_none(),
        })
        .min_by_key(|t| (!same_title(t), t.forced))
        .map(|t| t.id)
}

/// A track as remembered, to find it in the next episode.
pub fn remembered(track: &Track) -> ChosenTrack {
    ChosenTrack {
        lang: known_language(track.lang.as_deref()).map(str::to_string),
        title: own_title(track).map(str::to_string),
    }
}

/// A language code that says something: not "und" (undetermined).
fn known_language(code: Option<&str>) -> Option<&str> {
    code.filter(|c| !c.is_empty() && !c.eq_ignore_ascii_case("und"))
}

/// A track's title, unless it only repeats its language ("English",
/// "eng") or is an external file's name ("Stream.srt").
fn own_title(track: &Track) -> Option<&str> {
    let language = track.lang.as_deref().and_then(language_name);
    track.title.as_deref().map(str::trim).filter(|t| {
        !t.is_empty()
            && !language.is_some_and(|l| l.eq_ignore_ascii_case(t))
            && !track
                .lang
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case(t))
            && !is_subtitle_file_name(t)
    })
}

/// The audio track to switch to for a remembered one: None when the file
/// lacks its language, or it's the one playing already.
pub fn audio_to_select(tracks: &[Track], wanted: Option<&ChosenTrack>) -> Option<i64> {
    let id = pick_audio(tracks, wanted?)?;
    let playing = tracks.iter().any(|t| t.id == id && t.selected);
    (!playing).then_some(id)
}

/// What to do about subtitles for a remembered choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitlePlan {
    /// Nothing is remembered: leave them as the file has them.
    Leave,
    Off,
    Select(i64),
    /// The track isn't there yet; it may still arrive as a subtitle file.
    Wait,
}

pub fn subtitle_plan(tracks: &[Track], wanted: Option<&SubtitlePref>) -> SubtitlePlan {
    match wanted {
        None => SubtitlePlan::Leave,
        Some(SubtitlePref::Off) => SubtitlePlan::Off,
        Some(SubtitlePref::Track(track)) => {
            pick_subtitle(tracks, track).map_or(SubtitlePlan::Wait, SubtitlePlan::Select)
        }
    }
}

/// A pick among the tracks of one kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Track(i64),
    /// No subtitles.
    Off,
}

/// The choice after the selected one of `kind`, going round; subtitles
/// include "off". None when there's nothing to choose from.
pub fn next_choice(tracks: &[Track], kind: TrackKind) -> Option<Choice> {
    let of_kind = || tracks.iter().filter(|t| t.kind == kind);
    let mut choices: Vec<Choice> = of_kind().map(|t| Choice::Track(t.id)).collect();
    if choices.is_empty() {
        return None;
    }
    if kind == TrackKind::Subtitle {
        choices.push(Choice::Off);
    }
    let current = of_kind()
        .find(|t| t.selected)
        .map_or(Choice::Off, |t| Choice::Track(t.id));
    let next = choices
        .iter()
        .position(|choice| *choice == current)
        .map_or(0, |i| (i + 1) % choices.len());
    choices.get(next).copied()
}

/// What `choice` among the tracks of `kind` is called in a note.
pub fn choice_name(tracks: &[Track], kind: TrackKind, choice: Choice) -> String {
    let Choice::Track(id) = choice else {
        return "Off".into();
    };
    tracks
        .iter()
        .filter(|t| t.kind == kind)
        .enumerate()
        .find(|(_, t)| t.id == id)
        .map_or_else(|| "Off".into(), |(i, track)| label(track, i + 1).primary)
}

/// Two lines for a track menu row: `English` / `SDH · SRT · External`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackLabel {
    pub primary: String,
    pub secondary: String,
}

/// `number` is the track's 1-based position among tracks of its kind.
pub fn label(track: &Track, number: usize) -> TrackLabel {
    let language = track.lang.as_deref().and_then(language_name);
    let title = own_title(track);
    let primary = match (language, title) {
        (Some(language), _) => language.to_string(),
        (None, Some(title)) => title.to_string(),
        (None, None) => match track.lang.as_deref() {
            Some(code) if code != "und" => code.to_uppercase(),
            _ => format!("Track {number}"),
        },
    };

    let mut details: Vec<String> = Vec::new();
    if language.is_some()
        && let Some(title) = title
    {
        details.push(title.to_string());
    }
    if let Some(codec) = &track.codec {
        details.push(codec_name(codec));
    }
    if track.kind == TrackKind::Audio
        && let Some(channels) = track.channels
    {
        details.push(channels_name(channels));
    }
    if track.forced {
        details.push("Forced".into());
    }
    if track.external {
        details.push("External".into());
    }
    TrackLabel {
        primary,
        secondary: details.join(" · "),
    }
}

fn is_subtitle_file_name(title: &str) -> bool {
    title.rsplit_once('.').is_some_and(|(_, ext)| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "srt" | "ass" | "ssa" | "vtt" | "sub" | "sup" | "idx"
        )
    })
}

pub fn codec_name(codec: &str) -> String {
    match codec {
        "subrip" | "srt" => "SRT",
        "ass" | "ssa" => "ASS",
        "webvtt" => "WebVTT",
        "mov_text" => "MP4 text",
        "hdmv_pgs_subtitle" => "PGS",
        "dvd_subtitle" => "VobSub",
        "dvb_subtitle" => "DVB",
        "ac3" => "Dolby Digital",
        "eac3" => "Dolby Digital+",
        "truehd" => "TrueHD",
        "dts" => "DTS",
        "aac" => "AAC",
        "mp3" => "MP3",
        "flac" => "FLAC",
        "opus" => "Opus",
        "vorbis" => "Vorbis",
        other if other.starts_with("pcm") => "PCM",
        other => return other.to_uppercase(),
    }
    .to_string()
}

pub fn channels_name(channels: i64) -> String {
    match channels {
        1 => "Mono".into(),
        2 => "Stereo".into(),
        6 => "5.1".into(),
        8 => "7.1".into(),
        n => format!("{n} ch"),
    }
}

/// English name for an ISO 639-1 or 639-2 code (both forms appear in files).
pub fn language_name(code: &str) -> Option<&'static str> {
    let code = code.to_ascii_lowercase();
    Some(match code.as_str() {
        "en" | "eng" => "English",
        "uk" | "ukr" => "Ukrainian",
        "ru" | "rus" => "Russian",
        "de" | "ger" | "deu" => "German",
        "fr" | "fre" | "fra" => "French",
        "es" | "spa" => "Spanish",
        "it" | "ita" => "Italian",
        "pt" | "por" => "Portuguese",
        "pl" | "pol" => "Polish",
        "cs" | "cze" | "ces" => "Czech",
        "sk" | "slo" | "slk" => "Slovak",
        "nl" | "dut" | "nld" => "Dutch",
        "sv" | "swe" => "Swedish",
        "no" | "nor" | "nb" | "nob" => "Norwegian",
        "da" | "dan" => "Danish",
        "fi" | "fin" => "Finnish",
        "hu" | "hun" => "Hungarian",
        "ro" | "rum" | "ron" => "Romanian",
        "bg" | "bul" => "Bulgarian",
        "el" | "gre" | "ell" => "Greek",
        "tr" | "tur" => "Turkish",
        "he" | "heb" => "Hebrew",
        "ar" | "ara" => "Arabic",
        "hi" | "hin" => "Hindi",
        "ja" | "jpn" => "Japanese",
        "ko" | "kor" => "Korean",
        "zh" | "chi" | "zho" => "Chinese",
        "th" | "tha" => "Thai",
        "vi" | "vie" => "Vietnamese",
        "id" | "ind" => "Indonesian",
        "hr" | "hrv" => "Croatian",
        "sr" | "srp" => "Serbian",
        "lt" | "lit" => "Lithuanian",
        "lv" | "lav" => "Latvian",
        "et" | "est" => "Estonian",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(kind: TrackKind) -> Track {
        Track {
            kind,
            id: 1,
            title: None,
            lang: None,
            codec: None,
            channels: None,
            selected: false,
            external: false,
            forced: false,
        }
    }

    fn with(kind: TrackKind, id: i64, lang: &str, forced: bool) -> Track {
        Track {
            id,
            lang: Some(lang.into()),
            forced,
            ..track(kind)
        }
    }

    #[test]
    fn languages_match_across_code_styles() {
        assert!(same_language("en", "eng"));
        assert!(same_language("ger", "deu"));
        assert!(same_language("UKR", "uk"));
        assert!(!same_language("en", "uk"));
        assert!(same_language("tlh", "TLH"));
    }

    #[test]
    fn picks_tracks_by_language() {
        let tracks = vec![
            with(TrackKind::Audio, 1, "eng", false),
            with(TrackKind::Audio, 2, "ukr", false),
            with(TrackKind::Subtitle, 3, "uk", true),
            with(TrackKind::Subtitle, 4, "ukr", false),
            with(TrackKind::Subtitle, 5, "eng", false),
        ];
        let language = ChosenTrack::language;
        assert_eq!(pick_audio(&tracks, &language("uk")), Some(2));
        assert_eq!(pick_audio(&tracks, &language("fr")), None);
        // Full Ukrainian subtitles beat the forced-only track.
        assert_eq!(pick_subtitle(&tracks, &language("ukr")), Some(4));
        assert_eq!(pick_subtitle(&tracks, &language("en")), Some(5));
        assert_eq!(pick_subtitle(&tracks, &language("de")), None);
    }

    fn titled(id: i64, lang: Option<&str>, title: Option<&str>) -> Track {
        Track {
            id,
            lang: lang.map(str::to_string),
            title: title.map(str::to_string),
            ..track(TrackKind::Subtitle)
        }
    }

    #[test]
    fn a_remembered_subtitle_track_is_found_by_its_title() {
        // Cyberpunk: Edgerunners: three English tracks.
        let tracks = vec![
            titled(1, Some("jpn"), None),
            titled(2, Some("eng"), None),
            titled(3, Some("eng"), Some("Dubtitle")),
            titled(4, Some("eng"), Some("Dubtitle | SDH")),
        ];
        let picked = remembered(&tracks[2]);
        assert_eq!(picked.title.as_deref(), Some("Dubtitle"));
        assert_eq!(pick_subtitle(&tracks, &picked), Some(3));
        assert_eq!(pick_subtitle(&tracks, &remembered(&tracks[3])), Some(4));
        // The untitled one, remembered as such (or as a language alone).
        assert_eq!(pick_subtitle(&tracks, &remembered(&tracks[1])), Some(2));
    }

    #[test]
    fn a_title_that_names_the_language_is_no_title() {
        let tracks = vec![
            titled(1, Some("eng"), Some("SDH")),
            titled(2, Some("en"), Some("English")),
        ];
        let picked = remembered(&tracks[1]);
        assert_eq!(picked.title, None);
        assert_eq!(pick_subtitle(&tracks, &picked), Some(2));
    }

    #[test]
    fn a_remembered_title_not_there_falls_back_to_the_language() {
        let tracks = vec![
            titled(1, Some("ukr"), None),
            titled(2, Some("eng"), Some("Full")),
        ];
        let wanted = ChosenTrack {
            lang: Some("eng".into()),
            title: Some("Dubtitle".into()),
        };
        assert_eq!(pick_subtitle(&tracks, &wanted), Some(2));
    }

    #[test]
    fn a_track_without_a_language_is_remembered_too() {
        let tracks = vec![
            titled(1, Some("eng"), Some("Signs")),
            titled(2, None, Some("Signs")),
            titled(3, Some("und"), Some("Songs")),
        ];
        let signs = remembered(&tracks[1]);
        assert_eq!(signs.lang, None);
        assert_eq!(pick_subtitle(&tracks, &signs), Some(2));
        assert_eq!(pick_subtitle(&tracks, &remembered(&tracks[2])), Some(3));
    }

    #[test]
    fn audio_with_language_codec_and_channels() {
        let t = Track {
            lang: Some("eng".into()),
            codec: Some("eac3".into()),
            channels: Some(6),
            ..track(TrackKind::Audio)
        };
        let l = label(&t, 1);
        assert_eq!(l.primary, "English");
        assert_eq!(l.secondary, "Dolby Digital+ · 5.1");
    }

    #[test]
    fn title_repeating_the_language_is_dropped() {
        let t = Track {
            lang: Some("ukr".into()),
            title: Some("Ukrainian".into()),
            codec: Some("subrip".into()),
            external: true,
            ..track(TrackKind::Subtitle)
        };
        assert_eq!(
            label(&t, 1),
            TrackLabel {
                primary: "Ukrainian".into(),
                secondary: "SRT · External".into()
            }
        );
    }

    #[test]
    fn file_name_title_is_dropped() {
        let t = Track {
            lang: Some("eng".into()),
            title: Some("Stream.srt".into()),
            codec: Some("subrip".into()),
            external: true,
            ..track(TrackKind::Subtitle)
        };
        assert_eq!(label(&t, 1).secondary, "SRT · External");
    }

    #[test]
    fn descriptive_title_is_kept() {
        let t = Track {
            lang: Some("en".into()),
            title: Some("SDH".into()),
            codec: Some("hdmv_pgs_subtitle".into()),
            forced: true,
            ..track(TrackKind::Subtitle)
        };
        assert_eq!(label(&t, 1).secondary, "SDH · PGS · Forced");
    }

    #[test]
    fn fallbacks() {
        let titled = Track {
            title: Some("Director's commentary".into()),
            ..track(TrackKind::Audio)
        };
        assert_eq!(label(&titled, 2).primary, "Director's commentary");
        let unknown_code = Track {
            lang: Some("tlh".into()),
            ..track(TrackKind::Audio)
        };
        assert_eq!(label(&unknown_code, 2).primary, "TLH");
        let undetermined = Track {
            lang: Some("und".into()),
            ..track(TrackKind::Audio)
        };
        assert_eq!(label(&undetermined, 3).primary, "Track 3");
    }

    #[test]
    fn a_remembered_audio_language_is_selected_unless_it_plays_already() {
        let mut tracks = vec![
            with(TrackKind::Audio, 1, "jpn", false),
            with(TrackKind::Audio, 2, "eng", false),
        ];
        tracks[0].selected = true;
        let language = ChosenTrack::language;
        assert_eq!(audio_to_select(&tracks, Some(&language("en"))), Some(2));
        assert_eq!(audio_to_select(&tracks, Some(&language("ja"))), None);
        assert_eq!(audio_to_select(&tracks, Some(&language("fr"))), None);
        assert_eq!(audio_to_select(&tracks, None), None);
    }

    #[test]
    fn a_remembered_dub_is_found_by_its_title() {
        // Frieren: five Ukrainian dubs, then the Japanese original.
        let dub = |id, title| Track {
            title: Some(title),
            ..with(TrackKind::Audio, id, "ukr", false)
        };
        let mut tracks = vec![
            dub(1, "InariDuB".into()),
            dub(2, "Amanogawa".into()),
            dub(3, "FanVoxUA".into()),
            with(TrackKind::Audio, 4, "jpn", false),
        ];
        tracks[0].selected = true;
        let picked = remembered(&tracks[2]);
        assert_eq!(picked.title.as_deref(), Some("FanVoxUA"));
        assert_eq!(audio_to_select(&tracks, Some(&picked)), Some(3));
        // Remembered before titles were: the first Ukrainian one, playing.
        let language = ChosenTrack::language("uk");
        assert_eq!(audio_to_select(&tracks, Some(&language)), None);
    }

    #[test]
    fn remembered_subtitles_wait_for_a_language_that_is_not_there_yet() {
        let tracks = vec![with(TrackKind::Subtitle, 3, "eng", false)];
        let language = SubtitlePref::language;
        assert_eq!(subtitle_plan(&tracks, None), SubtitlePlan::Leave);
        assert_eq!(
            subtitle_plan(&tracks, Some(&SubtitlePref::Off)),
            SubtitlePlan::Off
        );
        assert_eq!(
            subtitle_plan(&tracks, Some(&language("en"))),
            SubtitlePlan::Select(3)
        );
        assert_eq!(
            subtitle_plan(&tracks, Some(&language("uk"))),
            SubtitlePlan::Wait
        );
    }

    #[test]
    fn stepping_through_subtitles_passes_off() {
        let mut tracks = vec![
            with(TrackKind::Audio, 1, "eng", false),
            with(TrackKind::Subtitle, 1, "eng", false),
            with(TrackKind::Subtitle, 2, "ger", false),
        ];
        // None selected is "off", the last choice: the first track follows.
        assert_eq!(
            next_choice(&tracks, TrackKind::Subtitle),
            Some(Choice::Track(1))
        );
        tracks[2].selected = true;
        assert_eq!(next_choice(&tracks, TrackKind::Subtitle), Some(Choice::Off));
        assert_eq!(next_choice(&[], TrackKind::Subtitle), None);
    }

    #[test]
    fn stepping_through_audio_goes_round() {
        let mut tracks = vec![
            with(TrackKind::Audio, 1, "eng", false),
            with(TrackKind::Audio, 2, "jpn", false),
        ];
        tracks[1].selected = true;
        assert_eq!(
            next_choice(&tracks, TrackKind::Audio),
            Some(Choice::Track(1))
        );
        assert_eq!(next_choice(&[], TrackKind::Audio), None);
    }

    #[test]
    fn a_choice_is_named_like_its_row_in_the_panel() {
        let tracks = vec![with(TrackKind::Subtitle, 4, "eng", false)];
        assert_eq!(
            choice_name(&tracks, TrackKind::Subtitle, Choice::Track(4)),
            "English"
        );
        assert_eq!(
            choice_name(&tracks, TrackKind::Subtitle, Choice::Off),
            "Off"
        );
    }
}
