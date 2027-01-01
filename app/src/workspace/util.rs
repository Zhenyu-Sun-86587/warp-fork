use std::sync::OnceLock;

use cloud_objects::ids::ServerId;
use pathfinder_color::ColorU;
use serde::{Deserialize, Serialize};
use settings::Setting as _;
use warp_core::ui::appearance::Appearance;
use warp_core::ui::color::coloru_with_opacity;
use warp_core::ui::color::contrast::relative_luminance;
use warp_core::ui::icons::Icon;
use warp_core::ui::theme::{Fill, WarpTheme};
use warpui::elements::{
    BackdropGlass, Border, CornerRadius, Fill as ElementFill, MouseStateHandle, Radius, SpecularRim,
};
use warpui::platform::{WindowLiquidGlassConfig, WindowLiquidGlassStyle};
use warpui::{AppContext, EntityId, SingletonEntity, ViewContext, ViewHandle, WindowId};

use super::OneTimeModalModel;
use crate::menu::{MenuItem, MenuItemFields};
use crate::pane_group::PaneId;
use crate::terminal::TerminalView;
use crate::window_settings::WindowSettings;
use crate::workspace::tab_group::TabGroupId;
use crate::workspace::{Workspace, WorkspaceAction};
use crate::workspaces::team::Team;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
/// What composes a pane (i.e. the pane group and the pane itself).
pub struct PaneViewLocator {
    pub pane_group_id: EntityId,
    pub pane_id: PaneId,
}

#[derive(Default)]
pub(super) struct WorkspaceMouseStates {
    pub(super) new_tab_button: MouseStateHandle,
    pub(super) new_tab_menu: MouseStateHandle,
    pub(super) new_tab: MouseStateHandle,
    pub(super) overflow_button: MouseStateHandle,
    pub(super) banner_button: MouseStateHandle,
    pub(super) banner_secondary_button: MouseStateHandle,
    pub(super) more_info_banner_button: MouseStateHandle,
    pub(super) resource_center_icon: MouseStateHandle,
    pub(super) ai_tab_bar_button: MouseStateHandle,
    pub(super) agent_management_view_button: MouseStateHandle,
    pub(super) left_panel_icon: MouseStateHandle,
    pub(super) settings_icon: MouseStateHandle,
    pub(super) dismiss_banner_button: MouseStateHandle,
    pub(super) offline_icon: MouseStateHandle,
    pub(super) avatar_icon: MouseStateHandle,
    pub(super) header_dimming: MouseStateHandle,
    pub(super) right_panel_icon: MouseStateHandle,
    pub(super) notifications_mailbox: MouseStateHandle,
    pub(super) session_config_tab_config_chip_close: MouseStateHandle,
    pub(super) tools_panel_icon: MouseStateHandle,
    pub(super) title_bar_search_bar: MouseStateHandle,
    pub(super) team_switcher_pill: MouseStateHandle,
    #[cfg(target_family = "wasm")]
    pub(super) warp_logo: MouseStateHandle,
}

#[derive(Debug)]
pub enum WelcomeTipsViewState {
    Unavailable,
    Available { is_popup_open: bool },
}

impl WelcomeTipsViewState {
    pub fn is_popup_open(&self) -> bool {
        matches!(
            self,
            WelcomeTipsViewState::Available {
                is_popup_open: true,
                ..
            }
        )
    }

    pub fn close_popup(&mut self) {
        if let WelcomeTipsViewState::Available { is_popup_open, .. } = self {
            *is_popup_open = false;
        }
    }

    pub fn toggle_popup(&mut self) {
        if let WelcomeTipsViewState::Available { is_popup_open, .. } = self {
            *is_popup_open = !*is_popup_open;
        }
    }
}

