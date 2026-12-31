//! Non-intrusive in-app update notification banner.

use rune::{El, TextStyle, Tx, col, el, row, text};

use crate::app::RainApp;
use crate::ui::theme::ThemePalette;
use crate::updater::UpdateInstallPhase;

/// Renders a thin progress bar with a keyed track, fill, and remainder so sibling layout
/// stays stable across frames.
pub(crate) fn progress_bar(palette: &ThemePalette, key: &str, fraction: f32) -> El {
    let clamped = fraction.clamp(0.0, 1.0);
    let filled = clamped.max(0.01);
    let rest = (1.0 - clamped).max(0.01);
    let mut fill = el()
        .key(format!("{key}-fill"))
        .grow(filled)
        .h(5.0)
        .fill(palette.accent);
    if let Some((c0, c1, c2)) = palette.progress_gradient {
        fill = fill.linear_gradient(
            std::f32::consts::FRAC_PI_2,
            [(0.0, c0), (0.5, c1), (1.0, c2)],
        );
    }
    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .h(5.0)
        .radius(2.5)
        .fill(palette.well)
        .clip_x()
        .child(fill)
        .child(el().key(format!("{key}-rest")).grow(rest).h(5.0))
}

/// Renders the dismissible update-available banner when a newer release is known.
pub fn view(state: &RainApp, palette: &ThemePalette) -> Option<El> {
    let update = state.update_state.available.as_ref()?;
    let phase = &state.update_state.install_phase;
    let label_style = palette.ui_font(12.5, 550.0);
    let small_style = palette.ui_font(11.5, 480.0);
    let button_style = palette.ui_font(12.0, 520.0);
    let dismiss_style = TextStyle::new(15.0, 500.0).family(rune::Family::Sans);

    let mut info = col()
        .key("update-banner-label-wrap")
        .grow(1.0)
        .min_w(0.0)
        .gap(4.0)
        .child(
            text(format!("Rain v{} is available", update.version))
                .key("update-banner-label")
                .font(label_style)
                .color(palette.fg)
                .truncate(),
        );

    match phase {
        UpdateInstallPhase::Downloading { .. }
        | UpdateInstallPhase::VerifyingChecksum
        | UpdateInstallPhase::MountingAndVerifyingSignature
        | UpdateInstallPhase::StagingBundle => {
            info = info
                .child(
                    text(phase.status_line())
                        .key("update-progress-status")
                        .font(small_style)
                        .color(palette.fg_muted)
                        .truncate(),
                )
                .child(progress_bar(
                    palette,
                    "update-progress-bar",
                    phase.progress_fraction().unwrap_or(0.0),
                ));
        }
        UpdateInstallPhase::ReadyToRelaunch { summary } => {
            info = info
                .child(
                    text(summary.clone())
                        .key("update-progress-status")
                        .font(small_style)
                        .color(palette.fg_muted)
                        .truncate(),
                )
                .child(progress_bar(palette, "update-progress-bar", 1.0));
        }
        UpdateInstallPhase::OpenedDmgFallback { message, .. } => {
            info = info.child(
                text(message.clone())
                    .key("update-fallback-msg")
                    .font(small_style)
                    .color(palette.fg_muted)
                    .wrap(),
            );
        }
        UpdateInstallPhase::Failed(message) => {
            info = info.child(
                text(message.clone())
                    .key("update-error-msg")
                    .font(small_style)
                    .color(palette.danger)
                    .wrap(),
            );
        }
        UpdateInstallPhase::Idle => {}
    }

    let install_button = |label: &str, accessible: String, palette: &ThemePalette| {
        palette
            .style_cta(
                el().key("update-banner-install")
                    .role("button")
                    .label(accessible)
                    .px(10.0)
                    .py(4.5)
                    .shrink(),
            )
            .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                app.install_available_update();
            })
            .child(
                text(label.to_owned())
                    .font(button_style)
                    .color(palette.cta_fg),
            )
    };

    let download_button = palette
        .style_control(
            el().key("update-banner-download")
                .role("button")
                .label(format!("Download Manually (Rain {})", update.version))
                .px(10.0)
                .py(4.5)
                .fill(palette.well)
                .border(1.0, palette.border)
                .hover(palette.surface_hover)
                .shrink(),
        )
        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
            app.open_update_download();
        })
        .child(
            text("Download Manually")
                .font(button_style)
                .color(palette.fg),
        );

    let notes_button = palette
        .style_control(
            el().key("update-banner-notes")
                .role("button")
                .label(format!("Release Notes for Rain {}", update.version))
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

    let dismiss_button = palette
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

    let mut actions = row()
        .key("update-banner-actions")
        .gap(7.0)
        .center_y()
        .shrink();
    match phase {
        UpdateInstallPhase::Idle => {
            actions = actions
                .child(install_button(
                    "Install & Restart",
                    format!("Install & Restart to Rain {}", update.version),
                    palette,
                ))
                .child(notes_button)
                .child(dismiss_button);
        }
        UpdateInstallPhase::Failed(_) => {
            actions = actions
                .child(install_button(
                    "Retry",
                    format!("Retry installing Rain {}", update.version),
                    palette,
                ))
                .child(download_button)
                .child(dismiss_button);
        }
        UpdateInstallPhase::OpenedDmgFallback { .. } => {
            actions = actions.child(dismiss_button);
        }
        UpdateInstallPhase::Downloading { .. }
        | UpdateInstallPhase::VerifyingChecksum
        | UpdateInstallPhase::MountingAndVerifyingSignature
        | UpdateInstallPhase::StagingBundle
        | UpdateInstallPhase::ReadyToRelaunch { .. } => {}
    }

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
            .child(info)
            .child(actions),
    )
}
