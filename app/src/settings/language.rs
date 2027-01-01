use enum_iterator::Sequence;
use serde::{Deserialize, Serialize};
use settings::macros::define_settings_group;
use settings::{SupportedPlatforms, SyncToCloud};

#[derive(
    Default,
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    Sequence,
    schemars::JsonSchema,
    settings_value::SettingsValue,
)]
#[schemars(
    description = "The language used in Warp's user interface.",
    rename_all = "snake_case"
)]
pub enum Language {
    #[default]
    #[schemars(description = "System default")]
    System,
    #[schemars(description = "English")]
    English,
    #[schemars(description = "Simplified Chinese")]
    SimplifiedChinese,
}

impl Language {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::System => "System default",
            Self::English => "English",
            Self::SimplifiedChinese => "简体中文",
        }
    }

    pub fn to_locale_str(self) -> Option<&'static str> {
        match self {
            Self::System => None,
            Self::English => Some("en"),
            Self::SimplifiedChinese => Some("zh-CN"),
        }
    }
}

impl std::fmt::Display for Language {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.display_name())
    }
}

define_settings_group!(LanguageSettings, settings: [
    language: LanguageState {
        type: Language,
        default: Language::System,
        supported_platforms: SupportedPlatforms::DESKTOP,
        sync_to_cloud: SyncToCloud::Never,
        surface: settings::SettingSurfaces::GUI,
        private: false,
        storage_key: "Language",
        toml_path: "appearance.language",
        description: "The language used in Warp's user interface. Falls back to English when a translation is missing.",
    },
]);
