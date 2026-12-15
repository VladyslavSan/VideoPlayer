//! The languages to search subtitles in, by OpenSubtitles' codes, and
//! which of them a track's language code ("eng", "en") means.

/// A language subtitles can be searched in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Language {
    /// OpenSubtitles' code ("en", "pt-br").
    pub code: &'static str,
    pub name: &'static str,
    /// The ISO 639-1 and 639-2 codes tracks are tagged with.
    tags: &'static [&'static str],
}

const fn lang(code: &'static str, name: &'static str, tags: &'static [&'static str]) -> Language {
    Language { code, name, tags }
}

/// The languages offered, in the order the menu lists them.
pub const LANGUAGES: &[Language] = &[
    lang("en", "English", &["en", "eng"]),
    lang("ar", "Arabic", &["ar", "ara"]),
    lang("bg", "Bulgarian", &["bg", "bul"]),
    lang(
        "zh-cn",
        "Chinese (simplified)",
        &["zh", "chi", "zho", "zh-cn", "chs"],
    ),
    lang("zh-tw", "Chinese (traditional)", &["zh-tw", "cht"]),
    lang("hr", "Croatian", &["hr", "hrv"]),
    lang("cs", "Czech", &["cs", "cze", "ces"]),
    lang("da", "Danish", &["da", "dan"]),
    lang("nl", "Dutch", &["nl", "dut", "nld"]),
    lang("et", "Estonian", &["et", "est"]),
    lang("fi", "Finnish", &["fi", "fin"]),
    lang("fr", "French", &["fr", "fre", "fra"]),
    lang("de", "German", &["de", "ger", "deu"]),
    lang("el", "Greek", &["el", "gre", "ell"]),
    lang("he", "Hebrew", &["he", "heb"]),
    lang("hi", "Hindi", &["hi", "hin"]),
    lang("hu", "Hungarian", &["hu", "hun"]),
    lang("id", "Indonesian", &["id", "ind"]),
    lang("it", "Italian", &["it", "ita"]),
    lang("ja", "Japanese", &["ja", "jpn"]),
    lang("ko", "Korean", &["ko", "kor"]),
    lang("lv", "Latvian", &["lv", "lav"]),
    lang("lt", "Lithuanian", &["lt", "lit"]),
    lang("no", "Norwegian", &["no", "nor", "nb", "nob"]),
    lang("pl", "Polish", &["pl", "pol"]),
    lang("pt-pt", "Portuguese", &["pt", "por", "pt-pt"]),
    lang("pt-br", "Portuguese (Brazil)", &["pt-br", "pob"]),
    lang("ro", "Romanian", &["ro", "rum", "ron"]),
    lang("ru", "Russian", &["ru", "rus"]),
    lang("sr", "Serbian", &["sr", "srp"]),
    lang("sk", "Slovak", &["sk", "slo", "slk"]),
    lang("es", "Spanish", &["es", "spa"]),
    lang("sv", "Swedish", &["sv", "swe"]),
    lang("th", "Thai", &["th", "tha"]),
    lang("tr", "Turkish", &["tr", "tur"]),
    lang("uk", "Ukrainian", &["uk", "ukr"]),
    lang("vi", "Vietnamese", &["vi", "vie"]),
];

/// The language with OpenSubtitles' `code`.
pub fn language(code: &str) -> Option<&'static Language> {
    LANGUAGES.iter().find(|l| l.code.eq_ignore_ascii_case(code))
}

/// The language a track tagged `tag` ("eng", "en", "pt-BR") is in.
pub fn language_for_track(tag: &str) -> Option<&'static Language> {
    let tag = tag.trim().to_ascii_lowercase();
    LANGUAGES.iter().find(|l| l.tags.contains(&tag.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_track_s_tag_finds_its_language() {
        assert_eq!(language_for_track("eng").map(|l| l.code), Some("en"));
        assert_eq!(language_for_track("UKR").map(|l| l.code), Some("uk"));
        assert_eq!(language_for_track("por").map(|l| l.code), Some("pt-pt"));
        assert_eq!(language_for_track("pt-BR").map(|l| l.code), Some("pt-br"));
        assert_eq!(language_for_track("und"), None);
        assert_eq!(
            language("PT-BR").map(|l| l.name),
            Some("Portuguese (Brazil)")
        );
    }

    #[test]
    fn every_code_is_listed_once() {
        let mut codes: Vec<&str> = LANGUAGES.iter().map(|l| l.code).collect();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), LANGUAGES.len());
    }
}
