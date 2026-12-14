//! What a release's name says about it beyond Sonarr's and Radarr's own
//! parse: the picture (Remux, codec, HDR, 10-bit), the sound (codec,
//! channels, dual audio) and the subtitles, as uploaders write them
//! ("DTS-HD.MA.5.1", "Dual-Audio", "Subs.Ita.Eng", "Multi-Subs", "ESub").
//! Only what the name says: a release that doesn't mention subtitles may
//! still have them.

use super::Release;

/// What a release's name and the app's extra fields say about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleaseTags {
    /// "Remux", "HEVC", "Dolby Vision", "HDR10", "10-bit".
    pub video: Vec<String>,
    /// "DTS-HD MA 5.1", "dual audio".
    pub audio: Vec<String>,
    /// "Ita, Eng, Jap", "multiple", "English".
    pub subtitles: Option<String>,
    /// "Freeleech", "Collector's edition", "Group FraMeSToR".
    pub extras: Vec<String>,
}

impl ReleaseTags {
    /// One line: "HEVC · HDR10 · Audio DTS-HD MA 5.1 · Subtitles Eng";
    /// None when there's nothing to say.
    pub fn line(&self) -> Option<String> {
        let mut parts = self.video.clone();
        if !self.audio.is_empty() {
            parts.push(format!("Audio {}", self.audio.join(", ")));
        }
        if let Some(subtitles) = &self.subtitles {
            parts.push(format!("Subtitles {subtitles}"));
        }
        parts.extend(self.extras.iter().cloned());
        (!parts.is_empty()).then(|| parts.join(" · "))
    }
}

/// Subtitle languages as names write them, and how they're shown.
const LANGUAGES: [(&str, &str); 22] = [
    ("eng", "Eng"),
    ("en", "Eng"),
    ("english", "Eng"),
    ("ita", "Ita"),
    ("jap", "Jap"),
    ("jpn", "Jap"),
    ("ja", "Jap"),
    ("rus", "Rus"),
    ("ru", "Rus"),
    ("ukr", "Ukr"),
    ("fre", "Fre"),
    ("fra", "Fre"),
    ("fr", "Fre"),
    ("ger", "Ger"),
    ("deu", "Ger"),
    ("spa", "Spa"),
    ("esp", "Spa"),
    ("por", "Por"),
    ("chi", "Chi"),
    ("chs", "Chi"),
    ("kor", "Kor"),
    ("pol", "Pol"),
];

/// Sound codecs names glue their channels to: "DDP5.1", "AAC2.0".
const GLUED: [&str; 6] = ["ddp", "dd+", "dd", "aac", "opus", "flac"];

/// The name's words, lower case. A hyphenated word comes as its parts,
/// then whole: "H.264-Kitsune" is `h 264 kitsune 264-kitsune`, so both
/// "h 264" and "dts-hd" are found; "ddp5" comes with `ddp` too.
fn words(title: &str) -> Vec<String> {
    let mut words = Vec::new();
    let lower = title.to_lowercase();
    let pieces = lower.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '+'));
    for piece in pieces
        .map(|p| p.trim_matches('-'))
        .filter(|p| !p.is_empty())
    {
        if piece.contains('-') {
            words.extend(piece.split('-').filter(|p| !p.is_empty()).map(String::from));
        }
        words.push(piece.to_string());
        let unglued = piece.trim_end_matches(|c: char| c.is_ascii_digit());
        if unglued != piece && GLUED.contains(&unglued) {
            words.push(unglued.to_string());
        }
    }
    words
}

/// Whether `words` has `phrase`: a word, or words in a row.
fn has(words: &[String], phrase: &str) -> bool {
    let wanted: Vec<&str> = phrase.split(' ').collect();
    (words.windows(wanted.len())).any(|run| run.iter().zip(&wanted).all(|(a, b)| a == b))
}

fn any(words: &[String], phrases: &[&str]) -> bool {
    phrases.iter().any(|p| has(words, p))
}

