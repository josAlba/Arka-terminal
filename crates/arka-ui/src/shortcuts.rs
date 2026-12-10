//! Global keyboard shortcuts (ARK-224).
//!
//! The bindings are fixed defaults for now; a configurable/exportable map is
//! tracked separately. Keeping the chords and their resolution in one pure
//! module makes them testable without an egui context.

use egui::{Key, Modifiers};

/// A global action reachable from the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    NewTab,
    CloseTab,
    NextTab,
    PrevTab,
    Search,
    CommandPalette,
    SplitRight,
    SplitDown,
    ClosePane,
}

const CTRL_SHIFT: Modifiers =
    Modifiers { alt: false, ctrl: true, shift: true, mac_cmd: false, command: false };

impl Shortcut {
    /// Every shortcut, most specific first.
    ///
    /// [`egui::InputState::consume_key`] ignores extra Shift, so a handler that
    /// consumes in this order cannot let `Ctrl+W` swallow `Ctrl+Shift+W`.
    pub const ALL: [Self; 9] = [
        Self::ClosePane,
        Self::SplitRight,
        Self::SplitDown,
        Self::PrevTab,
        Self::CloseTab,
        Self::NewTab,
        Self::NextTab,
        Self::Search,
        Self::CommandPalette,
    ];

    /// Default chord for this action.
    #[must_use]
    pub const fn chord(self) -> (Modifiers, Key) {
        match self {
            Self::NewTab => (Modifiers::CTRL, Key::T),
            Self::CloseTab => (Modifiers::CTRL, Key::W),
            Self::NextTab => (Modifiers::CTRL, Key::Tab),
            Self::PrevTab => (CTRL_SHIFT, Key::Tab),
            Self::Search => (Modifiers::CTRL, Key::F),
            Self::CommandPalette => (Modifiers::CTRL, Key::K),
            Self::SplitRight => (CTRL_SHIFT, Key::E),
            Self::SplitDown => (CTRL_SHIFT, Key::O),
            Self::ClosePane => (CTRL_SHIFT, Key::W),
        }
    }

    /// Spanish action name, used in tooltips and the command palette.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NewTab => "Nueva pestaña local",
            Self::CloseTab => "Cerrar pestaña",
            Self::NextTab => "Siguiente pestaña",
            Self::PrevTab => "Pestaña anterior",
            Self::Search => "Buscar en la sesión",
            Self::CommandPalette => "Paleta de comandos",
            Self::SplitRight => "Dividir a la derecha",
            Self::SplitDown => "Dividir hacia abajo",
            Self::ClosePane => "Cerrar panel secundario",
        }
    }

    /// Human readable chord (`Ctrl+Shift+E`, …) for tooltips.
    #[must_use]
    pub const fn keys_label(self) -> &'static str {
        match self {
            Self::NewTab => "Ctrl+T",
            Self::CloseTab => "Ctrl+W",
            Self::NextTab => "Ctrl+Tab",
            Self::PrevTab => "Ctrl+Shift+Tab",
            Self::Search => "Ctrl+F",
            Self::CommandPalette => "Ctrl+K",
            Self::SplitRight => "Ctrl+Shift+E",
            Self::SplitDown => "Ctrl+Shift+O",
            Self::ClosePane => "Ctrl+Shift+W",
        }
    }

    /// Whether `key` pressed with exactly `modifiers` triggers this action.
    #[must_use]
    pub fn matches(self, key: Key, modifiers: Modifiers) -> bool {
        let (expected_modifiers, expected_key) = self.chord();
        key == expected_key && modifiers.matches_exact(expected_modifiers)
    }

    /// Resolves a key press to the first matching action.
    ///
    /// Kept as the pure entry point for tests and a future keybinding editor;
    /// the UI consumes keys directly so it can stop at the first match.
    #[allow(dead_code)]
    #[must_use]
    pub fn resolve(key: Key, modifiers: Modifiers) -> Option<Self> {
        Self::ALL.into_iter().find(|shortcut| shortcut.matches(key, modifiers))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_resolve_to_the_expected_actions() {
        assert_eq!(Shortcut::resolve(Key::T, Modifiers::CTRL), Some(Shortcut::NewTab));
        assert_eq!(Shortcut::resolve(Key::W, Modifiers::CTRL), Some(Shortcut::CloseTab));
        assert_eq!(Shortcut::resolve(Key::Tab, Modifiers::CTRL), Some(Shortcut::NextTab));
        assert_eq!(Shortcut::resolve(Key::Tab, CTRL_SHIFT), Some(Shortcut::PrevTab));
        assert_eq!(Shortcut::resolve(Key::F, Modifiers::CTRL), Some(Shortcut::Search));
        assert_eq!(Shortcut::resolve(Key::K, Modifiers::CTRL), Some(Shortcut::CommandPalette));
        assert_eq!(Shortcut::resolve(Key::E, CTRL_SHIFT), Some(Shortcut::SplitRight));
        assert_eq!(Shortcut::resolve(Key::O, CTRL_SHIFT), Some(Shortcut::SplitDown));
        assert_eq!(Shortcut::resolve(Key::W, CTRL_SHIFT), Some(Shortcut::ClosePane));
    }

    #[test]
    fn unmatched_keys_and_modifiers_resolve_to_none() {
        assert_eq!(Shortcut::resolve(Key::T, Modifiers::SHIFT), None);
        assert_eq!(Shortcut::resolve(Key::T, Modifiers::NONE), None);
        assert_eq!(Shortcut::resolve(Key::Z, Modifiers::CTRL), None);
        assert_eq!(Shortcut::resolve(Key::W, Modifiers::CTRL | Modifiers::ALT), None);
    }

    #[test]
    fn shift_splits_similar_chords() {
        assert!(Shortcut::ClosePane.matches(Key::W, CTRL_SHIFT));
        assert!(!Shortcut::ClosePane.matches(Key::W, Modifiers::CTRL));
        assert!(Shortcut::CloseTab.matches(Key::W, Modifiers::CTRL));
        assert!(!Shortcut::CloseTab.matches(Key::W, CTRL_SHIFT));
        assert!(Shortcut::PrevTab.matches(Key::Tab, CTRL_SHIFT));
        assert!(!Shortcut::NextTab.matches(Key::Tab, CTRL_SHIFT));
    }

    #[test]
    fn every_default_chord_is_unique_and_labelled() {
        for (index, shortcut) in Shortcut::ALL.iter().enumerate() {
            assert!(!shortcut.label().is_empty());
            assert!(!shortcut.keys_label().is_empty());
            for other in &Shortcut::ALL[index + 1..] {
                assert_ne!(shortcut.chord(), other.chord(), "atajo duplicado");
            }
        }
    }
}
