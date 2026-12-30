//! Connect Device QR pairing modal (`Cmd+Shift+P`) with native Rune `el()` QR grid
//! and remote server pairing tab.

use std::time::Instant;

use rain_client::{DeviceInfo, PairStartInfo};
use rune::{
    Color, El, Family, Key, ScrollSpec, TextEdit, TextStyle, Tx, col, el, row, text, text_input,
};

use crate::app::RainApp;
use crate::ui::theme::ThemePalette;

/// State for the Connect Device / Remote Server modal.
#[derive(Clone, Debug)]
pub struct PairModalState {
    pub active_pair: Option<PairStartInfo>,
    pub pair_started_at: Option<Instant>,
    pub host_override: TextEdit,
    pub devices: Vec<DeviceInfo>,
    pub connect_tab: bool,
    pub remote_uri_input: TextEdit,
    pub remote_url_input: TextEdit,
    pub remote_token_input: TextEdit,
    pub status_msg: Option<String>,
}

impl Default for PairModalState {
    fn default() -> Self {
        Self {
            active_pair: None,
            pair_started_at: None,
            host_override: TextEdit::new(""),
            devices: Vec::new(),
            connect_tab: false,
            remote_uri_input: TextEdit::new(""),
            remote_url_input: TextEdit::new(""),
            remote_token_input: TextEdit::new(""),
            status_msg: None,
        }
    }
}

/// Renders the Connect Device modal overlay.
pub fn view(state: &RainApp, palette: &ThemePalette) -> El {
    let title_style = palette.display_font(17.0, 650.0);
    let body_style = palette.ui_font(13.0, 450.0);
    let small_style = palette.ui_font(11.5, 500.0);
    let mono_style = TextStyle::new(11.0, 450.0).family(Family::Mono);

    let tab_btn = |label: &'static str, active: bool, is_remote: bool, key: &'static str| {
        palette
            .style_control(
                el().key(key)
                    .role("tab")
                    .px(10.0)
                    .py(5.0)
                    .fill(if active {
                        palette.surface_active
                    } else {
                        palette.well
                    })
                    .border(
                        1.0,
                        if active {
                            palette.accent
                        } else {
                            palette.border
                        },
                    ),
            )
            .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                app.pair_modal.connect_tab = is_remote;
                app.pair_modal.status_msg = None;
            })
            .child(text(label).font(small_style).color(palette.fg))
    };

    let header = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(text("Connect Device").font(title_style).color(palette.fg))
        .child(
            el().key("pair-close-btn")
                .role("button")
                .px(8.0)
                .py(2.0)
                .radius(5.0)
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.pair_modal_open = false;
                })
                .child(text("×").font(title_style).color(palette.fg_subtle)),
        );

    let tabs = row()
        .w_full()
        .gap(6.0)
        .child(tab_btn(
            "Share This Vault",
            !state.pair_modal.connect_tab,
            false,
            "pair-tab-share",
        ))
        .child(tab_btn(
            "Connect to Remote Server",
            state.pair_modal.connect_tab,
            true,
            "pair-tab-remote",
        ));

    let body = if !state.pair_modal.connect_tab {
        share_tab_view(state, palette, body_style, small_style, mono_style)
    } else {
        remote_tab_view(state, palette, body_style, small_style)
    };

    let mut dialog = palette
        .style_modal(
            col()
                .key("pair-modal")
                .role("dialog")
                .label("Connect Device")
                .w(520.0)
                .max_h(620.0)
                .padding(16.0)
                .gap(12.0),
        )
        .modal_tx(true, |app: &mut RainApp, _tx: &mut Tx| {
            app.pair_modal_open = false;
        })
        .on_key(|app: &mut RainApp, ev, _tx| {
            if ev.key == Key::Escape {
                app.pair_modal_open = false;
                true
            } else {
                false
            }
        })
        .child(header)
        .child(tabs)
        .child(
            col()
                .w_full()
                .max_h(460.0)
                .scroll(ScrollSpec::default())
                .child(body),
        );

    if let Some(ref msg) = state.pair_modal.status_msg {
        dialog = dialog.child(text(msg).font(small_style).color(palette.warning));
    }

    el().key("pair-backdrop")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .fill(palette.modal_backdrop)
        .child(dialog)
}

