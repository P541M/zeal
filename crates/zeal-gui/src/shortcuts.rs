//! Shortcuts that work in every input except the terminal, and the movement keys, of the
//! `[keybindings] preset` with the changes of the user from `[keybindings.bindings]`.

use crate::palette::PaletteAction;
use std::collections::BTreeMap;

/// `[keybindings] preset`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Preset {
    #[default]
    Standard,
    Vim,
    Emacs,
}

impl Preset {
    /// A name this version does not know is the standard preset.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name {
            "vim" => Self::Vim,
            "emacs" => Self::Emacs,
            _ => Self::Standard,
        }
    }

    /// What each movement is called on the settings page, and its keys.
    #[must_use]
    pub const fn movement_keys(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Standard => &[],
            Self::Vim => &[
                ("Down / up", "J / K"),
                ("Page down / up", "Ctrl+D / Ctrl+U"),
                ("First / last", "G / Shift+G"),
            ],
            Self::Emacs => &[
                ("Down / up", "Ctrl+N / Ctrl+P"),
                ("Page down / up", "Ctrl+V / Alt+V"),
                ("First / last", "Alt+< / Alt+>"),
            ],
        }
    }
}

/// Movement in the conversation and on a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Movement {
    Down,
    Up,
    PageDown,
    PageUp,
    First,
    Last,
}

/// What a key moves. Only for places where no text can be typed.
#[must_use]
pub fn movement_for(
    preset: Preset,
    key: &str,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> Option<Movement> {
    let key = key.to_lowercase();
    match (preset, ctrl, alt, key.as_str()) {
        (Preset::Vim, false, false, "j") if !shift => Some(Movement::Down),
        (Preset::Vim, false, false, "k") if !shift => Some(Movement::Up),
        (Preset::Vim, false, false, "g") if !shift => Some(Movement::First),
        (Preset::Vim, false, false, "g") => Some(Movement::Last),
        (Preset::Vim, true, false, "d") if !shift => Some(Movement::PageDown),
        (Preset::Vim, true, false, "u") if !shift => Some(Movement::PageUp),
        (Preset::Emacs, true, false, "n") if !shift => Some(Movement::Down),
        (Preset::Emacs, true, false, "p") if !shift => Some(Movement::Up),
        (Preset::Emacs, true, false, "v") if !shift => Some(Movement::PageDown),
        (Preset::Emacs, false, true, "v") => Some(Movement::PageUp),
        // Some layouts report the unshifted key together with Shift.
        (Preset::Emacs, false, true, "<") => Some(Movement::First),
        (Preset::Emacs, false, true, ",") if shift => Some(Movement::First),
        (Preset::Emacs, false, true, ">") => Some(Movement::Last),
        (Preset::Emacs, false, true, ".") if shift => Some(Movement::Last),
        _ => None,
    }
}

/// Pixels that the arrow keys and the movement by one scroll.
const LINE: f32 = 40.0;

/// The new scroll offset, which runs from 0 at the top to `-max` at the bottom.
#[must_use]
pub fn scrolled(offset: f32, max: f32, page: f32, movement: Movement) -> f32 {
    let to = match movement {
        Movement::Down => offset - LINE,
        Movement::Up => offset + LINE,
        Movement::PageDown => offset - page,
        Movement::PageUp => offset + page,
        Movement::First => 0.0,
        Movement::Last => -max,
    };
    to.clamp(-max.max(0.0), 0.0)
}

/// Action with a shortcut.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutAction {
    Settings,
    Palette,
    NewSession,
    LeftPane,
    RightPane,
    FocusMode,
}

impl ShortcutAction {
    pub const ALL: [Self; 6] = [
        Self::Settings,
        Self::Palette,
        Self::NewSession,
        Self::LeftPane,
        Self::RightPane,
        Self::FocusMode,
    ];

