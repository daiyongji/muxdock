//! Pure window composition; no App boot, filesystem read or Agent is performed.
use super::*;

use crate::WindowRole;
use crate::manager_browser::Job;
use muxdock_ui::manager_panel::PanelError;

type TestResult = Result<(), &'static str>;

fn pending_window() -> Result<(WindowState, Job), &'static str> {
    let mut state = WindowState::new_main(iced::Size::new(1000.0, 700.0));
    state.active_side_panel = Some(SideViewKind::Managers);
    if let Effect::Load(job) = state.manager_browser.show() {
        // Complete the default-path request without running it: the fixture
        // must never read the actual user's registry.
        let _ = state
            .manager_browser
            .apply(Completion::worker_failed(job.token()));
    }
    let Effect::ChooseRegistry(token) = state.manager_browser.action(
        state.manager_browser.view_generation(),
        Action::ChooseRegistry,
    ) else {
        return Err("picker effect");
    };
    let Effect::Load(job) = state.manager_browser.picker_finished(
        &token,
        Some(std::env::temp_dir().join("manager-unopened-window-fixture")),
    ) else {
        return Err("scoped read effect");
    };
    Ok((state, job))
}

#[test]
fn manager_browser_app_completion_stays_with_original_window() -> TestResult {
    let original = window::Id::unique();
    let other = window::Id::unique();
    let (left, job) = pending_window()?;
    let (right, _) = pending_window()?;
    let mut windows = HashMap::from([(original, left), (other, right)]);
    let original_before = windows[&original].manager_browser.panel().clone();
    let other_before = windows[&other].manager_browser.panel().clone();
    let completion = Completion::worker_failed(job.token());
    assert!(matches!(
        complete_browser_read(&mut windows, other, completion.clone()),
        Effect::None
    ));
    assert_eq!(windows[&original].manager_browser.panel(), &original_before);
    assert_eq!(windows[&other].manager_browser.panel(), &other_before);
    let Effect::Load(reload) = complete_browser_read(&mut windows, original, completion) else {
        return Err("failed directory selection must reload the original scope");
    };
    // Complete the follow-up synthetically too; never read the real user registry.
    assert!(matches!(
        complete_browser_read(
            &mut windows,
            original,
            Completion::worker_failed(reload.token())
        ),
        Effect::None
    ));
    assert!(!windows[&original].manager_browser.panel().loading);
    assert_eq!(
        windows[&original].manager_browser.panel().error,
        Some(PanelError::Unavailable)
    );
    assert_eq!(windows[&other].manager_browser.panel(), &other_before);
    Ok(())
}

#[test]
fn manager_browser_app_closed_window_completion_cannot_recreate_or_retarget_it() -> TestResult {
    let original = window::Id::unique();
    let other = window::Id::unique();
    let (left, job) = pending_window()?;
    let (right, _) = pending_window()?;
    let mut windows = HashMap::from([(original, left), (other, right)]);
    windows.remove(&original);
    let before = windows[&other].manager_browser.panel().clone();
    assert!(matches!(
        complete_browser_read(
            &mut windows,
            original,
            Completion::worker_failed(job.token())
        ),
        Effect::None
    ));
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[&other].manager_browser.panel(), &before);
    Ok(())
}

#[test]
fn manager_browser_app_terminal_keys_require_explicit_live_panel_ownership() -> TestResult {
    let (mut window, _) = pending_window()?;
    assert!(!window_owns_keyboard(&window));
    window
        .manager_keyboard
        .acquire(window.manager_browser.panel());
    assert!(window_owns_keyboard(&window));
    window.active_side_panel = Some(SideViewKind::Projects);
    assert!(!window_owns_keyboard(&window));
    window.active_side_panel = Some(SideViewKind::Managers);
    window.role = WindowRole::Detached;
    assert!(!window_owns_keyboard(&window));
    window.role = WindowRole::Main;
    window.manager_browser.hide();
    assert!(!window_owns_keyboard(&window));
    Ok(())
}
