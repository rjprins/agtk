use serde::{Deserialize, Serialize};

pub const DEFAULT_UI_FONT_SIZE: u8 = 13;
pub const MIN_UI_FONT_SIZE: u8 = 9;
pub const MAX_UI_FONT_SIZE: u8 = 24;
pub const DEFAULT_VIEWER_FONT_SIZE: u8 = 11;
pub const MIN_VIEWER_FONT_SIZE: u8 = 8;
pub const MAX_VIEWER_FONT_SIZE: u8 = 48;
pub const MIN_READER_FONT_SIZE: u8 = 9;
pub const MAX_READER_FONT_SIZE: u8 = 32;
/// The point sizes a terminal font can be scrolled to.
pub const MIN_TERMINAL_FONT_SIZE: u8 = 6;
pub const MAX_TERMINAL_FONT_SIZE: u8 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeKey {
    Neutral,
    NeutralLight,
    Dracula,
    TokyoNight,
    SolarizedDark,
    SolarizedLight,
    Light,
}

impl ThemeKey {
    pub const ALL: [Self; 7] = [
        Self::Neutral,
        Self::NeutralLight,
        Self::Dracula,
        Self::TokyoNight,
        Self::SolarizedDark,
        Self::SolarizedLight,
        Self::Light,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Neutral => "neutral",
            Self::NeutralLight => "neutral-light",
            Self::Dracula => "dracula",
            Self::TokyoNight => "tokyo-night",
            Self::SolarizedDark => "solarized-dark",
            Self::SolarizedLight => "solarized-light",
            Self::Light => "light",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearancePreferences {
    pub theme: ThemeKey,
    pub follow_system: bool,
    pub font: String,
    #[serde(default = "default_ui_font_size")]
    pub ui_font_size: u8,
    /// The text size of the reader view and the ask panel, on the scale of
    /// `ui_font_size`. None in settings from before the reader had its own: it
    /// starts at the UI size.
    #[serde(default)]
    pub reader_font_size: Option<u8>,
    #[serde(default = "default_viewer_font_size")]
    pub viewer_font_size: u8,
    /// The point size of the terminal in the pinned session's panel. None
    /// until it is set: the panel then uses the size in `font`.
    #[serde(default)]
    pub pinned_font_size: Option<u8>,
}

impl Default for AppearancePreferences {
    fn default() -> Self {
        Self {
            theme: ThemeKey::Neutral,
            follow_system: true,
            font: "Monospace 11".to_owned(),
            ui_font_size: DEFAULT_UI_FONT_SIZE,
            reader_font_size: None,
            viewer_font_size: DEFAULT_VIEWER_FONT_SIZE,
            pinned_font_size: None,
        }
    }
}

impl AppearancePreferences {
    /// The reader's text size.
    #[must_use]
    pub fn reader_size(&self) -> u8 {
        self.reader_font_size.unwrap_or(self.ui_font_size)
    }

    /// Gives the reader a size of its own, so the UI size no longer moves it.
    #[must_use]
    pub fn with_own_reader_size(mut self) -> Self {
        self.reader_font_size = Some(self.reader_size());
        self
    }
}

const fn default_ui_font_size() -> u8 {
    DEFAULT_UI_FONT_SIZE
}

const fn default_viewer_font_size() -> u8 {
    DEFAULT_VIEWER_FONT_SIZE
}

pub const fn clamp_ui_font_size(size: u8) -> u8 {
    if size < MIN_UI_FONT_SIZE {
        MIN_UI_FONT_SIZE
    } else if size > MAX_UI_FONT_SIZE {
        MAX_UI_FONT_SIZE
    } else {
        size
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub key: ThemeKey,
    pub name: &'static str,
    pub is_dark: bool,
    /// The colors of the window around the terminals, or None to keep
    /// libadwaita's own colors and the desktop's accent color.
    pub chrome: Option<ChromePalette>,
    pub terminal: TerminalPalette,
}

#[derive(Debug, Clone, Copy)]
pub struct ChromePalette {
    pub background: &'static str,
    pub panel: &'static str,
    pub text: &'static str,
    pub accent: &'static str,
    pub danger: &'static str,
    pub ready: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct TerminalPalette {
    pub background: &'static str,
    pub foreground: &'static str,
    pub cursor: &'static str,
    pub selection: &'static str,
    pub ansi: [&'static str; 16],
}

pub const fn theme(key: ThemeKey) -> &'static Theme {
    match key {
        ThemeKey::Neutral => &NEUTRAL,
        ThemeKey::NeutralLight => &NEUTRAL_LIGHT,
        ThemeKey::Dracula => &DRACULA,
        ThemeKey::TokyoNight => &TOKYO_NIGHT,
        ThemeKey::SolarizedDark => &SOLARIZED_DARK,
        ThemeKey::SolarizedLight => &SOLARIZED_LIGHT,
        ThemeKey::Light => &LIGHT,
    }
}

pub const fn resolve_system_theme(key: ThemeKey, prefers_dark: bool) -> ThemeKey {
    let dark = match key {
        ThemeKey::NeutralLight => ThemeKey::Neutral,
        ThemeKey::SolarizedLight => ThemeKey::SolarizedDark,
        other => other,
    };
    if prefers_dark {
        dark
    } else {
        match dark {
            ThemeKey::Neutral => ThemeKey::NeutralLight,
            ThemeKey::Dracula | ThemeKey::TokyoNight => ThemeKey::Light,
            ThemeKey::SolarizedDark => ThemeKey::SolarizedLight,
            other => other,
        }
    }
}

/// Whether the window must be dark (`Some(true)`) or light (`Some(false)`)
/// for this theme, or None when it follows the desktop's light or dark style.
pub const fn forced_darkness(key: ThemeKey, follow_system: bool) -> Option<bool> {
    if !follow_system {
        return Some(theme(key).is_dark);
    }
    let in_dark = theme(resolve_system_theme(key, true)).is_dark;
    let in_light = theme(resolve_system_theme(key, false)).is_dark;
    if in_dark == in_light {
        Some(in_dark)
    } else {
        None
    }
}

const NEUTRAL: Theme = Theme {
    key: ThemeKey::Neutral,
    name: "Neutral",
    is_dark: true,
    // Neutral is libadwaita's own look.
    chrome: None,
    terminal: TerminalPalette {
        background: "#2d2d2d",
        foreground: "#d4d4d4",
        cursor: "#3b82f6",
        selection: "rgba(59,130,246,0.35)",
        ansi: [
            "#1f1f1f", "#f87171", "#4ade80", "#fbbf24", "#60a5fa", "#c084fc", "#22d3ee", "#d4d4d4",
            "#6b7280", "#fca5a5", "#86efac", "#fde047", "#93c5fd", "#d8b4fe", "#67e8f9", "#ffffff",
        ],
    },
};

const NEUTRAL_LIGHT: Theme = Theme {
    key: ThemeKey::NeutralLight,
    name: "Neutral Light",
    is_dark: false,
    // Neutral is libadwaita's own look.
    chrome: None,
    terminal: TerminalPalette {
        background: "#fafafa",
        foreground: "#171717",
        cursor: "#2563eb",
        selection: "rgba(37,99,235,0.20)",
        ansi: [
            "#171717", "#dc2626", "#16a34a", "#ca8a04", "#2563eb", "#9333ea", "#0891b2", "#f5f5f5",
            "#737373", "#ef4444", "#22c55e", "#eab308", "#3b82f6", "#a855f7", "#06b6d4", "#ffffff",
        ],
    },
};

const DRACULA: Theme = Theme {
    key: ThemeKey::Dracula,
    name: "Dracula",
    is_dark: true,
    chrome: Some(ChromePalette {
        background: "#0b0e14",
        panel: "#101626",
        text: "#e7ecff",
        accent: "#ffcc66",
        danger: "#ff5f87",
        ready: "#5fd18c",
    }),
    terminal: TerminalPalette {
        background: "#0b0e14",
        foreground: "#e7ecff",
        cursor: "#ffcc66",
        selection: "rgba(255,204,102,0.25)",
        ansi: [
            "#21222c", "#ff5555", "#50fa7b", "#f1fa8c", "#bd93f9", "#ff79c6", "#8be9fd", "#f8f8f2",
            "#6272a4", "#ff6e6e", "#69ff94", "#ffffa5", "#d6acff", "#ff92df", "#a4ffff", "#ffffff",
        ],
    },
};

const TOKYO_NIGHT: Theme = Theme {
    key: ThemeKey::TokyoNight,
    name: "Tokyo Night",
    is_dark: true,
    chrome: Some(ChromePalette {
        background: "#1a1b26",
        panel: "#16161e",
        text: "#c0caf5",
        accent: "#7aa2f7",
        danger: "#f7768e",
        ready: "#9ece6a",
    }),
    terminal: TerminalPalette {
        background: "#1a1b26",
        foreground: "#c0caf5",
        cursor: "#7aa2f7",
        selection: "rgba(122,162,247,0.25)",
        ansi: [
            "#15161e", "#f7768e", "#9ece6a", "#e0af68", "#7aa2f7", "#bb9af7", "#7dcfff", "#a9b1d6",
            "#414868", "#f7768e", "#9ece6a", "#e0af68", "#7aa2f7", "#bb9af7", "#7dcfff", "#c0caf5",
        ],
    },
};

const SOLARIZED_DARK: Theme = Theme {
    key: ThemeKey::SolarizedDark,
    name: "Solarized Dark",
    is_dark: true,
    chrome: Some(ChromePalette {
        background: "#002b36",
        panel: "#073642",
        text: "#839496",
        accent: "#b58900",
        danger: "#dc322f",
        ready: "#859900",
    }),
    terminal: TerminalPalette {
        background: "#002b36",
        foreground: "#839496",
        cursor: "#b58900",
        selection: "rgba(181,137,0,0.25)",
        ansi: [
            "#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198", "#eee8d5",
            "#586e75", "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1", "#fdf6e3",
        ],
    },
};

const SOLARIZED_LIGHT: Theme = Theme {
    key: ThemeKey::SolarizedLight,
    name: "Solarized Light",
    is_dark: false,
    chrome: Some(ChromePalette {
        background: "#fdf6e3",
        panel: "#eee8d5",
        text: "#657b83",
        accent: "#b58900",
        danger: "#dc322f",
        ready: "#859900",
    }),
    terminal: TerminalPalette {
        background: "#fdf6e3",
        foreground: "#657b83",
        cursor: "#b58900",
        selection: "rgba(181,137,0,0.20)",
        ansi: [
            "#073642", "#dc322f", "#859900", "#b58900", "#268bd2", "#d33682", "#2aa198", "#eee8d5",
            "#586e75", "#cb4b16", "#586e75", "#657b83", "#839496", "#6c71c4", "#93a1a1", "#fdf6e3",
        ],
    },
};

const LIGHT: Theme = Theme {
    key: ThemeKey::Light,
    name: "Light",
    is_dark: false,
    chrome: Some(ChromePalette {
        background: "#ffffff",
        panel: "#f5f5f5",
        text: "#24292e",
        accent: "#0366d6",
        danger: "#d73a49",
        ready: "#28a745",
    }),
    terminal: TerminalPalette {
        background: "#ffffff",
        foreground: "#24292e",
        cursor: "#0366d6",
        selection: "rgba(3,102,214,0.20)",
        ansi: [
            "#24292e", "#d73a49", "#28a745", "#dbab09", "#0366d6", "#5a32a3", "#0598bc", "#e1e4e8",
            "#6a737d", "#cb2431", "#22863a", "#b08800", "#005cc5", "#5a32a3", "#3192aa", "#fafbfc",
        ],
    },
};