// TODO change this struct to enum (as we can only have 1 of them set to true at a time)
#[derive(Clone, Copy, Debug, Default)]
pub struct WorkspaceState {
    pub is_palette_open: bool,
    pub is_ctrl_tab_palette_open: bool,
    pub is_theme_chooser_open: bool,
    pub is_theme_creator_modal_open: bool,
    pub is_theme_deletion_modal_open: bool,
    pub is_changelog_modal_open: bool,
    pub is_tab_being_dragged: bool,
    pub is_reward_modal_open: bool,
    pub is_launch_config_save_modal_open: bool,
    pub is_resource_center_open: bool,
    pub is_command_search_open: bool,
    pub is_warp_drive_open: bool,
    pub is_ai_assistant_panel_open: bool,
    pub is_agent_management_popup_open: bool,
    pub is_auth_override_modal_open: bool,
    pub is_require_login_modal_open: bool,
    pub is_workflow_modal_open: bool,
    pub is_prompt_editor_open: bool,
    pub is_agent_toolbar_editor_open: bool,
    pub is_header_toolbar_editor_open: bool,
    pub is_import_modal_open: bool,
    pub is_close_session_confirmation_dialog_open: bool,
    pub is_rewind_confirmation_dialog_open: bool,
    pub is_delete_conversation_confirmation_dialog_open: bool,
    pub is_native_quit_modal_open: bool,
    pub is_shared_objects_creation_denied_modal_open: bool,
    pub is_suggested_agent_mode_workflow_modal_open: bool,
    pub is_suggested_rule_modal_open: bool,
    pub is_enable_auto_reload_modal_open: bool,
    pub is_notification_mailbox_open: bool,
    pub is_agent_management_view_open: bool,
    pub is_codex_modal_open: bool,
    pub is_cloud_agent_capacity_modal_open: bool,
    pub is_prompt_suggestions_unavailable_modal_open: bool,
    pub is_tab_config_params_modal_open: bool,
    pub is_session_config_modal_open: bool,
    pub is_new_worktree_modal_open: bool,
    pub is_remove_tab_config_dialog_open: bool,
    /// Whether the transcript details panel is open (WASM only, for conversation transcript viewing).
    pub is_transcript_details_panel_open: bool,
    tab_being_renamed: Option<usize>, // The index of the tab being renamed
    pane_being_renamed: Option<PaneViewLocator>,
    /// The tab group whose header is currently being renamed inline.
    tab_group_being_renamed: Option<TabGroupId>,
}

impl WorkspaceState {
    pub fn is_any_non_terminal_view_open(&self, app: &AppContext) -> bool {
        self.is_any_modal_open(app)
            || self.is_theme_chooser_open
            || self.is_ai_assistant_panel_open
            || self.is_workflow_modal_open
            || self.is_warp_drive_open
    }

    pub fn is_any_non_palette_modal_open(&self, app: &AppContext) -> bool {
        self.is_theme_creator_modal_open
            || self.is_theme_deletion_modal_open
            || self.is_changelog_modal_open
            || self.tab_being_renamed.is_some()
            || self.pane_being_renamed.is_some()
            || self.tab_group_being_renamed.is_some()
            || self.is_reward_modal_open
            || self.is_launch_config_save_modal_open
            || self.is_command_search_open
            || self.is_prompt_editor_open
            || self.is_agent_toolbar_editor_open
            || self.is_header_toolbar_editor_open
            || self.is_agent_management_popup_open
            || self.is_import_modal_open
            || self.is_shared_objects_creation_denied_modal_open
            || self.is_suggested_rule_modal_open
            || self.is_suggested_agent_mode_workflow_modal_open
            || self.is_enable_auto_reload_modal_open
            || self.is_codex_modal_open
            || self.is_cloud_agent_capacity_modal_open
            || self.is_prompt_suggestions_unavailable_modal_open
            || self.is_tab_config_params_modal_open
            || self.is_session_config_modal_open
            || self.is_new_worktree_modal_open
            || self.is_remove_tab_config_dialog_open
            || {
                let one_time_modal = OneTimeModalModel::as_ref(app);
                one_time_modal.is_oz_launch_modal_open()
                    || one_time_modal.is_build_plan_migration_modal_open()
            }
    }

    /// Returns whether any modal (sitting over terminal views) is open.
    pub fn is_any_modal_open(&self, app: &AppContext) -> bool {
        self.is_any_non_palette_modal_open(app)
            || self.is_palette_open
            || self.is_ctrl_tab_palette_open
    }

