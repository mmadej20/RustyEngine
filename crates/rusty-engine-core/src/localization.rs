use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppLanguage {
    En,
    Cs,
    De,
    Pl,
    Uk,
}

impl AppLanguage {
    pub const ALL: [AppLanguage; 5] = [Self::En, Self::Cs, Self::De, Self::Pl, Self::Uk];

    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Cs => "cs",
            Self::De => "de",
            Self::Pl => "pl",
            Self::Uk => "uk",
        }
    }

    pub fn native_name(self) -> &'static str {
        match self {
            Self::En => "English",
            Self::Cs => "Čeština",
            Self::De => "Deutsch",
            Self::Pl => "Polski",
            Self::Uk => "Українська",
        }
    }

    pub fn parse_opt(code: Option<&str>) -> Option<Self> {
        let raw = code?.trim().to_ascii_lowercase();
        let prefix = raw.split(['-', '_']).next().unwrap_or("");
        match prefix {
            "en" => Some(Self::En),
            "cs" | "cz" => Some(Self::Cs),
            "de" => Some(Self::De),
            "pl" => Some(Self::Pl),
            "uk" | "ua" => Some(Self::Uk),
            _ => None,
        }
    }

    pub fn normalize(code: Option<&str>) -> Option<String> {
        Self::parse_opt(code).map(|l| l.code().to_string())
    }

    pub fn resolve(code: Option<&str>) -> Self {
        Self::parse_opt(code).unwrap_or_else(Self::system_default)
    }

    pub fn system_default() -> Self {
        #[cfg(windows)]
        {
            unsafe extern "system" {
                fn GetUserDefaultLocaleName(lp_locale_name: *mut u16, cch_locale_name: i32) -> i32;
            }
            let mut buf = [0u16; 85];
            // SAFETY: buf is a valid writable UTF-16 buffer of length 85 (LOCALE_NAME_MAX_LENGTH).
            let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
            if len > 1 {
                let s = String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]);
                if let Some(lang) = Self::parse_opt(Some(&s)) {
                    return lang;
                }
            }
        }
        for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(val) = std::env::var(var)
                && let Some(lang) = Self::parse_opt(Some(&val))
            {
                return lang;
            }
        }
        Self::En
    }
}

static EN_MAP: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../locales/en.json")).expect("valid en.json")
});
static CS_MAP: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../locales/cs.json")).expect("valid cs.json")
});
static DE_MAP: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../locales/de.json")).expect("valid de.json")
});
static PL_MAP: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../locales/pl.json")).expect("valid pl.json")
});
static UK_MAP: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../locales/uk.json")).expect("valid uk.json")
});

static ACTIVE_LANG: LazyLock<RwLock<AppLanguage>> =
    LazyLock::new(|| RwLock::new(AppLanguage::system_default()));

pub struct Localizer;

impl Localizer {
    pub fn current_language() -> AppLanguage {
        *ACTIVE_LANG.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_language(lang: AppLanguage) {
        if let Ok(mut guard) = ACTIVE_LANG.write() {
            *guard = lang;
        }
    }

    pub fn set_language_opt(code: Option<&str>) {
        Self::set_language(AppLanguage::resolve(code));
    }

    pub fn map_for(lang: AppLanguage) -> &'static HashMap<String, String> {
        match lang {
            AppLanguage::En => &EN_MAP,
            AppLanguage::Cs => &CS_MAP,
            AppLanguage::De => &DE_MAP,
            AppLanguage::Pl => &PL_MAP,
            AppLanguage::Uk => &UK_MAP,
        }
    }

    pub fn get_in(key: &str, lang: AppLanguage) -> String {
        Self::map_for(lang)
            .get(key)
            .or_else(|| EN_MAP.get(key))
            .cloned()
            .unwrap_or_else(|| key.to_string())
    }

    pub fn get(key: &str) -> String {
        Self::get_in(key, Self::current_language())
    }

    pub fn format(key: &str, args: &[&str]) -> String {
        let mut out = Self::get(key);
        for (idx, val) in args.iter().enumerate() {
            let token = format!("{{{idx}}}");
            out = out.replace(&token, val);
        }
        out
    }
}

pub struct ScreenNames;

impl ScreenNames {
    pub const CPU_GPU: &'static str = "CpuGpu";
    pub const RAM_NETWORK: &'static str = "RamNetwork";
    pub const CPU_GRAPH: &'static str = "CpuGraph";
    pub const CLOCK_DATE: &'static str = "ClockDate";
    pub const CPU_GPU_CLASSIC: &'static str = "CpuGpuClassic";
    pub const GRID_2X2: &'static str = "Grid2x2";
    pub const LOAD_BARS: &'static str = "LoadBars";
    pub const GPU_GRAPH: &'static str = "GpuGraph";
    pub const PERIPHERALS: &'static str = "Peripherals";

    pub const ALL_KEYS: [&'static str; 9] = [
        Self::CPU_GPU,
        Self::RAM_NETWORK,
        Self::CPU_GRAPH,
        Self::CLOCK_DATE,
        Self::CPU_GPU_CLASSIC,
        Self::GRID_2X2,
        Self::LOAD_BARS,
        Self::GPU_GRAPH,
        Self::PERIPHERALS,
    ];

    pub fn resource_key(key: &str) -> String {
        format!("ScreenName_{key}")
    }

    pub fn get(key: &str) -> String {
        Localizer::get(&Self::resource_key(key))
    }

    pub fn get_in(key: &str, lang: AppLanguage) -> String {
        Localizer::get_in(&Self::resource_key(key), lang)
    }

    /// Names that an earlier version gave to the peripherals screen.
    const FORMER_PERIPHERALS: [&'static str; 4] = [
        "Peripherals Battery",
        "Peripherie-Akkus",
        "Bateria peryferiów",
        "Батарея периферії",
    ];

    pub fn is_former(key: &str, name: &str) -> bool {
        key == Self::PERIPHERALS && Self::FORMER_PERIPHERALS.contains(&name)
    }

    pub fn is_built_in(key: &str, name: &str) -> bool {
        Self::ALL_KEYS.contains(&key)
            && (AppLanguage::ALL
                .iter()
                .any(|&lang| Self::get_in(key, lang) == name)
                || Self::is_former(key, name))
    }

    pub fn find_legacy_key(name: &str) -> Option<String> {
        Self::ALL_KEYS
            .iter()
            .find(|&&key| Self::get_in(key, AppLanguage::Pl) == name)
            .map(|&k| k.to_string())
    }
}
