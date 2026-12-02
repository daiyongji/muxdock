//! Mixed text-field and action navigation for the Manager setup sidebar.
//! This queries widget focus only. Window/generation checks and keyboard
//! ownership remain the application's responsibility.

use iced::advanced::widget::operation::{Focusable, Outcome};
use iced::advanced::widget::{Id, Operation};
use iced::{Rectangle, Task, window};
use muxdock_ui::manager_setup_panel::{self as ui, State};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusTarget {
    Name,
    Workspace,
    Action(ui::Action),
}

impl FocusTarget {
    pub fn from_id(id: &Id) -> Option<Self> {
        if *id == Id::new(ui::NAME_INPUT_ID) {
            Some(Self::Name)
        } else if *id == Id::new(ui::WORKSPACE_INPUT_ID) {
            Some(Self::Workspace)
        } else {
            None
        }
    }

    pub fn widget_id(&self) -> Option<Id> {
        match self {
            Self::Name => Some(Id::new(ui::NAME_INPUT_ID)),
            Self::Workspace => Some(Id::new(ui::WORKSPACE_INPUT_ID)),
            Self::Action(_) => None,
        }
    }
}

pub fn focus_targets(state: &State) -> Vec<FocusTarget> {
    let mut targets = Vec::new();
    if state.mode == ui::Mode::Create && state.can_edit() {
        targets.extend([FocusTarget::Name, FocusTarget::Workspace]);
    }
    targets.extend(
        ui::enabled_actions(state)
            .into_iter()
            .map(FocusTarget::Action),
    );
    targets
}

pub fn step(state: &State, current: Option<FocusTarget>, backwards: bool) -> Option<FocusTarget> {
    let targets = focus_targets(state);
    if targets.is_empty() {
        return None;
    }
    let current = current.and_then(|current| targets.iter().position(|target| *target == current));
    let index = match (current, backwards) {
        (Some(index), true) => index.checked_sub(1).unwrap_or(targets.len() - 1),
        (Some(index), false) => (index + 1) % targets.len(),
        (None, true) => targets.len() - 1,
        (None, false) => 0,
    };
    targets.into_iter().nth(index)
}

/// Revoke observations after an explicit UI interaction or ownership change.
/// The maximum value is a permanent exhausted state, never a reusable token.
pub fn invalidate_pending(sequence: &mut u64) {
    *sequence = sequence.saturating_add(1);
}

pub fn next_observation(sequence: &mut u64) -> Option<u64> {
    invalidate_pending(sequence);
    (*sequence < u64::MAX).then_some(*sequence)
}

pub fn observation_is_current(current: u64, observed: u64) -> bool {
    observed != 0 && observed < u64::MAX && current == observed
}

/// Always completes, including `None` when no widget in this window is focused.
/// A named focused widget returns its real ID. Anonymous or multiple focused
/// widgets return a reserved unknown ID: the host must treat every `Some` as
/// observed widget focus and never activate an action from that observation.
/// Only the two setup field IDs map through `FocusTarget::from_id`.
pub fn focused_widget(window_id: window::Id) -> Task<Option<Id>> {
    iced::advanced::widget::operate(in_window(window_id, FocusProbe::default()))
}

/// Runtime-only scope for the complete widget subtree of one window.
pub fn scope_id(window_id: window::Id) -> Id {
    Id::from(format!("manager-setup-window-{window_id}"))
}

fn in_window<T: 'static>(
    window_id: window::Id,
    operation: impl Operation<T> + 'static,
) -> impl Operation<T> {
    iced::advanced::widget::operation::scope(scope_id(window_id), operation)
}

pub fn focus_widget<T: Send + 'static>(window_id: window::Id, id: Id) -> Task<T> {
    iced::advanced::widget::operate(in_window(
        window_id,
        iced::advanced::widget::operation::focusable::focus(id),
    ))
}

pub fn unfocus_widgets<T: Send + 'static>(window_id: window::Id) -> Task<T> {
    iced::advanced::widget::operate(in_window(
        window_id,
        iced::advanced::widget::operation::focusable::unfocus(),
    ))
}

const UNKNOWN_FOCUS_ID: &str = "manager-setup-unknown-observed-focus";

