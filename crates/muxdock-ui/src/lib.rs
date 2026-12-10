//! `muxdock-ui`: iced widgets.

#![allow(
    clippy::doc_markdown,
    clippy::missing_errors_doc,
    clippy::suboptimal_flops,
    clippy::items_after_statements,
    clippy::must_use_candidate
)]

pub mod activity_bar;
pub mod agent_bridge_dialog;
pub mod agent_dock;
pub mod badges;
pub mod chrome;
pub mod command_palette;
pub mod context_menu;
pub mod dock_view;
pub mod drop_overlay;
pub mod exit_confirmation;
pub mod exit_footer;
pub mod find_bar;
pub mod i18n;
pub mod icon_art;
pub mod icons;
pub mod launch_config_dialog;
pub mod layout;
pub mod list;
pub mod live_share_join_dialog;
pub mod live_share_start_dialog;
pub mod location_picker;
pub mod modal;
mod narrow_clip;
mod native_terminal_frame;
pub mod open_confirm_dialog;
pub mod pane_header;
pub mod panel_chrome;
pub mod project_dialog;
pub mod project_settings_view;
pub mod project_target_dialog;
pub mod provider_view;
mod quad_builder;
pub mod relay_pan_hint;
pub mod relay_wrap;
pub mod scheduled_input;
pub mod scrollbar;
pub mod selection_text;
pub mod session_connect_dialog;
pub mod session_history_dialog;
pub mod session_view;
pub mod settings_controls;
pub mod settings_overlay;
pub mod side_panel;
pub mod sidebar;
pub mod sparkle;
pub mod ssh_host_dialog;
pub mod standard_text_edit;
pub mod style;
pub mod tab_bar;
mod tab_scroll;
pub mod terminal_shader;
pub mod terminal_state;
pub mod terminal_viewport;
pub mod test_request_dialog;
pub mod theme_ext;
pub mod tool_icon;
pub mod upload_overlay;

pub use activity_bar::{SideViewKind, activity_bar};
pub use agent_dock::{
    LauncherAnchor, SessionActionsAnchor, agent_dock_view, dock_actions, launcher_overlay,
    migration_checklist_panel, session_actions_card_left, session_actions_overlay,
};
pub use badges::{badge, chip, status_dot};
pub use chrome::{
    AgentStatusCounts, CaptionAction, InterfaceScaleActions, StatusBarAction, StatusInput,
    StatusSegment, TitleControl, caption_action, control_order, controls_leading, empty_pane_hint,
    interface_scale_label, shortcut_overlay, status_bar, status_segments, title_bar,
};
pub use command_palette::{PALETTE_INPUT_ID, PaletteMsgs, command_palette};
pub use context_menu::{ContextMenuItem, context_menu};
pub use drop_overlay::{DropPreview, drop_overlay};
pub use exit_confirmation::exit_confirmation;
pub use exit_footer::{FooterTone, exit_footer, notice_footer};
pub use find_bar::{FIND_INPUT_ID, FindBarMessages, find_bar};
pub use icon_art::{
    BUILTIN_ICONS, BuiltinIcon, ICON_FILE_EXTENSIONS, IconArt, MAX_ICON_FILE_BYTES,
};
pub use icons::Icon;
pub use launch_config_dialog::{
    LaunchConfigState, ProviderEntry as LaunchProviderEntry, apply_preset, launch_config_dialog,
    presets_for_tool,
};
pub use layout::{LayoutScale, SidePanelSizing};
pub use list::{empty_state, error_state, list_row, loading_state, panel_header};
pub use live_share_join_dialog::{
    LIVE_SHARE_INVITE_INPUT_ID, LiveShareJoinMsgs, LiveShareRecentItem, LiveShareRecentStatus,
    live_share_join_dialog,
};
pub use live_share_start_dialog::{
    LIVE_SHARE_SERVER_INPUT_ID, LiveShareServerMode, LiveShareServerOption, LiveShareStartMsgs,
    live_share_start_dialog,
};
pub use location_picker::{LocationPickerSshField, location_picker};
pub use modal::{modal_card_style, modal_shell};
pub use native_terminal_frame::{
    NativeTerminalFramePhase, NativeTerminalFramePump, NativeWindowFrameEvent,
    native_terminal_window_frame_event,
};
pub use open_confirm_dialog::open_confirm_dialog;
pub use pane_header::{PaneHeaderInfo, pane_header};
pub use panel_chrome::panel_chrome;
pub use project_dialog::{ProjectField, project_dialog};
pub use project_settings_view::{project_actions, project_settings_view};
pub use project_target_dialog::project_target_dialog;
pub use provider_view::{
    DeviceFlowState, EditField, ProviderEditState, ProviderViewEntry, provider_dialog,
    provider_list_view,
};
pub use relay_pan_hint::relay_pan_hint_overlay;
pub use scheduled_input::{scheduled_input_dialog, scheduled_input_list};
pub use scrollbar::Scrollbar;
pub use selection_text::{
    SelectionEditPlan, build_logical_lines, cursor_adjacent_selection_edit_plan,
    render_selection_to_string,
};
pub use session_connect_dialog::{
    SessionConnectDialogModel, SessionConnectRow, session_connect_dialog,
};
pub use session_history_dialog::session_history_dialog;
pub use session_view::{SESSIONS_VISIBLE_LIMIT, SessionViewState, ToolGroupState, session_view};
pub use settings_overlay::{SettingsMsgs, SettingsState, settings_overlay};
pub use side_panel::{SidePanelResizeActions, clamp_panel_width, default_panel_width, side_panel};
pub use sidebar::{ProfileEntry, sidebar};
pub use sparkle::running_sparkle;
pub use ssh_host_dialog::{SshHostField, ssh_host_dialog};
pub use style::{
    SemanticTone, agent_tone, danger_hover_bg, danger_icon_button_style, icon_button_style,
    surface_container_style, tone_color, truncate_end, truncate_middle, truncate_start, with_alpha,
};
pub use tab_bar::{TabInfo, estimated_tab_edges, tab_bar};
pub use terminal_shader::reformat_nudge;
pub use terminal_state::{
    AutoScrollDir, ClickKind, FindState, LogicalLine, MatchRange, Point, SelectMode, Selection,
    TerminalEvent, TerminalState, TerminalStateHandle, new_state_handle, recompute_matches,
};
pub use test_request_dialog::test_request_dialog;
pub use theme_ext::ToIced;
pub use tool_icon::{set_tool_icon_override, tool_icon, tool_icon_bytes};
pub use upload_overlay::{UploadOverlayInput, upload_overlay};