    pub fn close_all_modals(&mut self) {
        self.is_palette_open = false;
        self.is_ctrl_tab_palette_open = false;
        self.is_theme_creator_modal_open = false;
        self.is_theme_deletion_modal_open = false;
        self.is_changelog_modal_open = false;
        self.tab_being_renamed = None;
        self.pane_being_renamed = None;
        self.tab_group_being_renamed = None;
        self.is_reward_modal_open = false;
        self.is_launch_config_save_modal_open = false;
        self.is_command_search_open = false;
        self.is_workflow_modal_open = false;
        self.is_prompt_editor_open = false;
        self.is_agent_toolbar_editor_open = false;
        self.is_header_toolbar_editor_open = false;
        self.is_import_modal_open = false;
        self.is_shared_objects_creation_denied_modal_open = false;
        self.is_auth_override_modal_open = false;
        self.is_require_login_modal_open = false;
        self.is_suggested_rule_modal_open = false;
        self.is_suggested_agent_mode_workflow_modal_open = false;
        self.is_enable_auto_reload_modal_open = false;
        self.is_codex_modal_open = false;
        self.is_cloud_agent_capacity_modal_open = false;
        self.is_prompt_suggestions_unavailable_modal_open = false;
        self.is_tab_config_params_modal_open = false;
        self.is_session_config_modal_open = false;
        self.is_new_worktree_modal_open = false;
        self.is_remove_tab_config_dialog_open = false;
    }

    pub fn is_right_panel_open(&self) -> bool {
        self.is_resource_center_open || self.is_ai_assistant_panel_open
    }

    pub fn is_left_panel_open(&self) -> bool {
        self.is_theme_chooser_open
    }

    pub fn close_all_left_panels(&mut self) {
        self.is_warp_drive_open = false;
        self.is_theme_chooser_open = false;
    }

    pub fn is_tab_being_renamed(&self) -> bool {
        self.tab_being_renamed.is_some()
    }

    pub fn set_tab_being_renamed(&mut self, index: usize) {
        self.tab_being_renamed = Some(index);
        self.pane_being_renamed = None;
        self.tab_group_being_renamed = None;
    }

    pub fn clear_tab_being_renamed(&mut self) {
        self.tab_being_renamed = None;
    }

    pub fn tab_being_renamed(&self) -> Option<usize> {
        self.tab_being_renamed
    }

    pub fn is_pane_being_renamed(&self, pane: PaneViewLocator) -> bool {
        self.pane_being_renamed == Some(pane)
    }

    pub fn is_any_pane_being_renamed(&self) -> bool {
        self.pane_being_renamed.is_some()
    }

    pub fn set_pane_being_renamed(&mut self, pane: PaneViewLocator) {
        self.pane_being_renamed = Some(pane);
        self.tab_being_renamed = None;
        self.tab_group_being_renamed = None;
    }

    pub fn clear_pane_being_renamed(&mut self) {
        self.pane_being_renamed = None;
    }

    pub fn pane_being_renamed(&self) -> Option<PaneViewLocator> {
        self.pane_being_renamed
    }

    pub fn is_tab_group_being_renamed(&self, group_id: TabGroupId) -> bool {
        self.tab_group_being_renamed == Some(group_id)
    }

    pub fn is_any_tab_group_being_renamed(&self) -> bool {
        self.tab_group_being_renamed.is_some()
    }

    pub fn set_tab_group_being_renamed(&mut self, group_id: TabGroupId) {
        self.tab_group_being_renamed = Some(group_id);
        self.tab_being_renamed = None;
        self.pane_being_renamed = None;
    }

    pub fn clear_tab_group_being_renamed(&mut self) {
        self.tab_group_being_renamed = None;
    }

    pub fn tab_group_being_renamed(&self) -> Option<TabGroupId> {
        self.tab_group_being_renamed
    }
}

/// Used to represent left and right movement for tabs in WorkspaceActions
#[derive(PartialEq, Eq, Clone, Serialize, Deserialize, Copy)]
pub enum TabMovement {
    Left,
    Right,
}

/// Fallback behavior for when a terminal input is needed, but none are available.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalSessionFallbackBehavior {
    /// Never open a new terminal session; fail if there is not an active session with no running
    /// command.
    RequireExisting,
    /// Open a new terminal session if and only if there is no active session. If the active
    /// session is busy, fail.
    #[default]
    OpenIfNone,
    /// Open a new terminal session if there is active session OR if the active session is busy.
    OpenIfNeeded,
}

