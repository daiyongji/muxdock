//! Window-scoped composition for the read-only Manager sidebar.

#[cfg(test)]
#[path = "manager_browser_app_tests.rs"]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;

use iced::{Task, keyboard, window};

use crate::manager_browser::{Completion, Effect, PickerToken};
use crate::manager_browser_keyboard::KeyResult;
use crate::{Message, MuxDockApp, SideViewKind, WindowState, clear_window_terminal_preedits};
use muxdock_ui::manager_panel::Action;

fn sync_highlight(window: &mut WindowState) {
    window
        .manager_keyboard
        .reconcile(window.manager_browser.panel());
    window
        .manager_browser
        .set_keyboard_focus(window.manager_keyboard.highlight().cloned());
}

pub fn effect_task(window_id: window::Id, effect: Effect) -> Task<Message> {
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
                move |completion| Message::ManagerBrowserLoaded {
                    window_id,
                    completion,
                },
            )
        }
        Effect::ChooseRegistry(token) => Task::perform(
            async {
                rfd::AsyncFileDialog::new()
                    .set_title(muxdock_ui::i18n::tr("Open Orchestrator directory"))
                    .pick_folder()
                    .await
                    .map(|handle| handle.path().to_path_buf())
            },
            move |path| Message::ManagerRegistryPicked {
                window_id,
                token,
                path,
            },
        ),
    }
}

fn window_owns_keyboard(window: &WindowState) -> bool {
    window.shows_side_chrome()
        && window.active_side_panel == Some(SideViewKind::Managers)
        && window.manager_browser.is_open()
        && window.manager_keyboard.is_owned()
}

fn acquire_window_keyboard(window: &mut WindowState) -> bool {
    let changed = !window.manager_keyboard.is_owned();
    window
        .manager_keyboard
        .acquire(window.manager_browser.panel());
    sync_highlight(window);
    if changed {
        crate::manager_setup_keyboard::invalidate_pending(&mut window.manager_setup_focus_sequence);
    }
    changed
}

fn release_window_keyboard(window: &mut WindowState) {
    window.manager_keyboard.release();
    window.manager_browser.set_keyboard_focus(None);
    crate::manager_setup_keyboard::invalidate_pending(&mut window.manager_setup_focus_sequence);
}

fn complete_browser_read(
    windows: &mut HashMap<window::Id, WindowState>,
    window_id: window::Id,
    completion: Completion,
) -> Effect {
    let Some(window) = windows.get_mut(&window_id) else {
        return Effect::None;
    };
    let effect = window.manager_browser.apply(completion);
    sync_highlight(window);
    effect
}

impl MuxDockApp {
    pub(crate) fn queue_terminal_view_input(
        &self,
        session_idx: usize,
        event: muxdock_ui::TerminalEvent,
    ) -> Task<Message> {
        let Some((window_id, _, _)) = self.locate_terminal(session_idx) else {
            return Task::none();
        };
        Task::done(Message::TerminalViewInput {
            window_id,
            session_idx,
            input_epoch: self.native_overlay_input_epoch_for(window_id),
            event,
        })
    }

    pub(crate) fn manager_browser_owns_keyboard(&self, window_id: window::Id) -> bool {
        self.windows
            .get(&window_id)
            .is_some_and(window_owns_keyboard)
    }

    pub(crate) fn acquire_manager_browser_keyboard(&mut self, window_id: window::Id) {
        let Some(window) = self.windows.get_mut(&window_id) else {
            return;
        };
        let changed = acquire_window_keyboard(window);
        if changed {
            // Retire callbacks from the terminal layout that preceded the
            // explicit sidebar focus transfer. The newly unfocused terminal
            // widget will not produce keyboard/IME commits while browsing.
            self.advance_native_overlay_input_epoch(window_id);
            clear_window_terminal_preedits(window_id, &self.windows, &self.terminal_states);
        }
    }

    pub(crate) fn release_manager_browser_keyboard(&mut self, window_id: window::Id) {
        if let Some(window) = self.windows.get_mut(&window_id) {
            release_window_keyboard(window);
        }
        // A physical terminal press publishes Focus before its mouse report.
        // Keep the current layout epoch for that same press; acquisition has
        // already invalidated all pre-sidebar keyboard/IME callbacks.
    }

    pub(crate) fn ensure_orchestrator_web(&mut self) -> Task<Message> {
        if let Some(host) = self.orchestrator_web.as_mut() {
            if !host.is_finished() {
                return Task::none();
            }
            self.orchestrator_web = None;
        }
        if self.orchestrator_web_starting {
            return Task::none();
        }
        let options = match muxdock_orchestrator_web::Options::application_default() {
            Ok(options) => options,
            Err(error) => {
                self.flash(format!("无法准备 Orchestrator 工作台：{error}"));
                return Task::none();
            }
        };
        self.orchestrator_web_starting = true;
        Task::perform(muxdock_orchestrator_web::server::start(options), |result| {
            Message::OrchestratorWebStarted(result.map(Arc::new))
        })
    }

