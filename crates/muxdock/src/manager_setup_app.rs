//! Explicit sidebar setup composition. Worker results retain their original
//! window/scope; a hidden save never redirects the current browser or focus.

use std::path::{Path, PathBuf};

use iced::{Task, keyboard, window};
use muxdock_ui::manager_panel::Action as BrowseAction;
use muxdock_ui::manager_setup_panel::{self as ui, Action, Stage};

use crate::manager_setup_keyboard::{self as navigation, FocusTarget};
use crate::manager_setup_model::{Completion, Effect, PickerToken, Target};
use crate::{Message, MuxDockApp, SideViewKind};

#[derive(Debug, Clone, Copy)]
pub enum FocusCommand {
    Step { backwards: bool },
    Activate,
}

fn configured_catalog_source(
    loaded: Option<&Path>,
    configured: Option<PathBuf>,
) -> Option<PathBuf> {
    configured.filter(|path| loaded == Some(path.as_path()))
}

pub fn unfocus_text(window_id: window::Id) -> Task<Message> {
    navigation::unfocus_widgets(window_id)
}

impl MuxDockApp {
    pub(crate) fn open_manager_setup(
        &mut self,
        window_id: window::Id,
        add_projects: bool,
    ) -> Task<Message> {
        let catalog_path = configured_catalog_source(
            self.project_catalog_source.as_deref(),
            muxdock_platform::config_dir().map(|dir| dir.join("projects.toml")),
        );
        let Some(window) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        let Some((registry, selected)) = window.manager_browser.setup_scope() else {
            return Task::none();
        };
        let manager = if add_projects {
            let Some(manager) = selected else {
                return Task::none();
            };
            Some(manager)
        } else {
            None
        };
        window.manager_browser.suspend_for_setup();
        let effect = window.manager_setup.open(Target {
            registry,
            catalog_path,
            manager,
        });
        self.focused_window = Some(window_id);
        self.acquire_manager_browser_keyboard(window_id);
        Task::batch([
            unfocus_text(window_id),
            self.manager_setup_effect(window_id, effect, true),
        ])
    }

    pub(crate) fn update_manager_setup_action(
        &mut self,
        window_id: window::Id,
        generation: u64,
        action: Action,
    ) -> Task<Message> {
        let allowed = self.windows.get(&window_id).is_some_and(|window| {
            window.shows_side_chrome()
                && window.active_side_panel == Some(SideViewKind::Managers)
                && window.manager_setup.visible()
                && window.manager_setup.generation() == generation
        });
        if !allowed
            || (!matches!(action, Action::FocusPanel)
                && !self.manager_browser_owns_keyboard(window_id))
        {
            return Task::none();
        }
        self.focused_window = Some(window_id);
        self.acquire_manager_browser_keyboard(window_id);
        let text_edit = matches!(
            action,
            Action::SetName(_) | Action::SetWorkspace(_) | Action::FocusPanel
        );
        let Some(window) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        // A pointer press, field edit or explicit action supersedes any
        // earlier Tab/Enter observation without changing the save generation.
        navigation::invalidate_pending(&mut window.manager_setup_focus_sequence);
        window
            .manager_setup
            .set_keyboard_focus((!text_edit).then(|| action.clone()));
        let effect = window.manager_setup.action(generation, action);
        let task = self.manager_setup_effect(window_id, effect, true);
        if text_edit {
            task
        } else {
            Task::batch([unfocus_text(window_id), task])
        }
    }

    pub(crate) fn update_manager_setup_loaded(
        &mut self,
        window_id: window::Id,
        completion: Completion,
    ) -> Task<Message> {
        let Some(window) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        let show_result = window.active_side_panel == Some(SideViewKind::Managers)
            && window.manager_setup.visible();
        let effect = window.manager_setup.apply(completion);
        self.manager_setup_effect(window_id, effect, show_result)
    }

    pub(crate) fn update_manager_workspace_picked(
        &mut self,
        window_id: window::Id,
        token: &PickerToken,
        path: Option<PathBuf>,
    ) -> Task<Message> {
        let Some(window) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        let effect = window.manager_setup.picker_finished(token, path);
        self.manager_setup_effect(window_id, effect, true)
    }