#[derive(Default)]
struct FocusProbe {
    focused: Option<Id>,
}

impl Operation<Option<Id>> for FocusProbe {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Option<Id>>)) {
        operate(self);
    }

    fn focusable(&mut self, id: Option<&Id>, _bounds: Rectangle, state: &mut dyn Focusable) {
        if state.is_focused() {
            self.focused = Some(if self.focused.is_some() {
                Id::new(UNKNOWN_FOCUS_ID)
            } else {
                id.cloned().unwrap_or_else(|| Id::new(UNKNOWN_FOCUS_ID))
            });
        }
    }

    fn finish(&self) -> Outcome<Option<Id>> {
        Outcome::Some(self.focused.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_setup_keyboard_tabs_through_fields_actions_and_wraps() {
        let state = State::default();
        assert_eq!(step(&state, None, false), Some(FocusTarget::Name));
        assert_eq!(
            step(&state, Some(FocusTarget::Name), false),
            Some(FocusTarget::Workspace)
        );
        assert_eq!(
            step(&state, Some(FocusTarget::Workspace), false),
            Some(FocusTarget::Action(ui::Action::Back))
        );
        let last = focus_targets(&state).last().cloned();
        assert_eq!(step(&state, Some(FocusTarget::Name), true), last);
        assert_eq!(step(&state, last, false), Some(FocusTarget::Name));
        assert_eq!(
            FocusTarget::from_id(&Id::new(ui::NAME_INPUT_ID)),
            Some(FocusTarget::Name)
        );
        assert_eq!(
            FocusTarget::Workspace.widget_id(),
            Some(Id::new(ui::WORKSPACE_INPUT_ID))
        );
        assert_eq!(FocusTarget::from_id(&Id::new("other-input")), None);
    }

    #[test]
    fn manager_setup_keyboard_excludes_disabled_fields_and_recovers_stale_target() {
        let mut state = State {
            mode: ui::Mode::AddProjects,
            ..State::default()
        };
        assert!(
            focus_targets(&state)
                .iter()
                .all(|target| matches!(target, FocusTarget::Action(_)))
        );
        assert_eq!(
            step(&state, Some(FocusTarget::Name), false),
            Some(FocusTarget::Action(ui::Action::Back))
        );
        state.stage = ui::Stage::Saving;
        assert_eq!(step(&state, Some(FocusTarget::Workspace), false), None);
        state.stage = ui::Stage::FailedUnknown;
        assert_eq!(
            focus_targets(&state),
            [
                FocusTarget::Action(ui::Action::Back),
                FocusTarget::Action(ui::Action::RetryFrozen)
            ]
        );
        assert_eq!(
            step(&state, Some(FocusTarget::Action(ui::Action::Save)), true),
            Some(FocusTarget::Action(ui::Action::RetryFrozen))
        );
    }

    struct TestFocus(bool);

    impl Focusable for TestFocus {
        fn is_focused(&self) -> bool {
            self.0
        }
        fn focus(&mut self) {
            self.0 = true;
        }
        fn unfocus(&mut self) {
            self.0 = false;
        }
    }

    #[test]
    fn manager_setup_keyboard_focus_probe_distinguishes_none_named_and_unknown() {
        let mut probe = FocusProbe::default();
        assert!(matches!(probe.finish(), Outcome::Some(None)));
        let name = Id::new(ui::NAME_INPUT_ID);
        let mut state = TestFocus(true);
        probe.focusable(Some(&name), Rectangle::default(), &mut state);
        assert!(matches!(probe.finish(), Outcome::Some(Some(id)) if id == name));
        probe.focusable(None, Rectangle::default(), &mut state);
        assert!(
            matches!(probe.finish(), Outcome::Some(Some(id)) if FocusTarget::from_id(&id).is_none())
        );
        let mut anonymous = FocusProbe::default();
        anonymous.focusable(None, Rectangle::default(), &mut state);
        assert!(
            matches!(anonymous.finish(), Outcome::Some(Some(id)) if FocusTarget::from_id(&id).is_none())
        );
        assert!(state.is_focused());
    }
    #[test]
    fn manager_setup_keyboard_pointer_and_field_changes_revoke_queued_observation() {
        let mut sequence = 0;
        let first = next_observation(&mut sequence);
        assert_eq!(first, Some(1));
        invalidate_pending(&mut sequence);
        assert!(!observation_is_current(sequence, 1));
        let after_pointer = next_observation(&mut sequence);
        assert_eq!(after_pointer, Some(3));
        invalidate_pending(&mut sequence);
        assert!(!observation_is_current(sequence, 3));
        let after_edit = next_observation(&mut sequence);
        assert_eq!(after_edit, Some(5));
        assert!(observation_is_current(sequence, 5));
    }

    #[test]
    fn manager_setup_keyboard_observation_exhaustion_never_reuses_a_token() {
        let mut sequence = u64::MAX - 2;
        assert_eq!(next_observation(&mut sequence), Some(u64::MAX - 1));
        invalidate_pending(&mut sequence);
        assert!(!observation_is_current(sequence, u64::MAX - 1));
        assert!(!observation_is_current(sequence, u64::MAX));
        assert_eq!(next_observation(&mut sequence), None);
        assert_eq!(sequence, u64::MAX);
        assert!(!observation_is_current(0, 0));
    }
    fn visit_window<T>(
        operation: &mut dyn Operation<T>,
        window_id: window::Id,
        name: &mut TestFocus,
        workspace: &mut TestFocus,
    ) {
        operation.container(Some(&scope_id(window_id)), Rectangle::default());
        operation.traverse(&mut |operation| {
            operation.focusable(
                Some(&Id::new(ui::NAME_INPUT_ID)),
                Rectangle::default(),
                name,
            );
            operation.focusable(
                Some(&Id::new(ui::WORKSPACE_INPUT_ID)),
                Rectangle::default(),
                workspace,
            );
        });
    }

    #[test]
    fn manager_setup_keyboard_window_scope_preserves_other_window_focus() {
        let target = window::Id::unique();
        let other = window::Id::unique();
        let mut target_name = TestFocus(true);
        let mut target_workspace = TestFocus(false);
        let mut other_name = TestFocus(true);
        let mut other_workspace = TestFocus(false);
        let mut focus = in_window(
            target,
            iced::advanced::widget::operation::focusable::focus::<()>(Id::new(
                ui::WORKSPACE_INPUT_ID,
            )),
        );
        visit_window(&mut focus, other, &mut other_name, &mut other_workspace);
        visit_window(&mut focus, target, &mut target_name, &mut target_workspace);
        assert!(!target_name.is_focused() && target_workspace.is_focused());
        assert!(other_name.is_focused() && !other_workspace.is_focused());
        let mut unfocus = in_window(
            target,
            iced::advanced::widget::operation::focusable::unfocus::<()>(),
        );
        visit_window(
            &mut unfocus,
            target,
            &mut target_name,
            &mut target_workspace,
        );
        visit_window(&mut unfocus, other, &mut other_name, &mut other_workspace);
        assert!(!target_name.is_focused() && !target_workspace.is_focused());
        assert!(other_name.is_focused() && !other_workspace.is_focused());
    }

    #[test]
    fn manager_setup_keyboard_window_probe_ignores_identical_ids_in_other_root() {
        let target = window::Id::unique();
        let other = window::Id::unique();
        let mut target_name = TestFocus(false);
        let mut target_workspace = TestFocus(false);
        let mut other_name = TestFocus(true);
        let mut other_workspace = TestFocus(true);
        let mut empty = in_window(target, FocusProbe::default());
        visit_window(&mut empty, other, &mut other_name, &mut other_workspace);
        visit_window(&mut empty, target, &mut target_name, &mut target_workspace);
        assert!(matches!(empty.finish(), Outcome::Some(None)));
        target_workspace.focus();
        let mut named = in_window(target, FocusProbe::default());
        visit_window(&mut named, target, &mut target_name, &mut target_workspace);
        visit_window(&mut named, other, &mut other_name, &mut other_workspace);
        assert!(
            matches!(named.finish(), Outcome::Some(Some(id)) if id == Id::new(ui::WORKSPACE_INPUT_ID))
        );
        assert!(other_name.is_focused() && other_workspace.is_focused());
    }
}
