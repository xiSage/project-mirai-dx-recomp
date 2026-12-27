//! Interface languages and their TOML language files.
//!
//! The built-in languages are compiled into the library from `languages/*.toml`. A `languages`
//! folder beside the host's config file adds more: every `.toml` file there becomes a choice in
//! the About page, and strings in a file whose code matches a built-in language override that
//! language's strings. Missing strings fall back to English, and entries with keys this build does
//! not know are reported as warnings.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use serde::Deserialize;

macro_rules! keys {
    ($($name:ident => $key:literal),* $(,)?) => {
        $(pub const $name: &str = $key;)*
        /// Every key a language file may define.
        pub const KEYS: &[&str] = &[$($key),*];
    };
}

keys! {
    LAUNCH_SELECT => "launch_select",
    LAUNCH_START => "launch_start",
    LAUNCH_SETTINGS => "launch_settings",
    LAUNCH_READY => "launch_ready",
    LAUNCH_MISSING => "launch_missing",
    LAUNCH_BUSY => "launch_busy",
    LAUNCH_QUITTING => "launch_quitting",
    QUIT => "quit",
    RETURN_TO_LAUNCHER => "return_to_launcher",
    QUIT_QUESTION => "quit_question",
    RETURN_QUESTION => "return_question",
    UNSAVED_PROGRESS => "unsaved_progress",
    QUIT_HINT => "quit_hint",
    NAV_WINDOW => "nav_window",
    NAV_VIDEO => "nav_video",
    NAV_INPUT => "nav_input",
    NAV_AUDIO => "nav_audio",
    NAV_ABOUT => "nav_about",
    HEADING_WINDOW => "heading_window",
    HEADING_VIDEO => "heading_video",
    HEADING_INPUT => "heading_input",
    HEADING_AUDIO => "heading_audio",
    HEADING_ABOUT => "heading_about",
    BRAND_SUBTITLE => "brand_subtitle",
    SIDEBAR_SAVE_HINT => "sidebar_save_hint",
    FOOTER_RESET_WIDE => "footer_reset_wide",
    FOOTER_RESET_NARROW => "footer_reset_narrow",
    FOOTER_DONE_UNSAVED => "footer_done_unsaved",
    FOOTER_DONE_NARROW => "footer_done_narrow",
    FOOTER_DONE_WIDE => "footer_done_wide",
    FOOTER_SAVED => "footer_saved",
    FOOTER_RETRY_NARROW => "footer_retry_narrow",
    FOOTER_RETRY_WIDE => "footer_retry_wide",
    FOOTER_SAVE_NARROW => "footer_save_narrow",
    FOOTER_SAVE_WIDE => "footer_save_wide",
    FOOTER_SAVE_FAILED => "footer_save_failed",
    FOOTER_WAITING_INPUT => "footer_waiting_input",
    FOOTER_DEVICE_PENDING => "footer_device_pending",
    RESET_CONFIRM_TITLE => "reset_confirm_title",
    RESET_CONFIRM_HINT => "reset_confirm_hint",
    CANCEL => "cancel",
    RESET_CONFIRM_ACTION => "reset_confirm_action",
    NAME_TITLE => "name_title",
    NAME_HINT => "name_hint",
    NAME_PLACEHOLDER => "name_placeholder",
    NAME_EMPTY => "name_empty",
    NAME_NO_TEXT_INPUT => "name_no_text_input",
    CONFIRM => "confirm",
    WINDOW_MODE => "window_mode",
    MODE_SINGLE => "mode_single",
    MODE_DUAL => "mode_dual",
    SCREEN_LAYOUT => "screen_layout",
    LEGEND_BOTTOM => "legend_bottom",
    LEGEND_TOP => "legend_top",
    LAYOUT_STACKED => "layout_stacked",
    LAYOUT_SIDE_BY_SIDE => "layout_side_by_side",
    LAYOUT_LARGE_TOP => "layout_large_top",
    LAYOUT_LARGE_BOTTOM => "layout_large_bottom",
    LAYOUT_TOP_ONLY => "layout_top_only",
    LAYOUT_BOTTOM_ONLY => "layout_bottom_only",
    DUAL_MODE_HINT => "dual_mode_hint",
    WINDOW_SCALE => "window_scale",
    SCALE_AUTO => "scale_auto",
    SCALE_FIT => "scale_fit",
    SCALE_X1 => "scale_x1",
    SCALE_X2 => "scale_x2",
    SCALE_X3 => "scale_x3",
    SCALE_X4 => "scale_x4",
    SCALE_FILTER => "scale_filter",
    FILTER_SHARP => "filter_sharp",
    FILTER_SMOOTH => "filter_smooth",
    FILTER_PIXELS => "filter_pixels",
    FULLSCREEN => "fullscreen",
    ALWAYS_ON_TOP => "always_on_top",
    RENDER_SCALE => "render_scale",
    RESTART_REQUIRED => "restart_required",
    RENDER_SCALE_SIZES => "render_scale_sizes",
    RENDER_SCALE_HINT => "render_scale_hint",
    VARIABLE_FPS => "variable_fps",
    TARGET_FPS => "target_fps",
    FPS_60 => "fps_60",
    FPS_90 => "fps_90",
    FPS_120 => "fps_120",
    VARIABLE_FPS_HINT => "variable_fps_hint",
    SHOW_DEBUG_OVERLAY => "show_debug_overlay",
    DEBUG_OVERLAY_HINT => "debug_overlay_hint",
    OUTPUT_VOLUME => "output_volume",
    MUTE => "mute",
    OUTPUT_DEVICE => "output_device",
    REFRESH_LIST => "refresh_list",
    DEVICE_READ_FAILED => "device_read_failed",
    SYSTEM_DEFAULT => "system_default",
    DEVICE_PLACEHOLDER => "device_placeholder",
    APPLY_DEVICE => "apply_device",
    DEVICE_NOT_FOUND => "device_not_found",
    AUDIO_BUFFER => "audio_buffer",
    AUDIO_BUFFER_HINT => "audio_buffer_hint",
    TAB_KEYBOARD => "tab_keyboard",
    TAB_GAMEPAD => "tab_gamepad",
    TAB_MOTION => "tab_motion",
    KEYBOARD_BINDING_HINT => "keyboard_binding_hint",
    GAMEPAD_ENABLED => "gamepad_enabled",
    GAMEPAD_DISABLED => "gamepad_disabled",
    GAMEPAD_CONNECTED => "gamepad_connected",
    GAMEPAD_DISCONNECTED => "gamepad_disconnected",
    GAMEPAD_DEADZONE => "gamepad_deadzone",
    GAMEPAD_TRIGGER_THRESHOLD => "gamepad_trigger_threshold",
    GAMEPAD_BINDING_HINT => "gamepad_binding_hint",
    MOTION_ENABLED => "motion_enabled",
    MOTION_HINT_AVAILABLE => "motion_hint_available",
    MOTION_HINT_UNAVAILABLE => "motion_hint_unavailable",
    MOTION_SENSITIVITY => "motion_sensitivity",
    MOTION_INVERT_X => "motion_invert_x",
    MOTION_INVERT_Y => "motion_invert_y",
    MOTION_INVERT_Z => "motion_invert_z",
    BIND_CONSOLE_BUTTONS => "bind_console_buttons",
    BIND_CIRCLE_DIRECTIONS => "bind_circle_directions",
    UNBOUND => "unbound",
    DIRECTION_UP => "direction_up",
    DIRECTION_DOWN => "direction_down",
    DIRECTION_LEFT => "direction_left",
    DIRECTION_RIGHT => "direction_right",
    BINDING_WAITING => "binding_waiting",
    BINDING_CANCEL_HINT => "binding_cancel_hint",
    LANGUAGE_TITLE => "language_title",
    LANGUAGE_FOLLOW_SYSTEM => "language_follow_system",
    LANGUAGE_FILES_HEADING => "language_files_heading",
    LANGUAGE_FILES_HINT => "language_files_hint",
    CONFIG_NONE => "config_none",
    ABOUT_BACKEND => "about_backend",
    ABOUT_FONT => "about_font",
    WINDOW_TOP => "window_top",
    WINDOW_BOTTOM => "window_bottom",
    WINDOW_BOTH => "window_both",
    WINDOW_UNKNOWN => "window_unknown",
    ABOUT_WINDOW => "about_window",
    IME_COMPOSING => "ime_composing",
    TEXT_INPUT_ON => "text_input_on",
    TEXT_INPUT_OFF => "text_input_off",
    CONFIG_FILE => "config_file",
    COPY_PATH => "copy_path",
    SHORTCUTS_HEADING => "shortcuts_heading",
    SHORTCUTS_LINE1 => "shortcuts_line1",
    SHORTCUTS_LINE2 => "shortcuts_line2",
}