fn share_tab_view(
    state: &RainApp,
    palette: &ThemePalette,
    body_style: TextStyle,
    small_style: TextStyle,
    mono_style: TextStyle,
) -> El {
    let controls = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text_input(&state.pair_modal.host_override, body_style)
                .key("pair-host-input")
                .label("Tailscale host override")
                .grow(1.0)
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .radius(6.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .color(palette.fg)
                .placeholder("Tailscale host override (optional)", palette.fg_subtle)
                .caret(palette.accent, palette.sel)
                .single_line()
                .on_edit(|app: &mut RainApp| &mut app.pair_modal.host_override),
        )
        .child(
            palette
                .style_cta(
                    el().key("pair-generate-btn")
                        .role("button")
                        .px(10.0)
                        .py(6.0),
                )
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    app.start_pairing();
                })
                .child(text("Refresh QR").font(small_style).color(palette.cta_fg)),
        );

    let mut content = col().w_full().gap(12.0).child(controls);

    if let Some(ref pair) = state.pair_modal.active_pair {
        let elapsed = state
            .pair_modal
            .pair_started_at
            .map_or(0, |t| t.elapsed().as_secs());
        let remaining = pair.ttl_seconds.saturating_sub(elapsed);

        content = content.child(
            row()
                .w_full()
                .gap(14.0)
                .center_y()
                .child(render_qr_matrix(&pair.qr_modules))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(6.0)
                        .child(
                            text(format!("Server: {}", pair.server_url))
                                .font(small_style)
                                .color(palette.fg),
                        )
                        .child(
                            el().key("pair-uri-box")
                                .w_full()
                                .padding(6.0)
                                .radius(5.0)
                                .fill(palette.well)
                                .border(1.0, palette.border)
                                .clip_x()
                                .child(
                                    text(&pair.uri)
                                        .key("pair-uri-text")
                                        .font(mono_style)
                                        .color(palette.fg_muted)
                                        .wrap(),
                                ),
                        )
                        .child(
                            text(format!("Expires in {remaining}s · single-use"))
                                .font(small_style)
                                .color(palette.fg_subtle),
                        ),
                ),
        );
    } else {
        content = content.child(
            el().w_full().py(18.0).center().child(
                text("Generating pairing QR code...")
                    .font(body_style)
                    .color(palette.fg_subtle),
            ),
        );
    }

    // Paired devices list
    let mut devices_col = col()
        .key("pair-devices-list")
        .w_full()
        .gap(6.0)
        .child(el().w_full().h(1.0).fill(palette.border))
        .child(
            text(format!(
                "Paired Devices ({})",
                state.pair_modal.devices.len()
            ))
            .font(small_style)
            .color(palette.fg_muted),
        );

    if state.pair_modal.devices.is_empty() {
        devices_col = devices_col.child(
            text("No paired devices yet.")
                .font(small_style)
                .color(palette.fg_subtle),
        );
    } else {
        for dev in &state.pair_modal.devices {
            let dev_id = dev.id.clone();
            let mut r = row()
                .key(format!("pair-device-{}", dev.id))
                .w_full()
                .padding(8.0)
                .radius(6.0)
                .fill(palette.well)
                .justify_between()
                .center_y()
                .child(
                    col()
                        .gap(1.0)
                        .child(text(&dev.name).font(body_style).color(palette.fg))
                        .child(
                            text(if dev.revoked { "Revoked" } else { "Active" })
                                .font(small_style)
                                .color(if dev.revoked {
                                    palette.danger
                                } else {
                                    palette.success
                                }),
                        ),
                );
            if !dev.revoked {
                r = r.child(
                    el().key(format!("pair-revoke-{}", dev.id))
                        .role("button")
                        .px(8.0)
                        .py(4.0)
                        .radius(5.0)
                        .fill(palette.danger_soft)
                        .border(1.0, palette.danger)
                        .on_press(move |app: &mut RainApp, _tx: &mut Tx| {
                            app.revoke_paired_device(&dev_id);
                        })
                        .child(text("Revoke").font(small_style).color(palette.danger)),
                );
            }
            devices_col = devices_col.child(r);
        }
    }

    content.child(devices_col)
}