    /// Name in `[keybindings.bindings]`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::Palette => "palette",
            Self::NewSession => "new_session",
            Self::LeftPane => "left_pane",
            Self::RightPane => "right_pane",
            Self::FocusMode => "focus_mode",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Settings => "Open or close Settings",
            Self::Palette => "Command palette",
            Self::NewSession => "New session",
            Self::LeftPane => "Show or hide the left pane",
            Self::RightPane => "Show or hide the right pane",
            Self::FocusMode => "Focus mode",
        }
    }

    fn default_keys(self, preset: Preset) -> Keys {
        let (shift, key) = match (self, preset) {
            (Self::Settings, _) => (false, ","),
            (Self::FocusMode, _) => (true, "f"),
            (Self::Palette, Preset::Standard) => (false, "k"),
            (Self::Palette, Preset::Vim) => (false, "p"),
            (Self::Palette, Preset::Emacs) => (true, "x"),
            (Self::NewSession, Preset::Standard) => (false, "n"),
            (Self::NewSession, Preset::Vim) => (false, "t"),
            (Self::NewSession, Preset::Emacs) => (true, "n"),
            (Self::LeftPane, Preset::Standard) => (false, "b"),
            (Self::LeftPane, Preset::Vim) => (false, "h"),
            (Self::LeftPane, Preset::Emacs) => (true, "b"),
            (Self::RightPane, Preset::Standard) => (false, "j"),
            (Self::RightPane, Preset::Vim) => (false, "l"),
            (Self::RightPane, Preset::Emacs) => (true, "j"),
        };
        Keys {
            shift,
            key: key.to_string(),
        }
    }

    /// The shortcut that does the same as `action`.
    #[must_use]
    pub const fn for_palette(action: &PaletteAction) -> Option<Self> {
        match action {
            PaletteAction::OpenSettings => Some(Self::Settings),
            PaletteAction::NewSession => Some(Self::NewSession),
            PaletteAction::ToggleLeftPane => Some(Self::LeftPane),
            PaletteAction::ToggleRightPane => Some(Self::RightPane),
            PaletteAction::ToggleFocusMode => Some(Self::FocusMode),
            _ => None,
        }
    }
}

/// Keys pressed together with Ctrl or Cmd.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Keys {
    shift: bool,
    key: String,
}

impl Keys {
    fn parse(text: &str) -> Result<Self, &'static str> {
        const FORM: &str = "use the form ctrl+k or ctrl+shift+k";
        let lower = text.trim().to_lowercase();
        let mut parts: Vec<&str> = lower.split('+').map(str::trim).collect();
        let key = parts.pop().unwrap_or_default().to_string();
        let shift = parts.contains(&"shift");
        parts.retain(|part| *part != "shift");
        let is_single = key.chars().count() == 1 && !key.chars().any(char::is_whitespace);
        if !matches!(parts.as_slice(), ["ctrl" | "cmd"]) || !is_single {
            return Err(FORM);
        }
        if ["v", "s", "c"].contains(&key.as_str()) {
            return Err("these keys are used for copying, pasting and saving");
        }
        Ok(Self { shift, key })
    }

    fn label(&self) -> String {
        let shift = if self.shift { "Shift+" } else { "" };
        format!("Ctrl+{shift}{}", self.key.to_uppercase())
    }
}

/// The shortcuts in use, and the reasons why some entries of the user are not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcuts {
    preset: Preset,
    keys: [Keys; 6],
    problems: Vec<String>,
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self::of_preset(Preset::Standard)
    }
}

impl Shortcuts {
    fn of_preset(preset: Preset) -> Self {
        Self {
            preset,
            keys: ShortcutAction::ALL.map(|action| action.default_keys(preset)),
            problems: Vec::new(),
        }
    }

    /// Applies the entries of the user. An entry that cannot be used keeps the shortcut of
    /// the preset.
    #[must_use]
    pub fn from_config(preset: Preset, bindings: &BTreeMap<String, String>) -> Self {
        let mut result = Self::of_preset(preset);
        for (name, text) in bindings {
            let Some(index) = ShortcutAction::ALL
                .iter()
                .position(|action| action.name() == name)
            else {
                result
                    .problems
                    .push(format!("{name}: there is no such action"));
                continue;
            };
            match Keys::parse(text) {
                Ok(keys) => result.keys[index] = keys,
                Err(reason) => result.problems.push(format!("{name}: {reason}")),
            }
        }
        // Two actions with the same keys: the changed one gets its keys of the preset back.
        // That can collide with another changed one, so this repeats. The keys of a preset
        // never collide.
        while let Some((index, other)) = result.first_conflict() {
            let action = ShortcutAction::ALL[index];
            result.problems.push(format!(
                "{}: {} is already used for {}",
                action.name(),
                result.keys[index].label(),
                ShortcutAction::ALL[other].name()
            ));
            result.keys[index] = action.default_keys(preset);
        }
        result
    }