/// One loaded language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Language {
    code: String,
    name: String,
    entries: BTreeMap<String, String>,
    fallback: Arc<BTreeMap<String, String>>,
}

impl Language {
    /// The language's tag, such as `ja` or `zh-Hant`.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The language's name in its own language.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The string for `key`, falling back to English and then to the key itself.
    pub fn tr<'a>(&'a self, key: &'a str) -> &'a str {
        self.entries
            .get(key)
            .or_else(|| self.fallback.get(key))
            .map(String::as_str)
            .unwrap_or(key)
    }

    /// The string for `key` with `{name}` placeholders replaced.
    pub fn format(&self, key: &str, args: &[(&str, &str)]) -> String {
        let mut text = self.tr(key).to_owned();
        for (name, value) in args {
            text = text.replace(&format!("{{{name}}}"), value);
        }
        text
    }
}

impl Default for Language {
    fn default() -> Language {
        Languages::builtin().resolve("en", "").as_ref().clone()
    }
}

/// One choice in the interface language picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LanguageChoice {
    /// The tag written to the config file; empty means follow the system.
    pub code: String,
    /// The name shown to the user, in the language itself.
    pub name: String,
}

/// Every language this build knows: built-ins plus files loaded from disk.
#[derive(Clone, Debug)]
pub struct Languages {
    languages: Vec<Arc<Language>>,
    by_code: BTreeMap<String, Arc<Language>>,
}