    fn manager_setup_effect(
        &mut self,
        window_id: window::Id,
        effect: Effect,
        show_result: bool,
    ) -> Task<Message> {
        match effect {
            Effect::None => Task::none(),
            Effect::Load(job) => {
                let token = job.token();
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || job.run())
                            .await
                            .unwrap_or_else(|_| Completion::worker_failed(token))
                    },
                    move |completion| Message::ManagerSetupLoaded {
                        window_id,
                        completion,
                    },
                )
            }
            Effect::ChooseWorkspace(token) => Task::perform(
                async {
                    rfd::AsyncFileDialog::new()
                        .set_title(muxdock_ui::i18n::tr("Orchestrator directory"))
                        .pick_folder()
                        .await
                        .map(|handle| handle.path().to_path_buf())
                },
                move |path| Message::ManagerWorkspacePicked {
                    window_id,
                    token,
                    path,
                },
            ),
            Effect::Saved {
                target,
                manager_id,
                reconciled,
            } => {
                self.flash(muxdock_ui::i18n::tr(if reconciled {
                    "Project links confirmed"
                } else {
                    "Orchestrator setup saved"
                }));
                let Some(window) = self.windows.get_mut(&window_id) else {
                    return Task::none();
                };
                let _ = window.manager_setup.hide();
                if !show_result {
                    return Task::none();
                }
                let effect = window
                    .manager_browser
                    .reveal_saved_manager(target.registry, manager_id);
                crate::manager_browser_app::effect_task(window_id, effect)
            }
            Effect::Closed => {
                if !show_result {
                    return Task::none();
                }
                let Some(window) = self.windows.get_mut(&window_id) else {
                    return Task::none();
                };
                let generation = window.manager_browser.view_generation();
                let effect = window
                    .manager_browser
                    .action(generation, BrowseAction::Refresh);
                crate::manager_browser_app::effect_task(window_id, effect)
            }
        }
    }

    pub(crate) fn handle_manager_setup_key(
        &mut self,
        window_id: window::Id,
        key: &keyboard::Key,
        modifiers: keyboard::Modifiers,
    ) -> Task<Message> {
        use keyboard::key::Named;
        let Some(window) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        if window.manager_setup.state().stage == Stage::Saving {
            return Task::none();
        }
        let generation = window.manager_setup.generation();
        if matches!(key, keyboard::Key::Named(Named::Escape)) {
            return self.update_manager_setup_action(window_id, generation, Action::Back);
        }
        let command = if matches!(key, keyboard::Key::Named(Named::Tab))
            && !modifiers.control()
            && !modifiers.alt()
            && !modifiers.logo()
        {
            FocusCommand::Step {
                backwards: modifiers.shift(),
            }
        } else if modifiers.is_empty()
            && (matches!(key, keyboard::Key::Named(Named::Enter | Named::Space))
                || matches!(key, keyboard::Key::Character(text) if text.as_str() == " "))
        {
            FocusCommand::Activate
        } else {
            return Task::none();
        };
        let Some(sequence) = navigation::next_observation(&mut window.manager_setup_focus_sequence)
        else {
            return Task::none();
        };
        navigation::focused_widget(window_id).map(move |focused| {
            Message::ManagerSetupFocusObserved {
                window_id,
                generation,
                sequence,
                command,
                focused,
            }
        })
    }

    pub(crate) fn update_manager_setup_focus(
        &mut self,
        window_id: window::Id,
        generation: u64,
        sequence: u64,
        command: FocusCommand,
        focused: Option<&iced::advanced::widget::Id>,
    ) -> Task<Message> {
        if self.modal_captures_tab()
            || self.settings_overlay.is_some()
            || self.palette.is_some()
            || self.pending_native_overlay().is_some()
            || self.active_window_id() != Some(window_id)
            || !self.manager_browser_owns_keyboard(window_id)
        {
            return Task::none();
        }
        let Some(window) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        if !window.manager_setup.visible()
            || window.manager_setup.generation() != generation
            || !navigation::observation_is_current(window.manager_setup_focus_sequence, sequence)
            || window.manager_setup.state().stage == Stage::Saving
        {
            return Task::none();
        }
        let state = window.manager_setup.state();
        match command {
            FocusCommand::Step { backwards } => {
                let current = focused.and_then(FocusTarget::from_id).or_else(|| {
                    if focused.is_none() {
                        state.keyboard_focus.clone().map(FocusTarget::Action)
                    } else {
                        None
                    }
                });
                let Some(next) = navigation::step(state, current, backwards) else {
                    return Task::none();
                };
                if let Some(id) = next.widget_id() {
                    window.manager_setup.set_keyboard_focus(None);
                    navigation::focus_widget(window_id, id)
                } else if let FocusTarget::Action(action) = next {
                    window.manager_setup.set_keyboard_focus(Some(action));
                    unfocus_text(window_id)
                } else {
                    Task::none()
                }
            }
            FocusCommand::Activate => {
                if focused.is_some() {
                    return Task::none();
                }
                let Some(action) = state
                    .keyboard_focus
                    .clone()
                    .filter(|action| ui::enabled_actions(state).contains(action))
                else {
                    return Task::none();
                };
                self.update_manager_setup_action(window_id, generation, action)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_setup_app_accepts_only_the_actual_configured_catalog_source() {
        let root = std::env::temp_dir();
        let configured = root.join("config/projects.toml");
        let example = root.join("examples/projects.toml");
        assert_eq!(
            configured_catalog_source(Some(&configured), Some(configured.clone())),
            Some(configured.clone())
        );
        assert_eq!(
            configured_catalog_source(Some(&example), Some(configured.clone())),
            None
        );
        assert_eq!(
            configured_catalog_source(None, Some(configured.clone())),
            None
        );
        assert_eq!(configured_catalog_source(Some(&configured), None), None);
    }
}