/// "5.1", "7.1", "2.0" (or "6CH"), as the name writes the channels.
fn channels(title: &str) -> Option<&'static str> {
    let lower = title.to_lowercase();
    let bytes = lower.as_bytes();
    for (i, pair) in bytes.windows(3).enumerate() {
        // After a letter ("DDP5.1") or a break, but not after a number
        // ("2019.5"), unless that comes before a break ("MA.5.1").
        let boundary_before = match i {
            0 => true,
            _ if bytes[i - 1].is_ascii_alphabetic() => true,
            _ if bytes[i - 1].is_ascii_digit() => false,
            1 => true,
            _ => !bytes[i - 2].is_ascii_digit(),
        };
        let boundary_after = bytes.get(i + 3).is_none_or(|b| !b.is_ascii_alphanumeric());
        if !(boundary_before && boundary_after && (pair[1] == b'.' || pair[1] == b' ')) {
            continue;
        }
        match (pair[0], pair[2]) {
            (b'7', b'1') => return Some("7.1"),
            (b'5', b'1') => return Some("5.1"),
            (b'2', b'0') => return Some("2.0"),
            _ => {}
        }
    }
    let words = words(title);
    if has(&words, "8ch") {
        Some("7.1")
    } else if has(&words, "6ch") {
        Some("5.1")
    } else {
        None
    }
}

fn video(words: &[String]) -> Vec<String> {
    let mut video = Vec::new();
    let mut tag = |on: bool, name: &str| {
        if on {
            video.push(name.to_string());
        }
    };
    tag(any(words, &["remux", "bdremux", "hybrid-remux"]), "Remux");
    tag(any(words, &["hevc", "x265", "h265", "h 265"]), "HEVC");
    tag(
        !any(words, &["hevc", "x265", "h265", "h 265"])
            && any(words, &["avc", "x264", "h264", "h 264"]),
        "AVC",
    );
    tag(has(words, "av1"), "AV1");
    tag(has(words, "vp9"), "VP9");
    tag(any(words, &["dv", "dovi", "dolby vision"]), "Dolby Vision");
    if any(words, &["hdr10+", "hdr10plus"]) {
        tag(true, "HDR10+");
    } else if has(words, "hdr10") {
        tag(true, "HDR10");
    } else {
        tag(has(words, "hdr"), "HDR");
    }
    tag(
        any(
            words,
            &["10bit", "10-bit", "10 bit", "10 bits", "hi10p", "10bits"],
        ),
        "10-bit",
    );
    video
}

fn audio(title: &str, words: &[String]) -> Vec<String> {
    let codec = if any(words, &["truehd"]) {
        Some("TrueHD")
    } else if any(words, &["dts-x", "dtsx"]) {
        Some("DTS:X")
    } else if any(words, &["dts-hd ma", "dts-hdma"]) {
        Some("DTS-HD MA")
    } else if has(words, "dts-hd") {
        Some("DTS-HD")
    } else if has(words, "dts") {
        Some("DTS")
    } else if any(words, &["ddp", "dd+", "eac3", "e-ac3", "e-ac-3"]) {
        Some("DD+")
    } else if any(words, &["dd", "ac3"]) {
        Some("DD")
    } else if has(words, "flac") {
        Some("FLAC")
    } else if has(words, "opus") {
        Some("Opus")
    } else if has(words, "aac") {
        Some("AAC")
    } else {
        None
    };
    let mut audio = Vec::new();
    match (codec, channels(title)) {
        (Some(codec), Some(channels)) => audio.push(format!("{codec} {channels}")),
        (Some(codec), None) => audio.push(codec.to_string()),
        (None, Some(channels)) => audio.push(channels.to_string()),
        (None, None) => {}
    }
    if has(words, "atmos") {
        audio.push("Atmos".into());
    }
    // "MULTi-FRENCH" too, but "Multi-Subs" is about subtitles.
    let multi = |w: &String| w.starts_with("multi-") && !w.contains("sub");
    if any(words, &["multi-audio", "multi audio"]) || words.iter().any(multi) {
        audio.push("multiple languages".into());
    } else if any(words, &["dual-audio", "dual audio", "dual"]) {
        audio.push("dual audio".into());
    }
    audio
}

