//! Shared appearance for the light and dark versions of the desktop UI.

use eframe::egui::{self, Color32, Stroke, TextStyle, Theme, Visuals};

pub fn install(ctx: &egui::Context) {
    ctx.set_visuals_of(Theme::Light, light_visuals());
    ctx.set_visuals_of(Theme::Dark, dark_visuals());
    ctx.all_styles_mut(|style| {
        for (text_style, font) in &mut style.text_styles {
            font.size = match text_style {
                TextStyle::Small => 11.0,
                TextStyle::Body | TextStyle::Button | TextStyle::Monospace => 14.0,
                _ => font.size,
            };
        }
    });
}

fn light_visuals() -> Visuals {
    let mut visuals = Visuals::light();
    let text = Color32::from_rgb(32, 43, 58);
    let surface = Color32::from_rgb(248, 250, 252);
    let border = Stroke::new(1.0, Color32::from_rgb(119, 133, 149));
    let accent = Color32::from_rgb(22, 76, 128);

    visuals.panel_fill = surface;
    visuals.window_fill = surface;
    visuals.window_stroke.color = Color32::from_rgb(162, 175, 190);
    visuals.weak_text_color = Some(Color32::from_rgb(73, 86, 103));
    visuals.faint_bg_color = Color32::from_rgb(237, 242, 247);
    visuals.hyperlink_color = Color32::from_rgb(20, 77, 144);
    visuals.warn_fg_color = Color32::from_rgb(124, 69, 5);
    visuals.error_fg_color = Color32::from_rgb(161, 28, 49);
    visuals.selection.bg_fill = Color32::from_rgb(189, 219, 250);
    visuals.selection.stroke.color = accent;
    visuals.text_cursor.stroke.color = accent;

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.fg_stroke.color = text;
    widgets.noninteractive.bg_stroke = visuals.window_stroke;
    widgets.inactive.fg_stroke.color = text;
    widgets.inactive.bg_stroke = border;
    widgets.inactive.weak_bg_fill = Color32::from_rgb(238, 242, 246);
    widgets.inactive.bg_fill = Color32::WHITE;
    widgets.hovered.bg_stroke.color = accent;
    widgets.hovered.weak_bg_fill = Color32::from_rgb(227, 237, 248);
    widgets.hovered.bg_fill = widgets.hovered.weak_bg_fill;
    widgets.active.bg_stroke.color = accent;
    widgets.active.weak_bg_fill = Color32::from_rgb(203, 223, 244);
    widgets.active.bg_fill = widgets.active.weak_bg_fill;
    widgets.open.bg_stroke = border;
    widgets.open.weak_bg_fill = widgets.hovered.weak_bg_fill;
    widgets.open.bg_fill = widgets.open.weak_bg_fill;
    visuals
}

fn dark_visuals() -> Visuals {
    let mut visuals = Visuals::dark();
    let border = Stroke::new(1.0, Color32::from_gray(137));

    visuals.weak_text_color = Some(Color32::from_rgb(189, 198, 209));
    visuals.faint_bg_color = Color32::from_gray(35);
    visuals.hyperlink_color = Color32::from_rgb(134, 189, 255);
    visuals.warn_fg_color = Color32::from_rgb(255, 194, 118);
    visuals.error_fg_color = Color32::from_rgb(255, 154, 159);
    visuals.selection.bg_fill = Color32::from_rgb(35, 72, 108);
    visuals.window_stroke.color = Color32::from_gray(98);
    visuals.widgets.noninteractive.bg_stroke = visuals.window_stroke;
    visuals.widgets.noninteractive.fg_stroke.color = Color32::from_rgb(227, 233, 239);
    visuals.widgets.inactive.bg_stroke = border;
    visuals.widgets.open.bg_stroke = border;
    visuals
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color: Color32) -> f32 {
        let [r, g, b, alpha] = egui::Rgba::from(color).to_array();
        assert_eq!(alpha, 1.0);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    #[test]
    fn text_has_contrast_on_normal_and_highlighted_surfaces() {
        let ctx = egui::Context::default();
        install(&ctx);
        for theme in [Theme::Light, Theme::Dark] {
            let visuals = &ctx.style_of(theme).visuals;
            for background in [
                visuals.panel_fill,
                visuals.faint_bg_color,
                visuals.widgets.hovered.bg_fill,
                visuals.selection.bg_fill,
                visuals.text_edit_bg_color(),
            ] {
                for text in [
                    visuals.text_color(),
                    visuals.weak_text_color(),
                    visuals.hyperlink_color,
                    visuals.warn_fg_color,
                    visuals.error_fg_color,
                    visuals.selection.stroke.color,
                ] {
                    let fg = luminance(text);
                    let bg = luminance(background);
                    let contrast = (fg.max(bg) + 0.05) / (fg.min(bg) + 0.05);
                    assert!(
                        contrast >= 4.5,
                        "{theme:?} {text:?} on {background:?} has {contrast:.2}:1 contrast"
                    );
                }
            }
        }
    }
}