/// Given a [`WindowId`], see if its [`Workspace`] contains an active [`TerminalView`] and return
/// that.
///
/// Note that "active" is not the same as "focused" in Warp's pane management.
pub fn active_terminal_in_window<T, F>(
    window_id: WindowId,
    ctx: &mut AppContext,
    update: F,
) -> Option<T>
where
    F: FnOnce(&mut TerminalView, &mut ViewContext<TerminalView>) -> T,
{
    ctx.views_of_type::<Workspace>(window_id)
        .as_ref()
        .and_then(|v| v.first())
        .and_then(|handle| {
            handle.update(ctx, |workspace, w_ctx| {
                workspace
                    .active_tab_pane_group()
                    .update(w_ctx, |active_group, a_ctx| {
                        active_group
                            .active_session_view(a_ctx)
                            .map(|terminal| terminal.update(a_ctx, update))
                    })
            })
        })
}

/// Check if two terminal views are in the same tab pane group.
///
/// Returns true if both terminal views are in the same tab, false otherwise.
pub fn is_terminal_view_in_same_tab(
    terminal_view_id_1: &EntityId,
    terminal_view_id_2: &EntityId,
    app: &AppContext,
) -> bool {
    if terminal_view_id_1 == terminal_view_id_2 {
        return true;
    }
    let Some(active_window) = app.windows().active_window() else {
        return false;
    };
    let Some(workspace) = app
        .views_of_type::<Workspace>(active_window)
        .and_then(|views| views.first().cloned())
    else {
        return false;
    };
    let workspace = workspace.as_ref(app);
    workspace
        .list_tab_pane_groups(app)
        .into_iter()
        .any(|tab_pane_group| {
            tab_pane_group.terminal_ids.contains(terminal_view_id_1)
                && tab_pane_group.terminal_ids.contains(terminal_view_id_2)
        })
}

/// Returns the active terminal session view in the active tab. This is used as the target for any
/// selections in the adjacent editor.
pub fn get_context_target_terminal_view(
    window_id: WindowId,
    ctx: &AppContext,
) -> Option<ViewHandle<TerminalView>> {
    ctx.views_of_type::<Workspace>(window_id)
        .as_ref()
        .and_then(|v| v.first())
        .and_then(|handle| {
            handle.read(ctx, |workspace, w_ctx| {
                workspace
                    .active_tab_pane_group()
                    .read(w_ctx, |active_group, a_ctx| {
                        active_group.active_session_view(a_ctx)
                    })
            })
        })
}

pub fn get_terminal_background_fill(
    window_id: WindowId,
    app: &AppContext,
) -> warpui::elements::Fill {
    let theme = Appearance::as_ref(app).theme();
    let terminal_opacity = get_terminal_background_opacity(window_id, app);
    theme.background().with_opacity(terminal_opacity).into()
}

pub(crate) fn macos_liquid_glass_enabled() -> bool {
    macos_liquid_glass_environment_config().enabled
}

pub(crate) fn macos_liquid_glass_enabled_for_settings(settings: &WindowSettings) -> bool {
    cfg!(target_os = "macos")
        && (*settings.macos_liquid_glass_enabled || macos_liquid_glass_enabled())
}

pub(crate) fn is_dark_theme(theme: &WarpTheme) -> bool {
    relative_luminance(theme.background().into_solid()) <= 0.2
}

/// Inset margin (in logical points) separating the floating terminal card from the native
/// Liquid Glass window frame. Matches macOS concentricity (`R_card = R_window - inset`).
pub(crate) const MACOS_LIQUID_GLASS_FLOATING_CARD_INSET: f32 = 6.0;

// Floating content card defaults (Rex-style layered hierarchy: richly frosted dark/light glass
// chrome for the sidebar, header, and split gutters around crisp high-contrast rounded pane cards).
const MACOS_LIQUID_GLASS_DARK_CARD_DEFAULT_OPACITY: u8 = 90;
const MACOS_LIQUID_GLASS_LIGHT_CARD_DEFAULT_OPACITY: u8 = 92;
const MACOS_LIQUID_GLASS_PANEL_OPACITY: u8 = 84;
const MACOS_LIQUID_GLASS_CLEAR_LIGHT_MASK_OPACITY: u8 = 18;
const MACOS_LIQUID_GLASS_CLEAR_DARK_MASK_OPACITY: u8 = 26;

#[derive(Clone, Copy)]
struct MacosLiquidGlassEnvironmentConfig {
    enabled: bool,
    style: Option<WindowLiquidGlassStyle>,
    transparency: Option<u8>,
    opacity: Option<u8>,
}

static MACOS_LIQUID_GLASS_ENVIRONMENT_CONFIG: OnceLock<MacosLiquidGlassEnvironmentConfig> =
    OnceLock::new();