fn subtitles(words: &[String]) -> Option<String> {
    if any(
        words,
        &[
            "multi-subs",
            "multi-sub",
            "multisubs",
            "multisub",
            "multi subs",
            "multi sub",
        ],
    ) {
        return Some("multiple".into());
    }
    // "Subs.Ita.Eng.Jap": the languages after the word.
    if let Some(at) = words
        .iter()
        .position(|w| w == "subs" || w == "sub" || w == "subtitles")
    {
        let mut named: Vec<&str> = Vec::new();
        for word in &words[at + 1..] {
            let Some((_, name)) = LANGUAGES.iter().find(|(as_written, _)| as_written == word)
            else {
                break;
            };
            if !named.contains(name) {
                named.push(name);
            }
        }
        if !named.is_empty() {
            return Some(named.join(", "));
        }
    }
    if any(
        words,
        &[
            "esub",
            "esubs",
            "english subbed",
            "english subs",
            "eng sub",
            "eng subs",
            "engsub",
        ],
    ) {
        return Some("Eng".into());
    }
    if has(words, "vostfr") {
        return Some("Fre".into());
    }
    if any(words, &["hardsub", "hardsubs", "hardsubbed"]) {
        return Some("burned in".into());
    }
    None
}

/// The app's indexer flags, named: strings ("G_Freeleech") or, from some
/// versions, a number of bits.
fn flags(release: &Release) -> Vec<String> {
    let named = |flag: &str| match flag {
        "G_Freeleech" => Some("Freeleech"),
        "G_Halfleech" => Some("Half leech"),
        "G_Freeleech75" => Some("75% freeleech"),
        "G_Freeleech25" => Some("25% freeleech"),
        "G_DoubleUpload" => Some("Double upload"),
        "G_Internal" => Some("Internal"),
        _ => None,
    };
    let mut out = Vec::new();
    match &release.indexer_flags {
        serde_json::Value::Array(flags) => {
            for flag in flags.iter().filter_map(|f| f.as_str()) {
                out.extend(named(flag).map(String::from));
            }
        }
        serde_json::Value::Number(bits) => {
            let bits = bits.as_u64().unwrap_or(0);
            for (bit, flag) in [
                (1, "G_Freeleech"),
                (2, "G_Halfleech"),
                (4, "G_DoubleUpload"),
            ] {
                if bits & bit != 0 {
                    out.extend(named(flag).map(String::from));
                }
            }
        }
        _ => {}
    }
    out
}