struct Builtin {
    code: &'static str,
    file: &'static str,
    text: &'static str,
}

/// Built-in languages, with English first as the default and fallback.
const BUILTINS: &[Builtin] = &[
    Builtin {
        code: "en",
        file: "en.toml",
        text: include_str!("../languages/en.toml"),
    },
    Builtin {
        code: "zh-Hans",
        file: "zh-Hans.toml",
        text: include_str!("../languages/zh-Hans.toml"),
    },
    Builtin {
        code: "zh-Hant",
        file: "zh-Hant.toml",
        text: include_str!("../languages/zh-Hant.toml"),
    },
    Builtin {
        code: "ja",
        file: "ja.toml",
        text: include_str!("../languages/ja.toml"),
    },
    Builtin {
        code: "ko",
        file: "ko.toml",
        text: include_str!("../languages/ko.toml"),
    },
    Builtin {
        code: "fr",
        file: "fr.toml",
        text: include_str!("../languages/fr.toml"),
    },
    Builtin {
        code: "de",
        file: "de.toml",
        text: include_str!("../languages/de.toml"),
    },
    Builtin {
        code: "it",
        file: "it.toml",
        text: include_str!("../languages/it.toml"),
    },
    Builtin {
        code: "es",
        file: "es.toml",
        text: include_str!("../languages/es.toml"),
    },
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLanguage {
    name: String,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    strings: BTreeMap<String, String>,
}

struct Entry {
    code: String,
    name: String,
    entries: BTreeMap<String, String>,
    builtin: bool,
}

impl Languages {
    /// The languages compiled into the library.
    pub fn builtin() -> Languages {
        static BUILTIN: OnceLock<Languages> = OnceLock::new();
        BUILTIN.get_or_init(|| merge_files(Vec::new()).0).clone()
    }

    /// Built-in languages plus every `.toml` file in `dir`.
    ///
    /// A file's `code` (or its file stem when `code` is omitted) names the language. A code that
    /// matches a built-in language overrides only the strings the file defines.
    ///
    /// A missing directory means no extra languages. Problems with individual files are returned as
    /// warnings and the other files still load.
    pub fn load_dir(dir: &Path) -> (Languages, Vec<String>) {
        let mut warnings = Vec::new();
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return (Languages::builtin(), warnings)
            }
            Err(err) => {
                warnings.push(format!("language folder {}: {err}", dir.display()));
                return (Languages::builtin(), warnings);
            }
        };
        let mut files = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    warnings.push(format!("language folder {}: {err}", dir.display()));
                    continue;
                }
            };
            let path = entry.path();
            let is_toml = path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"));
            if !path.is_file() || !is_toml {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            match std::fs::read_to_string(&path) {
                Ok(text) => files.push((name, text)),
                Err(err) => warnings.push(format!("language file {}: {err}", path.display())),
            }
        }
        let (languages, mut file_warnings) = merge_files(files);
        warnings.append(&mut file_warnings);
        (languages, warnings)
    }

    /// The language with this code, ignoring case.
    pub fn get(&self, code: &str) -> Option<Arc<Language>> {
        self.by_code.get(&code.trim().to_ascii_lowercase()).cloned()
    }

    /// Every language, with English first among the built-ins in a stable order.
    pub fn choices(&self) -> Vec<LanguageChoice> {
        self.languages
            .iter()
            .map(|language| LanguageChoice {
                code: language.code().to_owned(),
                name: language.name().to_owned(),
            })
            .collect()
    }

    /// Pick the language to show.
    ///
    /// `configured` is the config value: empty or `auto` follows `system`, a tag such as `ja` or
    /// `zh-Hant` picks that language, and an unknown value also follows `system`. `system` may be
    /// any BCP 47 tag (`zh-TW`, `en_US`, `ja-JP`). When no language matches, English is used.
    pub fn resolve(&self, configured: &str, system: &str) -> Arc<Language> {
        let configured = configured.trim();
        if !configured.is_empty() && !configured.eq_ignore_ascii_case("auto") {
            if let Some(language) = self.get(configured) {
                return language;
            }
        }
        self.match_system(system)
            .or_else(|| self.get("en"))
            .or_else(|| self.languages.first().cloned())
            .expect("at least one built-in language")
    }

    fn match_system(&self, system: &str) -> Option<Arc<Language>> {
        let wanted = parse_tag(system)?;
        let mut best: Option<(u32, usize)> = None;
        for (index, language) in self.languages.iter().enumerate() {
            let Some(candidate) = parse_tag(language.code()) else {
                continue;
            };
            if candidate.language != wanted.language {
                continue;
            }
            let mut score = 1;
            if language.code().eq_ignore_ascii_case(system.trim()) {
                score += 10;
            }
            if let Some(wanted_script) = &wanted.script {
                if candidate.script.as_deref() == Some(wanted_script.as_str()) {
                    score += 4;
                }
            } else if let Some(wanted_region) = &wanted.region {
                if candidate.region.as_deref() == Some(wanted_region.as_str()) {
                    score += 4;
                } else if let Some(candidate_script) = &candidate.script {
                    if default_script(&wanted.language, wanted_region)
                        == Some(candidate_script.as_str())
                    {
                        score += 4;
                    }
                }
            }
            if best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, index));
            }
        }
        best.map(|(_, index)| self.languages[index].clone())
    }
}