fn macos_liquid_glass_environment_config() -> &'static MacosLiquidGlassEnvironmentConfig {
    MACOS_LIQUID_GLASS_ENVIRONMENT_CONFIG.get_or_init(|| MacosLiquidGlassEnvironmentConfig {
        enabled: cfg!(target_os = "macos")
            && std::env::var_os("WARP_MACOS_LIQUID_GLASS").is_some_and(|value| value == "1"),
        style: std::env::var("WARP_MACOS_LIQUID_GLASS_STYLE")
            .ok()
            .and_then(|value| match value.as_str() {
                "clear" => Some(WindowLiquidGlassStyle::Clear),
                "regular" => Some(WindowLiquidGlassStyle::Regular),
                _ => None,
            }),
        transparency: std::env::var("WARP_MACOS_LIQUID_GLASS_TRANSPARENCY")
            .ok()
            .and_then(|value| value.parse::<u8>().ok()),
        opacity: std::env::var("WARP_MACOS_LIQUID_GLASS_OPACITY")
            .ok()
            .and_then(|value| value.parse::<u8>().ok()),
    })
}

pub(crate) fn macos_liquid_glass_style_for_settings(
    settings: &WindowSettings,
) -> WindowLiquidGlassStyle {
    macos_liquid_glass_environment_config()
        .style
        .unwrap_or_else(|| settings.macos_liquid_glass_style.as_window_style())
}

/// Builds the native macOS `NSGlassEffectView` / `NSWindow.appearance` configuration synchronized
/// with Warp's active theme and window settings.
pub(crate) fn macos_liquid_glass_window_config(
    settings: &WindowSettings,
    theme: &WarpTheme,
) -> WindowLiquidGlassConfig {
    let enabled = macos_liquid_glass_enabled_for_settings(settings);
    let style = macos_liquid_glass_style_for_settings(settings);
    let is_dark = is_dark_theme(theme);
    let base_bg = theme.background().into_solid();
    let tint_alpha = match (style, is_dark) {
        (WindowLiquidGlassStyle::Regular, true) => 42,
        (WindowLiquidGlassStyle::Regular, false) => 28,
        (WindowLiquidGlassStyle::Clear, true) => 50,
        (WindowLiquidGlassStyle::Clear, false) => 34,
    };
    let tint_color = enabled.then_some(ColorU::new(base_bg.r, base_bg.g, base_bg.b, tint_alpha));

    WindowLiquidGlassConfig {
        enabled,
        style,
        is_dark,
        tint_color,
    }
}

/// Live-updates native Liquid Glass appearance, style, and theme tint on all open windows.
pub(crate) fn sync_all_windows_liquid_glass(ctx: &AppContext) {
    let window_settings = WindowSettings::as_ref(ctx);
    let theme = Appearance::as_ref(ctx).theme();
    let config = macos_liquid_glass_window_config(window_settings, theme);
    ctx.windows().set_all_windows_liquid_glass(config);
}

pub(crate) fn macos_liquid_glass_background_opacity(
    configured_opacity: u8,
    configured_opacity_is_explicit: bool,
) -> u8 {
    let config = macos_liquid_glass_environment_config();
    if let Some(transparency) = config.transparency {
        return 100 - transparency.min(100);
    }

    config
        .opacity
        .or_else(|| configured_opacity_is_explicit.then_some(configured_opacity))
        .unwrap_or(MACOS_LIQUID_GLASS_DARK_CARD_DEFAULT_OPACITY)
        .min(100)
}

pub(crate) fn macos_liquid_glass_content_opacity(
    theme: &WarpTheme,
    configured_opacity: u8,
    configured_opacity_is_explicit: bool,
) -> u8 {
    let config = macos_liquid_glass_environment_config();
    if let Some(transparency) = config.transparency {
        return 100 - transparency.min(100);
    }
    if let Some(opacity) = config.opacity {
        return opacity.min(100);
    }
    if configured_opacity_is_explicit {
        return configured_opacity.min(100);
    }
    if is_dark_theme(theme) {
        MACOS_LIQUID_GLASS_DARK_CARD_DEFAULT_OPACITY
    } else {
        MACOS_LIQUID_GLASS_LIGHT_CARD_DEFAULT_OPACITY
    }
}

