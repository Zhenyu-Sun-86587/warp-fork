//! Fluent-based localization for the desktop application.
//!
//! Locale resources are embedded in the application and loaded through a single
//! language loader. English is always loaded as the fallback bundle, so an
//! incomplete translation never prevents the UI from rendering.

#[cfg(not(target_os = "macos"))]
use i18n_embed::DesktopLanguageRequester;
use i18n_embed::{
    LanguageLoader,
    fluent::{FluentLanguageLoader, fluent_language_loader},
};
use rust_embed::RustEmbed;
use std::sync::OnceLock;
use unic_langid::LanguageIdentifier;

#[derive(RustEmbed)]
#[folder = "i18n/"]
struct Localizations;

static LANGUAGE_LOADER: OnceLock<FluentLanguageLoader> = OnceLock::new();

/// Initializes localization before any UI or font state is created.
pub fn init(override_locale: Option<&str>) {
    if LANGUAGE_LOADER.get().is_some() {
        return;
    }

    let loader = fluent_language_loader!();
    if let Err(error) = loader.load_fallback_language(&Localizations) {
        log::error!("[i18n] failed to load the English fallback bundle: {error}");
    }

    let requested = match override_locale {
        Some(locale) => match locale.parse::<LanguageIdentifier>() {
            Ok(locale) => vec![locale],
            Err(error) => {
                log::warn!(
                    "[i18n] invalid locale override {locale:?}: {error}, using the system locale"
                );
                system_requested_languages()
            }
        },
        None => system_requested_languages(),
    };

    if let Err(error) = i18n_embed::select(&loader, &Localizations, &requested) {
        log::warn!("[i18n] failed to select a locale: {error}, using English");
    }

    // Interpolation isolation characters are invisible in the pixel and cell
    // renderers, but they affect width measurement and copied text.
    loader.set_use_isolating(false);

    log::info!(
        "[i18n] initialized with languages {:?}, fallback {}",
        loader.current_languages(),
        loader.fallback_language()
    );

    propagate_ui_locale(&loader);
    let _ = LANGUAGE_LOADER.set(loader);
}

/// Returns the active loader for callers that need to inspect the resolved locale.
pub fn loader() -> Option<&'static FluentLanguageLoader> {
    LANGUAGE_LOADER.get()
}

/// Switches the resource loader to a BCP-47 locale.
pub fn set_locale(locale: &str) {
    let Some(loader) = LANGUAGE_LOADER.get() else {
        log::warn!("[i18n] set_locale({locale:?}) called before init");
        return;
    };

    let locale = match locale.parse::<LanguageIdentifier>() {
        Ok(locale) => locale,
        Err(error) => {
            log::warn!("[i18n] invalid locale {locale:?}: {error}");
            return;
        }
    };

    let locale_name = locale.to_string();
    if let Err(error) = loader.load_languages(&Localizations, &[locale]) {
        log::warn!("[i18n] failed to switch to {locale_name}: {error}");
        return;
    }

    loader.set_use_isolating(false);
    propagate_ui_locale(loader);
}

/// Resets the loader to the platform-preferred language.
pub fn reset_to_system_locale() {
    let Some(loader) = LANGUAGE_LOADER.get() else {
        return;
    };

    if let Err(error) = i18n_embed::select(loader, &Localizations, &system_requested_languages()) {
        log::warn!("[i18n] failed to reset to the system locale: {error}");
    }
    loader.set_use_isolating(false);
    propagate_ui_locale(loader);
}

fn propagate_ui_locale(loader: &FluentLanguageLoader) {
    if let Some(locale) = loader.current_languages().first() {
        warpui::set_ui_locale(locale.to_string());
    }
}

