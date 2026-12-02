//! Explicit keyboard ownership for the read-only Manager sidebar. Visibility or
//! a presentation highlight alone never grants ownership of terminal-bound keys.
use iced::keyboard::{Key, Modifiers, key::Named};
use muxdock_ui::manager_panel::{Action, PanelState, enabled_actions};

#[derive(Debug, Default)]
pub struct KeyboardFocus {
    owned: bool,
    highlight: Option<Action>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum KeyResult {
    Unowned,
    Consumed,
    Activate(Action),
    Released,
}

impl KeyboardFocus {
    #[must_use]
    pub(crate) fn is_owned(&self) -> bool {
        self.owned
    }

    /// Only an explicit Manager-panel interaction calls this method.
    pub(crate) fn acquire(&mut self, state: &PanelState) {
        self.owned = true;
        self.reconcile(state);
    }

    pub(crate) fn release(&mut self) {
        self.owned = false;
        self.highlight = None;
    }

    /// Refreshes can replace the selected destination. The enabled UI actions
    /// remain authoritative; an absent highlight never releases keyboard ownership.
    pub(crate) fn reconcile(&mut self, state: &PanelState) {
        if !self.owned {
            self.highlight = None;
            return;
        }
        let actions = enabled_actions(state);
        if self
            .highlight
            .as_ref()
            .is_none_or(|action| !actions.contains(action))
        {
            self.highlight = actions.into_iter().next();
        }
    }

    #[must_use]
    pub(crate) fn highlight(&self) -> Option<&Action> {
        self.highlight.as_ref()
    }

    #[must_use]
    pub(crate) fn key(&mut self, state: &PanelState, key: &Key, modifiers: Modifiers) -> KeyResult {
        if !self.owned {
            return KeyResult::Unowned;
        }
        if matches!(key, Key::Named(Named::Escape)) {
            self.release();
            return KeyResult::Released;
        }
        self.reconcile(state);
        if matches!(key, Key::Named(Named::Tab))
            && !modifiers.control()
            && !modifiers.alt()
            && !modifiers.logo()
        {
            self.cycle(state, modifiers.shift());
        } else if modifiers.is_empty()
            && (matches!(key, Key::Named(Named::Enter | Named::Space))
                || matches!(key, Key::Character(text) if text.as_str() == " "))
            && let Some(action) = self.highlight.clone()
        {
            return KeyResult::Activate(action);
        }
        KeyResult::Consumed
    }