/// Returns the concentric corner radius for floating content cards inside a Liquid Glass window
/// (`0` in fullscreen so content fills the screen cleanly).
pub(crate) fn macos_liquid_glass_card_corner_radius(
    window_id: WindowId,
    app: &AppContext,
) -> CornerRadius {
    let outer_radius = app.windows().window_corner_radius_px(window_id);
    let inner_radius = if outer_radius <= 0.0 {
        0.0
    } else {
        (outer_radius - MACOS_LIQUID_GLASS_FLOATING_CARD_INSET).max(8.0)
    };
    CornerRadius::with_all(Radius::Pixels(inner_radius))
}

pub(crate) fn is_window_fullscreen(window_id: WindowId, app: &AppContext) -> bool {
    app.windows()
        .platform_window(window_id)
        .is_some_and(|w| w.is_fullscreen())
}

/// Computes the frosted glass chrome opacity (0..=100) for the unified outer window shell
/// (left sidebar, top header bar, outer inset frame, and split-pane gutters). Keeps the sidebar
/// deeply frosted and readable over bright wallpapers while staying distinctly lighter than the
/// floating terminal cards.
pub(crate) fn macos_liquid_glass_chrome_opacity(
    theme: &WarpTheme,
    window_settings: &WindowSettings,
) -> u8 {
    let target_card_opacity = macos_liquid_glass_content_opacity(
        theme,
        *window_settings.background_opacity,
        window_settings.background_opacity.is_value_explicitly_set(),
    );
    let is_dark = is_dark_theme(theme);
    let style = macos_liquid_glass_style_for_settings(window_settings);
    let (scale, min_opacity, max_opacity) = match (style, is_dark) {
        (WindowLiquidGlassStyle::Regular, true) => (0.68_f32, 24.0_f32, 60.0_f32),
        (WindowLiquidGlassStyle::Regular, false) => (0.70_f32, 24.0_f32, 62.0_f32),
        (WindowLiquidGlassStyle::Clear, true) => (0.44_f32, 14.0_f32, 34.0_f32),
        (WindowLiquidGlassStyle::Clear, false) => (0.44_f32, 14.0_f32, 36.0_f32),
    };
    ((target_card_opacity as f32) * scale)
        .round()
        .clamp(min_opacity, max_opacity) as u8
}

/// Frosted glass fill for the outer window shell (sidebar, top chrome, and split gutters).
/// Dark themes tint directly from `theme.background()` without lifting channels so deep navy or
/// ink palettes keep their true hue while staying lighter than pane cards through lower opacity.
pub(crate) fn macos_liquid_glass_chrome_fill(
    theme: &WarpTheme,
    window_settings: &WindowSettings,
) -> Fill {
    let opacity = macos_liquid_glass_chrome_opacity(theme, window_settings);
    if is_dark_theme(theme) {
        theme.background().with_opacity(opacity)
    } else {
        theme.surface_1().with_opacity(opacity)
    }
}