    /// A changed action whose keys another action has too, and that other action.
    fn first_conflict(&self) -> Option<(usize, usize)> {
        (0..self.keys.len()).find_map(|index| {
            if self.keys[index] == ShortcutAction::ALL[index].default_keys(self.preset) {
                return None;
            }
            (0..self.keys.len())
                .find(|other| *other != index && self.keys[*other] == self.keys[index])
                .map(|other| (index, other))
        })
    }

    #[must_use]
    pub const fn preset(&self) -> Preset {
        self.preset
    }

    /// The action for `key` pressed together with Ctrl or Cmd.
    #[must_use]
    pub fn action_for(&self, key: &str, shift: bool) -> Option<ShortcutAction> {
        let key = key.to_lowercase();
        self.keys
            .iter()
            .position(|keys| keys.shift == shift && keys.key == key)
            .map(|index| ShortcutAction::ALL[index])
    }

    #[must_use]
    pub fn label(&self, action: ShortcutAction) -> String {
        self.keys[action as usize].label()
    }

    #[must_use]
    pub fn problems(&self) -> &[String] {
        &self.problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(entries: &[(&str, &str)]) -> Shortcuts {
        let entries = entries
            .iter()
            .map(|(name, keys)| ((*name).to_string(), (*keys).to_string()));
        Shortcuts::from_config(Preset::Standard, &entries.collect())
    }

    #[test]
    fn a_changed_shortcut_replaces_the_default() {
        let shortcuts = with(&[("palette", "Ctrl+Shift+P"), ("settings", "cmd+k")]);
        assert_eq!(shortcuts.problems(), &[] as &[String]);
        assert_eq!(
            shortcuts.action_for("P", true),
            Some(ShortcutAction::Palette)
        );
        assert_eq!(
            shortcuts.action_for("k", false),
            Some(ShortcutAction::Settings)
        );
        assert_eq!(shortcuts.action_for(",", false), None);
        assert_eq!(shortcuts.label(ShortcutAction::Palette), "Ctrl+Shift+P");
    }

    #[test]
    fn swapped_shortcuts_work() {
        let shortcuts = with(&[("left_pane", "ctrl+j"), ("right_pane", "ctrl+b")]);
        assert!(shortcuts.problems().is_empty());
        assert_eq!(
            shortcuts.action_for("j", false),
            Some(ShortcutAction::LeftPane)
        );
    }

    #[test]
    fn entries_that_cannot_work_keep_the_default() {
        let shortcuts = with(&[
            ("palette", "ctrl+n"),
            ("settings", "x"),
            ("left_pane", "ctrl+v"),
            ("no_such_action", "ctrl+x"),
        ]);
        assert_eq!(shortcuts.problems().len(), 4);
        for action in ShortcutAction::ALL {
            assert_eq!(
                shortcuts.label(action),
                Shortcuts::default().label(action),
                "{action:?}"
            );
        }
    }

    const PRESETS: [Preset; 3] = [Preset::Standard, Preset::Vim, Preset::Emacs];

    fn of(preset: Preset, entries: &[(&str, &str)]) -> Shortcuts {
        let entries = entries
            .iter()
            .map(|(name, keys)| ((*name).to_string(), (*keys).to_string()));
        Shortcuts::from_config(preset, &entries.collect())
    }

    #[test]
    fn presets_have_the_documented_shortcuts() {
        let table = [
            (
                Preset::Standard,
                [
                    "Ctrl+,",
                    "Ctrl+K",
                    "Ctrl+N",
                    "Ctrl+B",
                    "Ctrl+J",
                    "Ctrl+Shift+F",
                ],
            ),
            (
                Preset::Vim,
                [
                    "Ctrl+,",
                    "Ctrl+P",
                    "Ctrl+T",
                    "Ctrl+H",
                    "Ctrl+L",
                    "Ctrl+Shift+F",
                ],
            ),
            (
                Preset::Emacs,
                [
                    "Ctrl+,",
                    "Ctrl+Shift+X",
                    "Ctrl+Shift+N",
                    "Ctrl+Shift+B",
                    "Ctrl+Shift+J",
                    "Ctrl+Shift+F",
                ],
            ),
        ];
        for (preset, labels) in table {
            let shortcuts = of(preset, &[]);
            assert_eq!(
                ShortcutAction::ALL.map(|action| shortcuts.label(action)),
                labels,
                "{preset:?}"
            );
        }
        assert_eq!(Preset::from_name("vim"), Preset::Vim);
        assert_eq!(Preset::from_name("emacs"), Preset::Emacs);
        assert_eq!(Preset::from_name("standard"), Preset::Standard);
        assert_eq!(Preset::from_name("nano"), Preset::Standard);
    }

    #[test]
    fn presets_never_use_reserved_keys_or_the_same_keys_twice() {
        for preset in PRESETS {
            let shortcuts = of(preset, &[]);
            assert!(shortcuts.problems().is_empty());
            let labels = ShortcutAction::ALL.map(|action| shortcuts.label(action));
            for (index, label) in labels.iter().enumerate() {
                assert!(!labels[index + 1..].contains(label), "{preset:?} {label}");
                // `Keys::parse` refuses reserved keys.
                assert!(Keys::parse(label).is_ok(), "{preset:?} {label}");
            }
            // No shortcut is also a movement key.
            for action in ShortcutAction::ALL {
                let keys = &shortcuts.keys[action as usize];
                assert_eq!(
                    movement_for(preset, &keys.key, true, false, keys.shift),
                    None,
                    "{preset:?} {action:?}"
                );
            }
        }
    }

    #[test]
    fn a_conflict_falls_back_to_the_preset_and_is_named() {
        let shortcuts = of(Preset::Vim, &[("new_session", "ctrl+p")]);
        assert_eq!(shortcuts.label(ShortcutAction::NewSession), "Ctrl+T");
        assert_eq!(shortcuts.label(ShortcutAction::Palette), "Ctrl+P");
        assert_eq!(
            shortcuts.problems(),
            ["new_session: Ctrl+P is already used for palette"]
        );
        // What another preset uses is free.
        let shortcuts = of(Preset::Emacs, &[("palette", "ctrl+k")]);
        assert!(shortcuts.problems().is_empty());
        assert_eq!(shortcuts.label(ShortcutAction::Palette), "Ctrl+K");
    }

    #[test]
    fn presets_have_the_documented_movement_keys() {
        use Movement::{Down, First, Last, PageDown, PageUp, Up};
        let vim = |key, ctrl, shift| movement_for(Preset::Vim, key, ctrl, false, shift);
        assert_eq!(vim("j", false, false), Some(Down));
        assert_eq!(vim("k", false, false), Some(Up));
        assert_eq!(vim("d", true, false), Some(PageDown));
        assert_eq!(vim("u", true, false), Some(PageUp));
        assert_eq!(vim("g", false, false), Some(First));
        assert_eq!(vim("g", false, true), Some(Last));
        assert_eq!(vim("j", false, true), None);
        let emacs = |key, ctrl, alt| movement_for(Preset::Emacs, key, ctrl, alt, false);
        assert_eq!(emacs("n", true, false), Some(Down));
        assert_eq!(emacs("p", true, false), Some(Up));
        assert_eq!(emacs("v", true, false), Some(PageDown));
        assert_eq!(emacs("v", false, true), Some(PageUp));
        assert_eq!(emacs("<", false, true), Some(First));
        assert_eq!(emacs(">", false, true), Some(Last));
        // Also as the unshifted key with Shift.
        assert_eq!(
            movement_for(Preset::Emacs, ",", false, true, true),
            Some(First)
        );
        assert_eq!(
            movement_for(Preset::Emacs, ".", false, true, true),
            Some(Last)
        );
        // AltGr arrives as Ctrl and Alt.
        assert_eq!(emacs("v", true, true), None);
    }

    #[test]
    fn standard_has_no_letters_for_movement() {
        for key in ('a'..='z')
            .map(String::from)
            .chain(["<".into(), ">".into()])
        {
            for (ctrl, alt, shift) in [
                (false, false, false),
                (false, false, true),
                (true, false, false),
                (false, true, false),
            ] {
                assert_eq!(
                    movement_for(Preset::Standard, &key, ctrl, alt, shift),
                    None,
                    "{key}"
                );
            }
        }
    }

    #[test]
    fn scrolling_stays_within_the_content() {
        use Movement::{Down, First, Last, PageDown, PageUp, Up};
        let to = |from, movement| scrolled(from, 500.0, 200.0, movement);
        assert_eq!(to(0.0, Down), -40.0);
        assert_eq!(to(0.0, Up), 0.0);
        assert_eq!(to(-100.0, PageDown), -300.0);
        assert_eq!(to(-400.0, PageDown), -500.0);
        assert_eq!(to(-100.0, PageUp), 0.0);
        assert_eq!(to(-100.0, First), 0.0);
        assert_eq!(to(-100.0, Last), -500.0);
    }
}