    fn cycle(&mut self, state: &PanelState, backwards: bool) {
        let actions = enabled_actions(state);
        let Some(last) = actions.len().checked_sub(1) else {
            self.highlight = None;
            return;
        };
        let current = self
            .highlight
            .as_ref()
            .and_then(|selected| actions.iter().position(|action| action == selected));
        let next = match (current, backwards) {
            (Some(0) | None, true) => last,
            (Some(index), true) => index - 1,
            (Some(index), false) if index < last => index + 1,
            _ => 0,
        };
        self.highlight = Some(actions[next].clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muxdock_core::manager::RunId;
    use muxdock_core::manager_workspace::ManagerId;
    use muxdock_ui::manager_panel::{Card, ManagerOption, Route};

    fn populated() -> PanelState {
        let id = ManagerId::new("manager-keyboard".into()).expect("fixture ID");
        PanelState {
            registry_label: Some("self-created fixture registry".into()),
            managers: vec![ManagerOption {
                id: id.clone(),
                name: "fixture".into(),
            }],
            selected_manager_id: Some(id),
            cards: vec![
                Card {
                    title: "original run".into(),
                    subtitle: String::new(),
                    route: Route::Run(RunId("old".into())),
                },
                Card {
                    title: "same destination".into(),
                    subtitle: String::new(),
                    route: Route::Run(RunId("old".into())),
                },
            ],
            can_back: true,
            can_next: true,
            ..PanelState::default()
        }
    }

    #[test]
    fn manager_browser_keyboard_visible_panel_or_highlight_does_not_take_terminal_keys() {
        let state = PanelState {
            keyboard_focus: Some(Action::ChooseRegistry),
            ..populated()
        };
        let mut focus = KeyboardFocus::default();
        focus.reconcile(&state);
        for key in [
            Key::Named(Named::Tab),
            Key::Named(Named::Enter),
            Key::Character("v".into()),
        ] {
            assert_eq!(
                focus.key(&state, &key, Modifiers::empty()),
                KeyResult::Unowned
            );
        }
        assert!(!focus.is_owned());
        assert!(focus.highlight().is_none());
        focus.acquire(&state);
        assert!(focus.is_owned());
        focus.release();
        focus.reconcile(&state);
        assert_eq!(
            focus.key(&state, &Key::Named(Named::Enter), Modifiers::empty()),
            KeyResult::Unowned
        );
        assert!(focus.highlight().is_none());
    }

    #[test]
    fn manager_browser_keyboard_missing_highlight_keeps_loading_navigation_owned() {
        let state = PanelState {
            loading: true,
            ..populated()
        };
        let actions = enabled_actions(&state);
        assert!(actions.contains(&Action::ChooseRegistry));
        assert!(actions.contains(&Action::Refresh));
        let mut focus = KeyboardFocus::default();
        focus.acquire(&state);
        // Exercise the state boundary directly: no current highlight must not
        // be interpreted as a release of explicit keyboard ownership.
        focus.highlight = None;
        assert!(focus.is_owned());
        assert!(focus.highlight().is_none());
        assert_eq!(
            focus.key(&state, &Key::Character("v".into()), Modifiers::CTRL),
            KeyResult::Consumed
        );
        assert!(focus.is_owned());
        assert_eq!(focus.highlight(), actions.first());
        assert_eq!(
            focus.key(&state, &Key::Named(Named::Enter), Modifiers::empty()),
            KeyResult::Activate(actions[0].clone())
        );
        assert_eq!(
            focus.key(&state, &Key::Named(Named::Escape), Modifiers::empty()),
            KeyResult::Released
        );
        assert!(!focus.is_owned());
    }

    #[test]
    fn manager_browser_keyboard_tabs_cycle_enabled_destinations_once_in_both_directions() {
        let state = populated();
        let actions = enabled_actions(&state);
        let original_run = Action::Navigate(Route::Run(RunId("old".into())));
        assert_eq!(
            actions
                .iter()
                .filter(|action| **action == original_run)
                .count(),
            1
        );
        let mut focus = KeyboardFocus::default();
        focus.acquire(&state);
        assert_eq!(focus.highlight(), actions.first());
        for action in actions.iter().skip(1).chain(actions.first()) {
            assert_eq!(
                focus.key(&state, &Key::Named(Named::Tab), Modifiers::empty()),
                KeyResult::Consumed
            );
            assert_eq!(focus.highlight(), Some(action));
        }
        for action in actions.iter().rev() {
            assert_eq!(
                focus.key(&state, &Key::Named(Named::Tab), Modifiers::SHIFT),
                KeyResult::Consumed
            );
            assert_eq!(focus.highlight(), Some(action));
        }
    }

    #[test]
    fn manager_browser_keyboard_activation_requires_unmodified_keys_and_other_keys_are_consumed() {
        let state = populated();
        let mut focus = KeyboardFocus::default();
        focus.acquire(&state);
        let action = focus.highlight().expect("enabled action").clone();
        for key in [
            Key::Named(Named::Enter),
            Key::Named(Named::Space),
            Key::Character(" ".into()),
        ] {
            assert_eq!(
                focus.key(&state, &key, Modifiers::empty()),
                KeyResult::Activate(action.clone())
            );
            for modifiers in [
                Modifiers::SHIFT,
                Modifiers::CTRL,
                Modifiers::ALT,
                Modifiers::LOGO,
            ] {
                assert_eq!(focus.key(&state, &key, modifiers), KeyResult::Consumed);
            }
        }
        for (key, modifiers) in [
            (Key::Named(Named::Tab), Modifiers::CTRL),
            (
                Key::Character("c".into()),
                Modifiers::CTRL | Modifiers::SHIFT,
            ),
            (Key::Character("v".into()), Modifiers::CTRL),
            (Key::Named(Named::ArrowDown), Modifiers::empty()),
        ] {
            assert_eq!(focus.key(&state, &key, modifiers), KeyResult::Consumed);
            assert_eq!(focus.highlight(), Some(&action));
        }
        assert!(focus.is_owned());
    }

    #[test]
    fn manager_browser_keyboard_refresh_drops_hidden_target_but_keeps_enabled_navigation() {
        let mut state = populated();
        let mut focus = KeyboardFocus::default();
        focus.acquire(&state);
        let old_run = Action::Navigate(Route::Run(RunId("old".into())));
        for _ in 0..enabled_actions(&state).len() {
            if focus.highlight() == Some(&old_run) {
                break;
            }
            assert_eq!(
                focus.key(&state, &Key::Named(Named::Tab), Modifiers::empty()),
                KeyResult::Consumed
            );
        }
        assert_eq!(focus.highlight(), Some(&old_run));
        state.loading = true;
        focus.reconcile(&state);
        assert!(focus.is_owned());
        let loading_action = enabled_actions(&state)
            .into_iter()
            .next()
            .expect("enabled navigation");
        assert_ne!(loading_action, old_run);
        assert_eq!(focus.highlight(), Some(&loading_action));
        assert_eq!(
            focus.key(&state, &Key::Named(Named::Enter), Modifiers::empty()),
            KeyResult::Activate(loading_action)
        );
        state.loading = false;
        state.cards.clear();
        state.can_next = false;
        focus.reconcile(&state);
        assert!(focus.is_owned());
        let new_action = enabled_actions(&state)
            .into_iter()
            .next()
            .expect("enabled action");
        assert_ne!(new_action, old_run);
        assert_eq!(
            focus.key(&state, &Key::Named(Named::Enter), Modifiers::empty()),
            KeyResult::Activate(new_action)
        );
    }
}