fn parse_builtin(builtin: &Builtin) -> Entry {
    let raw: RawLanguage = toml::from_str(builtin.text)
        .unwrap_or_else(|err| panic!("built-in language {} is invalid: {err}", builtin.file));
    let mut warnings = Vec::new();
    let entries = known_entries(raw.strings, builtin.file, &mut warnings);
    Entry {
        code: builtin.code.to_owned(),
        name: raw.name,
        entries,
        builtin: true,
    }
}

fn known_entries(
    raw: BTreeMap<String, String>,
    file: &str,
    warnings: &mut Vec<String>,
) -> BTreeMap<String, String> {
    let mut entries = BTreeMap::new();
    for (key, value) in raw {
        if KEYS.contains(&key.as_str()) {
            entries.insert(key, value);
        } else {
            warnings.push(format!("language file {file}: unknown key \"{key}\""));
        }
    }
    entries
}

fn merge_files(mut files: Vec<(String, String)>) -> (Languages, Vec<String>) {
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut warnings = Vec::new();
    let mut entries: Vec<Entry> = BUILTINS.iter().map(parse_builtin).collect();
    for (file, text) in files {
        let raw: RawLanguage = match toml::from_str(&text) {
            Ok(raw) => raw,
            Err(err) => {
                warnings.push(format!("language file {file}: {err}"));
                continue;
            }
        };
        let stem = Path::new(&file)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let code = raw
            .code
            .as_deref()
            .map(str::trim)
            .filter(|code| !code.is_empty())
            .unwrap_or(stem.trim())
            .to_owned();
        let name = raw.name.trim().to_owned();
        if code.is_empty() {
            warnings.push(format!("language file {file}: missing language code"));
            continue;
        }
        if name.is_empty() {
            warnings.push(format!("language file {file}: missing name"));
            continue;
        }
        let parsed_entries = known_entries(raw.strings, &file, &mut warnings);
        if let Some(existing) = entries
            .iter_mut()
            .find(|entry| entry.code.eq_ignore_ascii_case(&code))
        {
            if !existing.builtin {
                warnings.push(format!(
                    "language file {file}: code \"{code}\" overrides strings from an earlier language file"
                ));
            }
            existing.code = code;
            existing.name = name;
            existing.entries.extend(parsed_entries);
            existing.builtin = false;
        } else {
            entries.push(Entry {
                code,
                name,
                entries: parsed_entries,
                builtin: false,
            });
        }
    }
    let builtin_english = BUILTINS
        .iter()
        .find(|builtin| builtin.code == "en")
        .map(|builtin| parse_builtin(builtin).entries)
        .unwrap_or_default();
    let mut fallback = builtin_english;
    if let Some(english) = entries
        .iter()
        .find(|entry| entry.code.eq_ignore_ascii_case("en"))
    {
        fallback.extend(english.entries.clone());
    }
    let fallback = Arc::new(fallback);
    let languages: Vec<Arc<Language>> = entries
        .into_iter()
        .map(|entry| {
            Arc::new(Language {
                code: entry.code,
                name: entry.name,
                entries: entry.entries,
                fallback: fallback.clone(),
            })
        })
        .collect();
    let by_code = languages
        .iter()
        .map(|language| (language.code().to_ascii_lowercase(), language.clone()))
        .collect();
    (Languages { languages, by_code }, warnings)
}

