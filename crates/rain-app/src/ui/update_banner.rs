//! Non-intrusive in-app update notification banner.

use rune::{El, TextStyle, Tx, el, row, text};

use crate::app::RainApp;
use crate::ui::theme::ThemePalette;

/// Renders the dismissible update-available banner when a newer release is known.
pub fn view(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let update = state.update_state.available.as_ref()?;
    let label_style = palette.ui_font(12.5, 550.0);
    let button_style = palette.ui_font(12.0, 520.0);
    let dismiss_style = TextStyle::new(15.0, 500.0).family(rune::Family::Sans);

    let download = palette
        .style_cta(
            el().key("update-banner-download")
                .role("button")
                .label(format!("Download Rain {}", update.version))
                .px(10.0)
                .py(4.5)
                .shrink(),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_update_download();
        })
        .child(text("Download").font(button_style).color(palette.cta_fg));

    let notes = palette
        .style_control(
            el().key("update-banner-notes")
                .role("button")
                .label(format!("Release notes for Rain {}", update.version))
                .px(10.0)
                .py(4.5)
                .fill(palette.well)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .shrink(),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_update_release();
        })
        .child(text("Release Notes").font(button_style).color(palette.fg));

    let dismiss = palette
        .style_control(
            el().key("update-banner-dismiss")
                .role("button")
                .label("Dismiss update notification")
                .w(24.0)
                .h(24.0)
                .center()
                .fill(palette.well)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .shrink(),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.dismiss_available_update();
        })
        .child(text("×").font(dismiss_style).color(palette.fg_muted));

    Some(
        row()
            .key("update-available-banner")
            .w_full()
            .min_w(0.0)
            .px(16.0)
            .py(6.0)
            .gap(10.0)
            .justify_between()
            .center_y()
            .fill(palette.accent_soft)
            .border(1.0, palette.accent)
            .child(
                el().key("update-banner-label-wrap")
                    .grow(1.0)
                    .min_w(0.0)
                    .clip_x()
                    .child(
                        text(format!("Rain v{} is available", update.version))
                            .key("update-banner-label")
                            .font(label_style)
                            .color(palette.fg)
                            .truncate(),
                    ),
            )
            .child(
                row()
                    .key("update-banner-actions")
                    .gap(7.0)
                    .center_y()
                    .shrink()
                    .child(download)
                    .child(notes)
                    .child(dismiss),
            ),
    )
}