    pub(crate) fn orchestrator_web_started(
        &mut self,
        result: Result<Arc<muxdock_orchestrator_web::server::EmbeddedHost>, String>,
    ) -> Task<Message> {
        self.orchestrator_web_starting = false;
        match result {
            Ok(host) => {
                let url = host.url().to_owned();
                self.orchestrator_web = Some(host);
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || muxdock_platform::open_url(&url)).await
                    },
                    |result| {
                        Message::OrchestratorBrowserOpened(
                            result
                                .map_err(|error| error.to_string())
                                .and_then(|result| result.map_err(|error| error.to_string())),
                        )
                    },
                )
            }
            Err(error) => {
                self.flash(format!("MuxDock 无法启动 Orchestrator 工作台：{error}"));
                Task::none()
            }
        }
    }
    pub(crate) fn toggle_manager_side_panel(
        &mut self,
        window_id: window::Id,
        kind: SideViewKind,
    ) -> Task<Message> {
        let Some(window) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        let sizing_before = window.side_panel_sizing;
        let now_open = window.toggle_side_panel(kind);
        let sizing_reset = window.side_panel_sizing != sizing_before;
        let browser_open = now_open && kind == SideViewKind::Managers && window.shows_side_chrome();
        let effect = if browser_open {
            window.manager_browser.show()
        } else {
            window.manager_browser.hide();
            Effect::None
        };
        let size = window.window_size;
        let web_task = if browser_open {
            self.ensure_orchestrator_web()
        } else {
            Task::none()
        };
        if browser_open {
            self.acquire_manager_browser_keyboard(window_id);
        } else {
            self.release_manager_browser_keyboard(window_id);
            if let Some(window) = self.windows.get_mut(&window_id) {
                let _ = window.manager_setup.hide();
            }
        }
        let dock_task = if now_open && kind == SideViewKind::AgentDock {
            self.rebuild_agent_dock_entries();
            Task::batch([
                Task::done(Message::RefreshDockStats),
                Task::done(Message::RefreshRemoteDockStats),
            ])
        } else {
            Task::none()
        };
        self.handle_window_resize_for(window_id, size);
        if sizing_reset {
            // Reopening a slit returned the width to Auto; persist it like a
            // double-click reset so a restart does not bring the slit back.
            self.save_workbench();
        }
        Task::batch([web_task, dock_task, effect_task(window_id, effect)])
    }

    pub(crate) fn update_manager_browser_action(
        &mut self,
        window_id: window::Id,
        generation: u64,
        action: Action,
    ) -> Task<Message> {
        let allowed = self.windows.get(&window_id).is_some_and(|window| {
            window.shows_side_chrome()
                && window.active_side_panel == Some(SideViewKind::Managers)
                && window.manager_browser.accepts_view(generation)
        });
        if !allowed {
            return Task::none();
        }
        if self
            .windows
            .get(&window_id)
            .is_some_and(|window| window.manager_setup.visible())
        {
            return Task::none();
        }
        if matches!(action, Action::OpenCreation | Action::OpenProjectLinks) {
            return self.open_manager_setup(window_id, matches!(action, Action::OpenProjectLinks));
        }
        self.focused_window = Some(window_id);
        self.acquire_manager_browser_keyboard(window_id);
        let Some(window) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        let effect = window.manager_browser.action(generation, action);
        sync_highlight(window);
        effect_task(window_id, effect)
    }

    pub(crate) fn update_manager_browser_loaded(
        &mut self,
        window_id: window::Id,
        completion: Completion,
    ) -> Task<Message> {
        effect_task(
            window_id,
            complete_browser_read(&mut self.windows, window_id, completion),
        )
    }

    pub(crate) fn update_manager_registry_picked(
        &mut self,
        window_id: window::Id,
        token: &PickerToken,
        path: Option<std::path::PathBuf>,
    ) -> Task<Message> {
        let Some(window) = self.windows.get_mut(&window_id) else {
            return Task::none();
        };
        let effect = window.manager_browser.picker_finished(token, path);
        sync_highlight(window);
        effect_task(window_id, effect)
    }

    pub(crate) fn handle_manager_browser_key(
        &mut self,
        key: &keyboard::Key,
        modifiers: keyboard::Modifiers,
    ) -> Option<Task<Message>> {
        let window_id = self.active_window_id()?;
        if !self.manager_browser_owns_keyboard(window_id) {
            return None;
        }
        if self
            .windows
            .get(&window_id)
            .is_some_and(|window| window.manager_setup.visible())
        {
            return Some(self.handle_manager_setup_key(window_id, key, modifiers));
        }
        let window = self.windows.get_mut(&window_id)?;
        let result = window
            .manager_keyboard
            .key(window.manager_browser.panel(), key, modifiers);
        window
            .manager_browser
            .set_keyboard_focus(window.manager_keyboard.highlight().cloned());
        let generation = window.manager_browser.view_generation();
        Some(match result {
            KeyResult::Unowned => return None,
            KeyResult::Consumed | KeyResult::Released => Task::none(),
            KeyResult::Activate(action) => {
                self.update_manager_browser_action(window_id, generation, action)
            }
        })
    }
}

#[cfg(test)]
mod setup_focus_tests {
    use super::*;
    use crate::manager_setup_keyboard::{next_observation, observation_is_current};

    #[test]
    fn manager_setup_keyboard_release_and_reacquire_reject_old_window_observation() {
        let mut window = WindowState::new_main(iced::Size::new(960.0, 600.0));
        assert!(acquire_window_keyboard(&mut window));
        let observation = next_observation(&mut window.manager_setup_focus_sequence);
        assert_eq!(observation, Some(2));
        release_window_keyboard(&mut window);
        assert!(!observation_is_current(
            window.manager_setup_focus_sequence,
            2
        ));
        assert!(acquire_window_keyboard(&mut window));
        assert!(!observation_is_current(
            window.manager_setup_focus_sequence,
            2
        ));
        let fresh = next_observation(&mut window.manager_setup_focus_sequence);
        assert_eq!(fresh, Some(5));
        assert!(observation_is_current(
            window.manager_setup_focus_sequence,
            5
        ));
        assert!(!acquire_window_keyboard(&mut window));
        assert!(observation_is_current(
            window.manager_setup_focus_sequence,
            5
        ));
    }
}