struct Tag {
    language: String,
    script: Option<String>,
    region: Option<String>,
}

fn parse_tag(tag: &str) -> Option<Tag> {
    let mut parts = tag.trim().split(['-', '_']);
    let language = parts.next()?.to_ascii_lowercase();
    if language.is_empty() || matches!(language.as_str(), "c" | "posix") {
        return None;
    }
    let mut parsed = Tag {
        language,
        script: None,
        region: None,
    };
    for part in parts {
        if part.is_empty() {
            continue;
        }
        let lower = part.to_ascii_lowercase();
        if parsed.script.is_none()
            && lower.len() == 4
            && lower.bytes().all(|b| b.is_ascii_alphabetic())
        {
            parsed.script = Some(lower);
        } else if parsed.region.is_none()
            && ((lower.len() == 2 && lower.bytes().all(|b| b.is_ascii_alphabetic()))
                || (lower.len() == 3 && lower.bytes().all(|b| b.is_ascii_digit())))
        {
            parsed.region = Some(lower);
        }
    }
    Some(parsed)
}

fn default_script(language: &str, region: &str) -> Option<&'static str> {
    if language != "zh" {
        return None;
    }
    match region {
        "tw" | "hk" | "mo" => Some("hant"),
        "cn" | "sg" | "my" => Some("hans"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use super::*;

    fn placeholders(text: &str) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            rest = &rest[start + 1..];
            if let Some(end) = rest.find('}') {
                names.insert(rest[..end].to_owned());
                rest = &rest[end + 1..];
            }
        }
        names
    }

    fn builtin(code: &str) -> Arc<Language> {
        Languages::builtin().get(code).expect("built-in language")
    }

    #[test]
    fn every_builtin_has_every_key_and_the_same_placeholders() {
        let english = builtin("en");
        for builtin_entry in BUILTINS {
            let language = builtin(builtin_entry.code);
            for key in KEYS {
                assert!(
                    language.entries.contains_key(*key),
                    "{} is missing key {key}",
                    language.code()
                );
                assert_eq!(
                    placeholders(language.tr(key)),
                    placeholders(english.tr(key)),
                    "{} has different placeholders in {key}",
                    language.code()
                );
            }
        }
    }

    #[test]
    fn builtin_languages_load_with_expected_codes_and_names() {
        let languages = Languages::builtin();
        let choices = languages.choices();
        let codes: Vec<_> = choices.iter().map(|choice| choice.code.as_str()).collect();
        assert_eq!(
            codes,
            ["en", "zh-Hans", "zh-Hant", "ja", "ko", "fr", "de", "it", "es"]
        );
        assert_eq!(builtin("ja").name(), "日本語");
        assert_eq!(builtin("en").name(), "English");
        assert_eq!(builtin("zh-Hans").name(), "简体中文");
    }

    #[test]
    fn default_language_is_english() {
        let language = Language::default();
        assert_eq!(language.code(), "en");
        assert_eq!(language.name(), "English");
    }

    #[test]
    fn resolve_honours_explicit_language_case_insensitively() {
        let languages = Languages::builtin();
        assert_eq!(languages.resolve("JA", "en-US").code(), "ja");
        assert_eq!(languages.resolve("zh-hant", "zh-CN").code(), "zh-Hant");
        assert_eq!(languages.resolve("fr", "").code(), "fr");
        assert_eq!(languages.resolve(" klingon ", "ja-JP").code(), "ja");
    }

    #[test]
    fn resolve_follows_system_when_auto() {
        let languages = Languages::builtin();
        for (system, expected) in [
            ("ja-JP", "ja"),
            ("en_GB", "en"),
            ("fr-CA", "fr"),
            ("de-DE", "de"),
            ("it-IT", "it"),
            ("es-MX", "es"),
            ("ko-KR", "ko"),
            ("zh-TW", "zh-Hant"),
            ("zh-HK", "zh-Hant"),
            ("zh-Hant", "zh-Hant"),
            ("zh-CN", "zh-Hans"),
            ("zh-SG", "zh-Hans"),
            ("zh", "zh-Hans"),
        ] {
            assert_eq!(
                languages.resolve("auto", system).code(),
                expected,
                "system tag {system}"
            );
            assert_eq!(languages.resolve("", system).code(), expected);
        }
        assert_eq!(languages.resolve("", "").code(), "en");
        assert_eq!(languages.resolve("", "C").code(), "en");
        assert_eq!(languages.resolve("", "pt-BR").code(), "en");
    }

    #[test]
    fn external_files_add_languages_and_override_builtins() {
        let files = vec![
            (
                "pirate.toml".to_owned(),
                r#"
name = "Pirate"
[strings]
nav_window = "Porthole"
heading_window = "Porthole & Rigging"
"#
                .to_owned(),
            ),
            (
                "ja.toml".to_owned(),
                r#"
name = "日本語（カスタム）"
[strings]
nav_window = "窓"
"#
                .to_owned(),
            ),
        ];
        let (languages, warnings) = merge_files(files);
        assert!(warnings.is_empty(), "{warnings:?}");

        let pirate = languages.get("pirate").expect("file stem is the code");
        assert_eq!(pirate.name(), "Pirate");
        assert_eq!(pirate.tr(NAV_WINDOW), "Porthole");
        assert_eq!(pirate.tr(HEADING_WINDOW), "Porthole & Rigging");
        // Missing strings fall back to English.
        assert_eq!(pirate.tr(NAV_VIDEO), "Video");

        let japanese = languages.get("ja").expect("overridden built-in");
        assert_eq!(japanese.name(), "日本語（カスタム）");
        assert_eq!(japanese.tr(NAV_WINDOW), "窓");
        // Overriding one string does not lose the built-in translation of another key.
        assert_eq!(japanese.tr(NAV_VIDEO), "映像");
        // A different language still uses the plain built-in Japanese.
        let japanese_plain = Languages::builtin().get("ja").unwrap();
        assert_eq!(japanese_plain.name(), "日本語");
        let choices = languages.choices();
        assert_eq!(
            choices.iter().map(|c| c.code.as_str()).collect::<Vec<_>>(),
            ["en", "zh-Hans", "zh-Hant", "ja", "ko", "fr", "de", "it", "es", "pirate"]
        );
    }

    #[test]
    fn external_file_can_override_english_and_keep_the_rest() {
        let files = vec![(
            "en.toml".to_owned(),
            r#"
name = "English"
[strings]
nav_window = "Viewport"
"#
            .to_owned(),
        )];
        let (languages, warnings) = merge_files(files);
        assert!(warnings.is_empty(), "{warnings:?}");
        let english = languages.get("en").unwrap();
        assert_eq!(english.tr(NAV_WINDOW), "Viewport");
        assert_eq!(english.tr(NAV_VIDEO), "Video");
        let german = languages.get("de").unwrap();
        assert_eq!(german.tr(NAV_VIDEO), "Bild");
    }

    #[test]
    fn explicit_code_in_file_is_used() {
        let files = vec![(
            "custom-name.toml".to_owned(),
            r#"
code = "pt-BR"
name = "Português"
[strings]
nav_window = "Janela"
"#
            .to_owned(),
        )];
        let (languages, warnings) = merge_files(files);
        assert!(warnings.is_empty(), "{warnings:?}");
        let portuguese = languages.get("pt-br").expect("explicit code");
        assert_eq!(portuguese.name(), "Português");
        assert_eq!(languages.resolve("", "pt-BR").code(), "pt-BR");
        assert_eq!(languages.resolve("", "pt-PT").code(), "pt-BR");
    }

    #[test]
    fn broken_files_are_reported_and_skipped() {
        let files = vec![
            (
                "bad.toml".to_owned(),
                "name = \"Bad\"\n[strings]\nunterminated = \"".to_owned(),
            ),
            (
                "unknown.toml".to_owned(),
                "[strings]\nfoo = \"bar\"\n".to_owned(),
            ),
            (
                "extra.toml".to_owned(),
                "name = \"Extra\"\ntypo = 1\n[strings]\n".to_owned(),
            ),
            (
                "keys.toml".to_owned(),
                "name = \"Keys\"\n[strings]\nnot_a_key = \"x\"\n".to_owned(),
            ),
        ];
        let (languages, warnings) = merge_files(files);
        assert!(languages.get("bad").is_none());
        assert!(languages.get("unknown").is_none());
        assert!(languages.get("extra").is_none());
        assert!(languages.get("keys").is_some());
        assert!(warnings.iter().any(|w| w.contains("bad.toml")));
        assert!(warnings
            .iter()
            .any(|w| w.contains("unknown.toml") && w.contains("name")));
        assert!(warnings
            .iter()
            .any(|w| w.contains("extra.toml") && w.contains("typo")));
        assert!(warnings
            .iter()
            .any(|w| w.contains("keys.toml") && w.contains("not_a_key")));
    }

    #[test]
    fn duplicate_external_codes_warn_and_the_last_file_wins() {
        let files = vec![
            (
                "b.toml".to_owned(),
                "code = \"xx\"\nname = \"Second\"\n[strings]\nnav_window = \"Second\"\n".to_owned(),
            ),
            (
                "a.toml".to_owned(),
                "code = \"xx\"\nname = \"First\"\n[strings]\nnav_window = \"First\"\n".to_owned(),
            ),
        ];
        let (languages, warnings) = merge_files(files);
        let language = languages.get("xx").unwrap();
        assert_eq!(language.name(), "Second");
        assert_eq!(language.tr(NAV_WINDOW), "Second");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("b.toml"));
    }

    #[test]
    fn load_dir_reads_only_toml_files_and_tolerates_a_missing_folder() {
        let unique = format!(
            "mirai-host-ui-lang-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let dir: PathBuf = std::env::temp_dir().join(unique);
        let (missing, warnings) = Languages::load_dir(&dir);
        assert!(warnings.is_empty());
        assert_eq!(missing.choices().len(), BUILTINS.len());

        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("Added.toml"),
            "name = \"Added\"\n[strings]\nnav_video = \"Movies\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("notes.txt"), "name = \"Ignored\"\n").unwrap();
        let (languages, warnings) = Languages::load_dir(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        let added = languages.get("Added").unwrap();
        assert_eq!(added.tr(NAV_VIDEO), "Movies");
        assert!(languages.get("notes").is_none());
    }

    #[test]
    fn format_replaces_named_placeholders() {
        let english = builtin("en");
        let text = english.format(
            RENDER_SCALE_SIZES,
            &[
                ("top_w", "400"),
                ("top_h", "240"),
                ("bottom_w", "320"),
                ("bottom_h", "240"),
            ],
        );
        assert_eq!(text, "Top 400 × 240    ·    Bottom 320 × 240");
    }
}