/// Computes the Porter-Duff compensated pane card layer opacity painted on top of the outer
/// `chrome_opacity` shell so the combined visual opacity of the floating terminal card matches
/// the user's configured target opacity cleanly without double-stacking darkness.
pub(crate) fn macos_liquid_glass_pane_layer_opacity(
    target_card_opacity: u8,
    chrome_opacity: u8,
) -> u8 {
    let target = (target_card_opacity.min(100) as f32) / 100.0;
    let chrome = (chrome_opacity.min(100) as f32) / 100.0;
    if target <= chrome {
        return 0;
    }
    if chrome >= 0.99 {
        return 100;
    }
    (((target - chrome) / (1.0 - chrome)) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8
}

/// Surface fill for each floating terminal/content pane card over the Liquid Glass chrome shell.
pub(crate) fn macos_liquid_glass_card_fill(
    theme: &WarpTheme,
    window_settings: &WindowSettings,
) -> Fill {
    let target_opacity = macos_liquid_glass_content_opacity(
        theme,
        *window_settings.background_opacity,
        window_settings.background_opacity.is_value_explicitly_set(),
    );
    let chrome_opacity = macos_liquid_glass_chrome_opacity(theme, window_settings);
    let layer_opacity = macos_liquid_glass_pane_layer_opacity(target_opacity, chrome_opacity);
    theme.background().with_opacity(layer_opacity)
}

fn mix_channel(a: u8, b: u8, weight_b_pct: u16) -> u8 {
    (((a as u16) * (100 - weight_b_pct) + (b as u16) * weight_b_pct) / 100) as u8
}

/// Directional SDF glass specular rim for floating pane cards (Rex-style Specular highlights and
/// Reflect highlighted edges). Combines a crisp outer contact groove with luminous curved corner
/// catchlights, gently blending the theme accent when `is_focused_in_split` is true.
pub(crate) fn macos_liquid_glass_pane_specular_rim(
    theme: &WarpTheme,
    is_focused_in_split: bool,
) -> SpecularRim {
    if is_dark_theme(theme) {
        let highlight_color = if is_focused_in_split {
            let accent = theme.accent().into_solid();
            ColorU::new(
                mix_channel(228, accent.r, 32),
                mix_channel(242, accent.g, 32),
                mix_channel(255, accent.b, 32),
                255,
            )
        } else {
            ColorU::new(220, 238, 255, 255)
        };
        SpecularRim {
            highlight_color,
            outer_hairline_color: ColorU::new(0, 4, 10, 115),
            rim_width: 1.15,
            hairline_width: 0.5,
            intensity: if is_focused_in_split { 0.54 } else { 0.44 },
            corner_boost: if is_focused_in_split { 0.72 } else { 0.64 },
        }
    } else {
        let highlight_color = if is_focused_in_split {
            let accent = theme.accent().into_solid();
            ColorU::new(
                mix_channel(255, accent.r, 28),
                mix_channel(255, accent.g, 28),
                mix_channel(255, accent.b, 28),
                255,
            )
        } else {
            ColorU::new(255, 255, 255, 255)
        };
        SpecularRim {
            highlight_color,
            outer_hairline_color: ColorU::new(0, 0, 0, 42),
            rim_width: 1.15,
            hairline_width: 0.5,
            intensity: if is_focused_in_split { 0.72 } else { 0.62 },
            corner_boost: 0.58,
        }
    }
}

/// Directional SDF glass specular rim for secondary floating cards and side panels.
pub(crate) fn macos_liquid_glass_card_specular_rim(theme: &WarpTheme) -> SpecularRim {
    macos_liquid_glass_pane_specular_rim(theme, false)
}

/// Delicate SDF glass specular rim for active sidebar pills and the titlebar search capsule.
pub(crate) fn macos_liquid_glass_pill_specular_rim(theme: &WarpTheme) -> SpecularRim {
    if is_dark_theme(theme) {
        SpecularRim {
            highlight_color: ColorU::new(224, 240, 255, 255),
            outer_hairline_color: ColorU::new(0, 4, 10, 56),
            rim_width: 1.0,
            hairline_width: 0.4,
            intensity: 0.36,
            corner_boost: 0.54,
        }
    } else {
        SpecularRim {
            highlight_color: ColorU::new(255, 255, 255, 255),
            outer_hairline_color: ColorU::new(0, 0, 0, 24),
            rim_width: 1.0,
            hairline_width: 0.4,
            intensity: 0.55,
            corner_boost: 0.50,
        }
    }
}

/// Frosted pill highlight fill for active sidebar rows over Liquid Glass chrome.
pub(crate) fn macos_liquid_glass_sidebar_selected_fill(theme: &WarpTheme) -> Fill {
    if is_dark_theme(theme) {
        Fill::Solid(ColorU::new(255, 255, 255, 28))
    } else {
        Fill::Solid(ColorU::new(0, 0, 0, 18))
    }
}

/// Directional SDF glass specular rim along the outer window perimeter.
pub(crate) fn macos_liquid_glass_window_specular_rim(theme: &WarpTheme) -> SpecularRim {
    if is_dark_theme(theme) {
        SpecularRim {
            highlight_color: ColorU::new(224, 240, 255, 255),
            outer_hairline_color: ColorU::transparent_black(),
            rim_width: 1.2,
            hairline_width: 0.0,
            intensity: 0.48,
            corner_boost: 0.68,
        }
    } else {
        SpecularRim {
            highlight_color: ColorU::new(255, 255, 255, 255),
            outer_hairline_color: ColorU::transparent_black(),
            rim_width: 1.2,
            hairline_width: 0.0,
            intensity: 0.72,
            corner_boost: 0.62,
        }
    }
}

/// Transparent toolbar fill so the top chrome reveals the native macOS Liquid Glass directly.
pub(crate) fn macos_liquid_glass_toolbar_fill() -> ElementFill {
    ElementFill::None
}

/// Transparent vertical-tabs sidebar fill so the left navigation chrome reveals the native macOS
/// Liquid Glass directly (Rex-style floating layered sidebar).
pub(crate) fn macos_liquid_glass_sidebar_fill() -> ElementFill {
    ElementFill::None
}

/// Floating utility panel fill (Resource Center, AI Assistant, Theme Chooser) over native glass.
pub(crate) fn macos_liquid_glass_panel_fill(theme: &WarpTheme) -> Fill {
    theme
        .surface_1()
        .with_opacity(MACOS_LIQUID_GLASS_PANEL_OPACITY)
}

/// Subtle dimming veil used only when rendering over Clear glass or a background image.
pub(crate) fn macos_liquid_glass_dimming_fill(theme: &WarpTheme) -> Fill {
    let opacity = if is_dark_theme(theme) {
        MACOS_LIQUID_GLASS_CLEAR_DARK_MASK_OPACITY
    } else {
        MACOS_LIQUID_GLASS_CLEAR_LIGHT_MASK_OPACITY
    };
    Fill::Solid(coloru_with_opacity(ColorU::new(0, 0, 0, 255), opacity))
}

/// Returns real-time Metal refraction parameters for in-window floating overlays (Command Palette,
/// modals, dropdowns, popovers, toasts) so they refract live terminal content underneath.
pub(crate) fn macos_liquid_glass_overlay_backdrop(
    theme: &WarpTheme,
    settings: &WindowSettings,
) -> Option<BackdropGlass> {
    if !macos_liquid_glass_enabled_for_settings(settings) {
        return None;
    }

    let is_dark = is_dark_theme(theme);
    let style = macos_liquid_glass_style_for_settings(settings);
    let base = theme.surface_2().into_solid();
    let tint_alpha = match (style, is_dark) {
        (WindowLiquidGlassStyle::Regular, true) => 152,
        (WindowLiquidGlassStyle::Regular, false) => 168,
        (WindowLiquidGlassStyle::Clear, true) => 116,
        (WindowLiquidGlassStyle::Clear, false) => 132,
    };
    let tint = ColorU::new(base.r, base.g, base.b, tint_alpha);

    Some(match style {
        WindowLiquidGlassStyle::Regular => BackdropGlass::regular(tint, is_dark),
        WindowLiquidGlassStyle::Clear => BackdropGlass::clear(tint, is_dark),
    })
}

/// Luminous hairline border for in-window refracting Liquid Glass overlays.
pub(crate) fn macos_liquid_glass_overlay_border(theme: &WarpTheme) -> Border {
    let rim_color = if is_dark_theme(theme) {
        ColorU::new(255, 255, 255, 42)
    } else {
        ColorU::new(255, 255, 255, 175)
    };
    Border::all(1.0).with_border_color(rim_color)
}

fn get_terminal_background_opacity(window_id: WindowId, app: &AppContext) -> u8 {
    let window_settings = WindowSettings::as_ref(app);
    if macos_liquid_glass_enabled_for_settings(window_settings) {
        return 0;
    }

    let theme = Appearance::as_ref(app).theme();
    let background_opacity = window_settings
        .background_opacity
        .effective_opacity(window_id, app);

    match theme.background_image() {
        Some(img) => {
            let opacity_ratio = background_opacity as f32 / 100.;
            // Scale the overlay opacity with the background opacity ratio.
            (((100 - img.opacity) as f32) * opacity_ratio) as u8
        }
        _ => background_opacity,
    }
}

/// Builds the team-switcher dropdown items: a "Teams" header followed by one entry per team,
/// marking the current team with a check icon.
pub fn team_switcher_menu_items(
    teams: &[Team],
    current_team_uid: Option<ServerId>,
) -> Vec<MenuItem<WorkspaceAction>> {
    let mut items = vec![
        MenuItem::Header {
            fields: MenuItemFields::new("Teams"),
            clickable: false,
            right_side_fields: None,
        },
        MenuItem::Separator,
    ];
    items.extend(teams.iter().map(|team| {
        let mut fields = MenuItemFields::new(team.name.clone())
            .with_on_select_action(WorkspaceAction::OpenNewWindowForTeam { team_uid: team.uid });
        fields = if Some(team.uid) == current_team_uid {
            fields.with_icon(Icon::Check)
        } else {
            fields.with_indent()
        };
        fields.into_item()
    }));
    items
}

#[cfg(test)]
#[path = "util_tests.rs"]
mod tests;
