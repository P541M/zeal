//! Shortcuts that work in every input except the terminal, with the changes of the user
//! from `[keybindings.bindings]`.

use crate::palette::PaletteAction;
use std::collections::BTreeMap;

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

    fn default_keys(self) -> Keys {
        let (shift, key) = match self {
            Self::Settings => (false, ","),
            Self::Palette => (false, "k"),
            Self::NewSession => (false, "n"),
            Self::LeftPane => (false, "b"),
            Self::RightPane => (false, "j"),
            Self::FocusMode => (true, "f"),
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
    keys: [Keys; 6],
    problems: Vec<String>,
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self {
            keys: ShortcutAction::ALL.map(ShortcutAction::default_keys),
            problems: Vec::new(),
        }
    }
}

impl Shortcuts {
    /// Applies the entries of the user. An entry that cannot be used keeps the default.
    #[must_use]
    pub fn from_bindings(bindings: &BTreeMap<String, String>) -> Self {
        let mut result = Self::default();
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
        // Two actions with the same keys: the changed one gets its default back. That can
        // collide with another changed one, so this repeats. Defaults never collide.
        while let Some((index, other)) = result.first_conflict() {
            let action = ShortcutAction::ALL[index];
            result.problems.push(format!(
                "{}: {} is already used for {}",
                action.name(),
                result.keys[index].label(),
                ShortcutAction::ALL[other].name()
            ));
            result.keys[index] = action.default_keys();
        }
        result
    }

    /// A changed action whose keys another action has too, and that other action.
    fn first_conflict(&self) -> Option<(usize, usize)> {
        (0..self.keys.len()).find_map(|index| {
            if self.keys[index] == ShortcutAction::ALL[index].default_keys() {
                return None;
            }
            (0..self.keys.len())
                .find(|other| *other != index && self.keys[*other] == self.keys[index])
                .map(|other| (index, other))
        })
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
        Shortcuts::from_bindings(&entries.collect())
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
}