fn system_requested_languages() -> Vec<LanguageIdentifier> {
    if let Ok(locale) = std::env::var("WARP_LANG")
        && let Ok(locale) = locale.parse::<LanguageIdentifier>()
    {
        return vec![locale];
    }

    #[cfg(target_os = "macos")]
    {
        return macos_requested_languages();
    }

    #[cfg(not(target_os = "macos"))]
    {
        let requested = DesktopLanguageRequester::requested_languages();
        if requested.is_empty() {
            vec![fallback_language()]
        } else {
            requested
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_requested_languages() -> Vec<LanguageIdentifier> {
    use objc::{class, msg_send, runtime::Object, sel, sel_impl};
    use warpui::platform::mac::utils::nsstring_as_str;

    unsafe {
        let locale_class = class!(NSLocale);
        let preferred_languages: *const Object = msg_send![locale_class, preferredLanguages];
        let count: usize = msg_send![preferred_languages, count];
        let mut requested = Vec::with_capacity(count);

        for index in 0..count {
            let language: *const Object = msg_send![preferred_languages, objectAtIndex: index];
            if let Ok(language) = nsstring_as_str(language)
                && let Ok(language) = language.parse::<LanguageIdentifier>()
            {
                requested.push(language);
            }
        }

        if requested.is_empty() {
            vec![fallback_language()]
        } else {
            requested
        }
    }
}

fn fallback_language() -> LanguageIdentifier {
    "en".parse().expect("en is a valid language identifier")
}

/// Resolves a message key and returns an owned string for UI elements.
#[macro_export]
macro_rules! t {
    ($message_id:literal $(,)?) => {{
        match $crate::i18n::loader() {
            Some(loader) => ::i18n_embed_fl::fl!(loader, $message_id),
            None => {
                log::warn!("[i18n] translation requested before initialization: {}", $message_id);
                String::from($message_id)
            }
        }
    }};
    ($message_id:literal, $($args:tt)*) => {{
        match $crate::i18n::loader() {
            Some(loader) => ::i18n_embed_fl::fl!(loader, $message_id, $($args)*),
            None => {
                log::warn!("[i18n] translation requested before initialization: {}", $message_id);
                String::from($message_id)
            }
        }
    }};
}

/// Resolves a translated message with positional arguments.
///
/// This keeps existing `format!("...", value)` call sites easy to migrate
/// while Fluent resources use stable named placeholders (`arg0`, `arg1`, ...).
#[macro_export]
macro_rules! tf {
    ($message_id:literal, $arg0:expr $(,)?) => {
        $crate::t!($message_id, arg0 = $arg0.to_string())
    };
    ($message_id:literal, $arg0:expr, $arg1:expr $(,)?) => {
        $crate::t!(
            $message_id,
            arg0 = $arg0.to_string(),
            arg1 = $arg1.to_string()
        )
    };
    ($message_id:literal, $arg0:expr, $arg1:expr, $arg2:expr $(,)?) => {
        $crate::t!(
            $message_id,
            arg0 = $arg0.to_string(),
            arg1 = $arg1.to_string(),
            arg2 = $arg2.to_string()
        )
    };
}

/// Resolves a translation for an API that requires a static string.
/// Use this only during one-time initialization such as `LazyLock` construction.
#[macro_export]
macro_rules! t_static {
    ($message_id:literal $(,)?) => {{
        let text: String = $crate::t!($message_id);
        &*Box::leak(text.into_boxed_str())
    }};
}

/// Returns a translated message when the loader is ready and falls back to the supplied text.
pub fn t_or(message_id: &str, fallback: &str) -> String {
    match LANGUAGE_LOADER.get() {
        Some(loader) if loader.has(message_id) => loader.get(message_id),
        _ => fallback.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{Localizations, fallback_language, system_requested_languages};

    fn resource_keys(locale: &str) -> (BTreeSet<String>, Vec<String>) {
        let prefix = format!("{locale}/");
        let mut keys = BTreeSet::new();
        let mut duplicates = Vec::new();

        for path in Localizations::iter() {
            let path: &str = path.as_ref();
            if !path.starts_with(&prefix) || !path.ends_with(".ftl") {
                continue;
            }
            let resource = Localizations::get(path).expect("embedded localization resource");
            let source = std::str::from_utf8(resource.data.as_ref()).expect("UTF-8 FTL resource");
            for line in source.lines() {
                if line.starts_with(char::is_whitespace) || line.starts_with('#') {
                    continue;
                }
                let Some((id, _)) = line.split_once('=') else {
                    continue;
                };
                let id = id.trim();
                if id.is_empty()
                    || !id.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
                {
                    continue;
                }
                if !keys.insert(id.to_owned()) {
                    duplicates.push(id.to_owned());
                }
            }
        }

        (keys, duplicates)
    }

    fn rust_files(directory: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(directory).expect("read Rust source directory") {
            let path = entry.expect("read Rust source entry").path();
            if path.is_dir() {
                rust_files(&path, files);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                if !name.ends_with("_tests.rs") && !name.ends_with("_test.rs") {
                    files.push(path);
                }
            }
        }
    }

    fn source_translation_keys() -> BTreeSet<String> {
        let mut files = Vec::new();
        rust_files(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src").as_path(),
            &mut files,
        );
        let mut keys = BTreeSet::new();

        for path in files {
            let source = fs::read_to_string(path).expect("read Rust source");
            for macro_name in ["crate::t!(", "crate::t_static!("] {
                let mut remainder = source.as_str();
                while let Some(start) = remainder.find(macro_name) {
                    remainder = &remainder[start + macro_name.len()..];
                    let remainder_without_space = remainder.trim_start();
                    let Some(remainder_without_quote) = remainder_without_space.strip_prefix('"')
                    else {
                        continue;
                    };
                    let Some(end) = remainder_without_quote.find('"') else {
                        continue;
                    };
                    let key = &remainder_without_quote[..end];
                    if key.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    }) {
                        keys.insert(key.to_owned());
                    }
                    remainder = &remainder_without_quote[end + 1..];
                }
            }
        }

        keys
    }

    #[test]
    fn fallback_language_is_english() {
        assert_eq!(fallback_language().to_string(), "en");
    }

    #[test]
    fn system_locale_always_has_a_fallback() {
        assert!(!system_requested_languages().is_empty());
    }

    #[test]
    fn locale_resources_have_matching_unique_keys() {
        let (english, english_duplicates) = resource_keys("en");
        let (chinese, chinese_duplicates) = resource_keys("zh-CN");
        assert!(
            english_duplicates.is_empty(),
            "duplicate English keys: {english_duplicates:?}"
        );
        assert!(
            chinese_duplicates.is_empty(),
            "duplicate Chinese keys: {chinese_duplicates:?}"
        );
        assert_eq!(english, chinese, "English and Chinese key sets differ");
    }

    #[test]
    fn every_literal_translation_reference_has_a_resource() {
        let (english, _) = resource_keys("en");
        let missing: Vec<_> = source_translation_keys()
            .difference(&english)
            .cloned()
            .collect();
        assert!(
            missing.is_empty(),
            "translation references without resources: {missing:?}"
        );
    }
}
