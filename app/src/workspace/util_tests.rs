use pathfinder_color::ColorU;
use warp_core::ui::theme::Fill;

use super::*;
use crate::themes::default_themes::{dark_theme, light_theme};

#[test]
fn test_dimming_fill_converts_percentage_to_alpha_channel() {
    let dark = dark_theme();
    let Fill::Solid(dark_color) = macos_liquid_glass_dimming_fill(&dark) else {
        panic!("expected solid dimming fill");
    };
    // 26% of 255 is 66 (not raw 26/255).
    assert_eq!(dark_color, ColorU::new(0, 0, 0, 66));

    let light = light_theme();
    let Fill::Solid(light_color) = macos_liquid_glass_dimming_fill(&light) else {
        panic!("expected solid dimming fill");
    };
    // 18% of 255 is 45.
    assert_eq!(light_color, ColorU::new(0, 0, 0, 45));
}

#[test]
fn test_sidebar_and_toolbar_fills_are_transparent_over_native_glass() {
    assert_eq!(macos_liquid_glass_sidebar_fill(), ElementFill::None);
    assert_eq!(macos_liquid_glass_toolbar_fill(), ElementFill::None);
}

#[test]
fn test_content_opacity_respects_explicit_value_and_defaults_high() {
    let dark = dark_theme();
    let light = light_theme();
    assert!(is_dark_theme(&dark));
    assert!(!is_dark_theme(&light));
    assert_eq!(
        macos_liquid_glass_content_opacity(&dark, 100, false),
        MACOS_LIQUID_GLASS_DARK_CARD_DEFAULT_OPACITY
    );
    assert_eq!(
        macos_liquid_glass_content_opacity(&light, 100, false),
        MACOS_LIQUID_GLASS_LIGHT_CARD_DEFAULT_OPACITY
    );
    assert_eq!(macos_liquid_glass_content_opacity(&dark, 75, true), 75);
}

#[test]
fn test_pane_layer_opacity_compensates_for_chrome_shell() {
    // With 54% chrome and 88% target card opacity, 1 - (1 - 0.54) * (1 - 0.74) ≈ 0.88.
    let layer = macos_liquid_glass_pane_layer_opacity(88, 54);
    assert_eq!(layer, 74);
    assert_eq!(macos_liquid_glass_pane_layer_opacity(40, 54), 0);
    assert_eq!(macos_liquid_glass_pane_layer_opacity(100, 54), 100);
}

#[test]
fn test_specular_rim_intensities_and_split_focus_reflect_accent() {
    let dark = dark_theme();
    let base_rim = macos_liquid_glass_pane_specular_rim(&dark, false);
    let focused_rim = macos_liquid_glass_pane_specular_rim(&dark, true);
    assert!(focused_rim.intensity > base_rim.intensity);
    assert!(base_rim.hairline_width > 0.0);
    assert_ne!(focused_rim.highlight_color, base_rim.highlight_color);

    let window_rim = macos_liquid_glass_window_specular_rim(&dark);
    assert_eq!(window_rim.hairline_width, 0.0);
    assert!(window_rim.corner_boost > 0.0);
}