/// What the release's name and the app's extra fields say about it.
pub fn tags(release: &Release) -> ReleaseTags {
    let words = words(&release.title);
    let mut extras = flags(release);
    if let Some(edition) = release
        .edition
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        extras.push(format!("{edition} edition"));
    }
    if let Some(group) = release
        .release_group
        .as_deref()
        .map(str::trim)
        .filter(|g| !g.is_empty())
    {
        extras.push(format!("Group {group}"));
    }
    ReleaseTags {
        video: video(&words),
        audio: audio(&release.title, &words),
        subtitles: subtitles(&words),
        extras,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn release(title: &str) -> Release {
        serde_json::from_value(json!({"guid": "g", "indexerId": 1, "title": title})).unwrap()
    }

    fn line(title: &str) -> String {
        tags(&release(title)).line().unwrap_or_default()
    }

    #[test]
    fn a_remux_says_its_picture_and_sound() {
        assert_eq!(
            line(
                "Weathering.with.You.2019.2160p.UHD.BluRay.REMUX.DV.HDR10.HEVC.Dual-Audio.DTS-HD.MA.5.1-NAN0.mkv"
            ),
            "Remux · HEVC · Dolby Vision · HDR10 · Audio DTS-HD MA 5.1, dual audio"
        );
        assert_eq!(
            line("Weathering.with.You.2019.1080p.AMZN.WEB-DL.DDP5.1.H.264-Kitsune.mkv"),
            "AVC · Audio DD+ 5.1"
        );
        assert_eq!(
            line("[Tasokare] Weathering with You (2019) (BD 1080p AV1 Opus 5.1) | Tenki no Ko"),
            "AV1 · Audio Opus 5.1"
        );
        assert_eq!(
            line("[nekotan] Weathering with You 2019 (BD 1080p x265 10-bit Opus) [Dual Audio]"),
            "HEVC · 10-bit · Audio Opus, dual audio"
        );
        assert_eq!(
            line(
                "Weathering.with.You.A.K.A.Tenki.no.ko.2019.JAPANESE.1080p.10bit.BluRay.6CH.x265.HEVC-PSA"
            ),
            "HEVC · 10-bit · Audio 5.1"
        );
    }

    #[test]
    fn subtitles_are_read_where_the_name_mentions_them() {
        assert_eq!(
            tags(&release(
                "La ragazza del tempo (2019) [BluRay.1080p.x265.FLAC.ITA.JAPx2.Subs.Ita.Eng.Jap] [11.8GB]"
            ))
            .subtitles
            .as_deref(),
            Some("Ita, Eng, Jap")
        );
        let subs = |title| tags(&release(title)).subtitles;
        assert_eq!(
            subs("[DP] Weathering With You (2019) [Remux][Multi-Audio][Multi-Subs][1080p]")
                .as_deref(),
            Some("multiple")
        );
        assert_eq!(
            subs(
                "Weathering With You 2019 1080p Bluray REMUX AVC DTS-HD MA 5.1 English Subbed -ZR-"
            )
            .as_deref(),
            Some("Eng")
        );
        assert_eq!(
            subs("Les Enfants du Temps (2019) MULTi-FRENCH/VOSTFR 1080p").as_deref(),
            Some("Fre")
        );
        assert_eq!(
            subs("Movie.2019.1080p.WEB-DL.ESub.x264").as_deref(),
            Some("Eng")
        );
        // Nothing said, nothing claimed: a group named "NoobSubs" isn't one.
        assert_eq!(
            subs("[NoobSubs] Tenki no Ko~Weathering with You 2019 (1080p 8bit AAC).mp4"),
            None
        );
        assert_eq!(
            subs("Weathering.with.You.2019.1080p.BluRay.AC3.x264.D-Z0N3.mkv"),
            None
        );
    }

    #[test]
    fn several_languages_of_sound_are_multiple() {
        let audio = |title| tags(&release(title)).audio;
        assert_eq!(
            audio("[DP] Weathering With You (2019) [Remux][Multi-Audio][Multi-Subs]"),
            ["multiple languages"]
        );
        assert_eq!(
            audio(
                "Weathering.with.You.2019.2160p.UHD.BluRay.DUAL.DTS-HD.MA.5.1.DV.HDR.x265-Kitsune.mkv"
            ),
            ["DTS-HD MA 5.1", "dual audio"]
        );
        assert_eq!(
            audio("Movie.2019.2160p.BluRay.TrueHD.7.1.Atmos.HEVC"),
            ["TrueHD 7.1", "Atmos"]
        );
    }

    #[test]
    fn the_app_s_flags_edition_and_group_come_after() {
        let mut r =
            release("Weathering.with.You.2019.BluRay.1080p.DTS-HD.MA.5.1.AVC.REMUX-FraMeSToR.mkv");
        r.indexer_flags = json!(["G_Freeleech"]);
        r.release_group = Some("FraMeSToR".into());
        r.edition = Some("Collector's".into());
        assert_eq!(
            tags(&r).line().unwrap(),
            "Remux · AVC · Audio DTS-HD MA 5.1 · Freeleech · Collector's edition · Group FraMeSToR"
        );
        // Sonarr's flags are bits.
        r.indexer_flags = json!(5);
        assert_eq!(tags(&r).extras[..2], ["Freeleech", "Double upload"]);
    }

    #[test]
    fn a_name_that_says_nothing_has_no_line() {
        assert_eq!(tags(&release("WEATHERING WITH YOU USBD")).line(), None);
    }
}
