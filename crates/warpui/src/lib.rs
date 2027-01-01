pub mod browser;
pub mod fonts;
pub mod platform;
pub mod rendering;
pub mod windowing;

// Re-export everything from the core crate.
pub use warpui_core::*;

mod ui_locale {
    use std::sync::{OnceLock, RwLock};

    static UI_LOCALE: OnceLock<RwLock<String>> = OnceLock::new();

    fn locale_cell() -> &'static RwLock<String> {
        UI_LOCALE.get_or_init(|| RwLock::new("en-US".to_owned()))
    }

    pub fn set_ui_locale(locale: impl Into<String>) {
        let locale = locale.into();
        if !locale.is_empty() {
            *locale_cell().write().expect("UI locale lock poisoned") = locale;
        }
    }

    pub fn current_ui_locale() -> String {
        locale_cell()
            .read()
            .expect("UI locale lock poisoned")
            .clone()
    }
}

pub use ui_locale::{current_ui_locale, set_ui_locale};