fn remote_tab_view(
    state: &RainApp,
    palette: &ThemePalette,
    body_style: TextStyle,
    small_style: TextStyle,
) -> El {
    col()
        .w_full()
        .gap(10.0)
        .child(
            text("Paste a rain://pair?... URI from another Mac:")
                .font(small_style)
                .color(palette.fg_muted),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    text_input(&state.pair_modal.remote_uri_input, body_style)
                        .key("pair-remote-uri-input")
                        .label("Pairing URI")
                        .grow(1.0)
                        .min_w(0.0)
                        .px(8.0)
                        .py(6.0)
                        .radius(6.0)
                        .fill(palette.well)
                        .border(1.0, palette.border)
                        .color(palette.fg)
                        .placeholder("rain://pair?url=http://...&code=...", palette.fg_subtle)
                        .caret(palette.accent, palette.sel)
                        .single_line()
                        .on_edit(|app: &mut RainApp| &mut app.pair_modal.remote_uri_input),
                )
                .child(
                    palette
                        .style_cta(el().key("pair-claim-btn").role("button").px(10.0).py(6.0))
                        .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                            let uri = app.pair_modal.remote_uri_input.text.clone();
                            app.connect_remote_via_uri(&uri);
                        })
                        .child(text("Pair").font(small_style).color(palette.cta_fg)),
                ),
        )
        .child(el().w_full().h(1.0).fill(palette.border))
        .child(
            text("Or connect directly with URL + bearer token:")
                .font(small_style)
                .color(palette.fg_muted),
        )
        .child(
            text_input(&state.pair_modal.remote_url_input, body_style)
                .key("pair-remote-url-input")
                .label("Remote server URL")
                .w_full()
                .px(8.0)
                .py(6.0)
                .radius(6.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .color(palette.fg)
                .placeholder("http://host.example.ts.net:7426", palette.fg_subtle)
                .caret(palette.accent, palette.sel)
                .single_line()
                .on_edit(|app: &mut RainApp| &mut app.pair_modal.remote_url_input),
        )
        .child(
            text_input(&state.pair_modal.remote_token_input, body_style)
                .key("pair-remote-token-input")
                .label("Remote bearer token")
                .w_full()
                .px(8.0)
                .py(6.0)
                .radius(6.0)
                .fill(palette.well)
                .border(1.0, palette.border)
                .color(palette.fg)
                .placeholder("Bearer token", palette.fg_subtle)
                .caret(palette.accent, palette.sel)
                .single_line()
                .on_edit(|app: &mut RainApp| &mut app.pair_modal.remote_token_input),
        )
        .child(
            el().key("pair-direct-btn")
                .role("button")
                .px(10.0)
                .py(6.0)
                .radius(6.0)
                .fill(palette.surface)
                .border(1.0, palette.border_strong)
                .center()
                .on_press(|app: &mut RainApp, _tx: &mut Tx| {
                    let url = app.pair_modal.remote_url_input.text.clone();
                    let tok = app.pair_modal.remote_token_input.text.clone();
                    app.connect_remote_direct(&url, &tok);
                })
                .child(text("Connect").font(small_style).color(palette.fg)),
        )
}

/// Renders a QR code matrix natively in Rune using `el()` grid cells (zero image files).
pub fn render_qr_matrix(modules: &[Vec<bool>]) -> El {
    let n = modules.len();
    if n == 0 {
        return el()
            .key("pair-qr-grid")
            .w(168.0)
            .h(168.0)
            .fill(Color::WHITE);
    }
    let cell = (148.0 / n as f32).floor().max(2.0);
    let mut grid = col()
        .key("pair-qr-grid")
        .padding(8.0)
        .radius(6.0)
        .fill(Color::WHITE);
    for row_mods in modules {
        let mut r = row();
        for &dark in row_mods {
            r = r.child(
                el().w(cell)
                    .h(cell)
                    .fill(if dark { Color::BLACK } else { Color::WHITE }),
            );
        }
        grid = grid.child(r);
    }
    grid
}
