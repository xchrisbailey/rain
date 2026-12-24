//! Development-only grid proof: a window showing a large made-up Sheet, plus the
//! release-mode frame-time benchmark driven by `rain-app --grid-bench`.

use std::time::Instant;

use rain_core::{ThemeMode, ThemePreset};
use rune::{App, AppSpec, Cx, El, Env, Runtime, col, row, text};

use crate::ui::grid::{Grid, GridCell, GridState, viewport_key};
use crate::ui::theme::ThemePalette;

pub const PROOF_GRID_KEY: &str = "proof-grid";
pub const PROOF_ROW_HEIGHT: f32 = 26.0;
pub const PROOF_HEADER_HEIGHT: f32 = 26.0;
pub const PROOF_HEADING_WIDTH: f32 = 48.0;
pub const PROOF_WINDOW: (f32, f32) = (1280.0, 820.0);

/// State for the development-only grid proof window.
pub struct GridProofState {
    pub grid: GridState,
    pub rows: usize,
    pub cols: usize,
    pub frozen_rows: usize,
    pub frozen_cols: usize,
    widths: Vec<f32>,
}

impl GridProofState {
    #[must_use]
    pub fn new(rows: usize, cols: usize, frozen_rows: usize, frozen_cols: usize) -> Self {
        let widths = (0..cols).map(proof_col_width).collect();
        Self {
            grid: GridState::new(),
            rows,
            cols,
            frozen_rows: frozen_rows.min(rows),
            frozen_cols: frozen_cols.min(cols),
            widths,
        }
    }

    fn width(&self, col: usize) -> f32 {
        self.widths.get(col).copied().unwrap_or(100.0)
    }

    fn cell_text(&self, row: usize, col: usize) -> String {
        match col % 4 {
            0 => ((row + 1) * (col + 1)).to_string(),
            1 => format!("{:.2}", ((row * 17 + col * 31) % 10_000) as f32 / 100.0),
            2 => format!("Item {:04}", (row + 1) * 100 + col),
            _ => format!("{}{}", column_label(col), row + 1),
        }
    }
}

/// Varying column widths so the proof exercises non-uniform offsets and spacers.
#[must_use]
pub fn proof_col_width(col: usize) -> f32 {
    64.0 + ((col * 37) % 97) as f32
}

fn column_label(mut col: usize) -> String {
    let mut chars = Vec::new();
    loop {
        chars.push(b'A' + (col % 26) as u8);
        if col < 26 {
            break;
        }
        col = col / 26 - 1;
    }
    chars.reverse();
    String::from_utf8(chars).unwrap_or_default()
}

fn placeholder() -> GridProofState {
    unreachable!("with_state supplies GridProofState")
}

/// Renders the development-only grid proof view.
pub fn view(state: &GridProofState, cx: &mut Cx<GridProofState>) -> El {
    let palette = ThemePalette::for_theme(
        ThemePreset::Atelier,
        ThemeMode::System,
        cx.env().system_dark,
    );
    let title_style = palette.ui_font(12.0, 600.0);
    let detail_style = palette.ui_font(11.0, 450.0);
    let filled = state.rows.saturating_mul(state.cols);
    let title = format!(
        "Grid proof — {} rows × {} columns ({} filled cells)",
        state.rows, state.cols, filled
    );
    let detail = format!(
        "frozen {} rows / {} cols · dev entry point only",
        state.frozen_rows, state.frozen_cols
    );
    let topbar = row()
        .key("proof-topbar")
        .w_full()
        .h(38.0)
        .px(14.0)
        .gap(12.0)
        .center_y()
        .fill(palette.surface)
        .border(1.0, palette.border)
        .child(
            text(title)
                .font(title_style)
                .color(palette.fg)
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(
            text(detail)
                .font(detail_style)
                .color(palette.fg_muted)
                .truncate()
                .shrink()
                .min_w(0.0),
        );
    let grid = Grid::new(PROOF_GRID_KEY, state.rows, state.cols, palette)
        .heading_width(PROOF_HEADING_WIDTH)
        .heading_height(PROOF_HEADER_HEIGHT)
        .row_height(PROOF_ROW_HEIGHT)
        .frozen_rows(state.frozen_rows)
        .frozen_cols(state.frozen_cols)
        .col_width(|s: &GridProofState, c| s.width(c))
        .cell(|s: &GridProofState, r, c| GridCell::text(s.cell_text(r, c)))
        .build(&state.grid, state);
    col()
        .key("grid-proof-root")
        .w_full()
        .h_full()
        .fill(palette.bg)
        .child(topbar)
        .child(grid)
}

/// Rune app spec for the development-only grid proof window.
pub fn app_spec() -> AppSpec<GridProofState> {
    AppSpec {
        min_size: Some((640.0, 420.0)),
        ..AppSpec::new("Rain Grid Proof", PROOF_WINDOW, placeholder, view)
    }
}

/// Number of data cells currently mounted in the Rune element tree.
fn mounted_cells(rt: &Runtime<GridProofState>) -> usize {
    rt.elements()
        .into_iter()
        .filter(|e| e.role == "gridcell")
        .count()
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = p * (sorted.len().saturating_sub(1)) as f64;
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    let frac = rank - lo as f64;
    sorted[lo] + (sorted[hi] - sorted[lo]) * frac
}

#[derive(Clone, Copy)]
struct ScrollDelta {
    dx: f32,
    dy: f32,
}

struct Scenario {
    name: &'static str,
    frames: usize,
    delta: ScrollDelta,
}

const SMALL_FRAMES: usize = 120;
const JUMP_FRAMES: usize = 80;
const SMALL_STEP: f32 = 12.0;
const JUMP_Y: f32 = 260.0;
const JUMP_X: f32 = 110.0;

const SCENARIOS: [Scenario; 6] = [
    Scenario {
        name: "down-small",
        frames: SMALL_FRAMES,
        delta: ScrollDelta {
            dx: 0.0,
            dy: -SMALL_STEP,
        },
    },
    Scenario {
        name: "sideways-small",
        frames: SMALL_FRAMES,
        delta: ScrollDelta {
            dx: -SMALL_STEP,
            dy: 0.0,
        },
    },
    Scenario {
        name: "diagonal-small",
        frames: SMALL_FRAMES,
        delta: ScrollDelta {
            dx: -SMALL_STEP,
            dy: -SMALL_STEP,
        },
    },
    Scenario {
        name: "down-jump",
        frames: JUMP_FRAMES,
        delta: ScrollDelta {
            dx: 0.0,
            dy: -JUMP_Y,
        },
    },
    Scenario {
        name: "sideways-jump",
        frames: JUMP_FRAMES,
        delta: ScrollDelta {
            dx: -JUMP_X,
            dy: 0.0,
        },
    },
    Scenario {
        name: "diagonal-jump",
        frames: JUMP_FRAMES,
        delta: ScrollDelta {
            dx: -JUMP_X,
            dy: -JUMP_Y,
        },
    },
];

fn verdict(p95: f64) -> &'static str {
    if p95 < 8.3 {
        "PASS 120 Hz"
    } else if p95 <= 16.7 {
        "PASS 60 Hz only"
    } else {
        "FAIL (> 16.7 ms)"
    }
}

struct ScenarioResult {
    name: &'static str,
    median: f64,
    p95: f64,
    worst: f64,
    mounted_start: usize,
    mounted_peak: usize,
    final_offset: (f64, f64),
    small: bool,
}

fn bench_scenario(
    rows: usize,
    cols: usize,
    frozen_rows: usize,
    frozen_cols: usize,
    scenario: &Scenario,
    dt: f64,
) -> Result<ScenarioResult, String> {
    let state = GridProofState::new(rows, cols, frozen_rows, frozen_cols);
    let mut rt = App::new(app_spec())
        .with_state(state)
        .headless_runtime(PROOF_WINDOW, Env::new(true, 2.0));
    // Warm up initial layout/view caches; not measured. Budgeted overscan fill
    // progresses during scroll frames, so stationary frames do not settle it.
    for _ in 0..4 {
        rt.frame(dt);
    }
    let mounted_start = mounted_cells(&rt);
    let mut mounted_peak = mounted_start;
    let cx = PROOF_WINDOW.0 * 0.5;
    let cy = PROOF_WINDOW.1 * 0.5;
    let mut samples = Vec::with_capacity(scenario.frames);
    for i in 0..scenario.frames {
        let ScrollDelta { dx, dy } = scenario.delta;
        if dx != 0.0 && dy != 0.0 {
            // Rune's wheel gesture locks to one axis per event; two events in one frame
            // drive the diagonal through the real wheel input path.
            rt.wheel_xy(cx, cy, dx, 0.0);
            rt.wheel_xy(cx, cy, 0.0, dy);
        } else {
            rt.wheel_xy(cx, cy, dx, dy);
        }
        let t0 = Instant::now();
        let _ = rt.frame(dt);
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        samples.push(ms);
        if (i + 1) % 10 == 0 || i + 1 == scenario.frames {
            mounted_peak = mounted_peak.max(mounted_cells(&rt));
        }
    }
    let offset = rt
        .scroll_offset_f64(&viewport_key(PROOF_GRID_KEY))
        .unwrap_or((0.0, 0.0));
    samples.sort_by(|a, b| a.total_cmp(b));
    Ok(ScenarioResult {
        name: scenario.name,
        median: percentile(&samples, 0.5),
        p95: percentile(&samples, 0.95),
        worst: samples.last().copied().unwrap_or(0.0),
        mounted_start,
        mounted_peak,
        final_offset: offset,
        small: scenario.name.ends_with("-small"),
    })
}

fn bench_shape(
    rows: usize,
    cols: usize,
    frozen_rows: usize,
    frozen_cols: usize,
) -> Result<&'static str, String> {
    let dt = 1.0 / 120.0;
    println!();
    println!(
        "== {} rows x {} cols = {} filled cells, frozen {} rows / {} cols ==",
        rows,
        cols,
        rows.saturating_mul(cols),
        frozen_rows,
        frozen_cols
    );
    let mut worst_small_p95 = 0.0f64;
    for scenario in &SCENARIOS {
        let result = bench_scenario(rows, cols, frozen_rows, frozen_cols, scenario, dt)?;
        println!(
            "{:<15} median {:6.3} ms  p95 {:6.3} ms  worst {:6.3} ms  mounted {}->{}  final offset ({:.0}, {:.0})  {}",
            result.name,
            result.median,
            result.p95,
            result.worst,
            result.mounted_start,
            result.mounted_peak,
            result.final_offset.0,
            result.final_offset.1,
            verdict(result.p95)
        );
        if result.small {
            worst_small_p95 = worst_small_p95.max(result.p95);
        }
    }
    Ok(verdict(worst_small_p95))
}

/// Runs the release-build frame-time benchmark over both required sheet shapes.
pub fn run_bench() -> Result<(), String> {
    println!(
        "profile: {} ({})",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        std::env::consts::ARCH
    );
    println!(
        "headless frame times: Runtime::frame(1/120) after each scroll event; {}x{} logical window, Env scale 2.0 (dark); 4 warm-up frames (no scrolling) are not measured",
        PROOF_WINDOW.0 as u32, PROOF_WINDOW.1 as u32
    );
    println!(
        "small steps: {:.0} pt/frame ({} frames); jumps: {:.0} pt vertical, {:.0} pt sideways/frame ({} frames); all driven by wheel_xy (two wheel events in the same frame for diagonal)",
        SMALL_STEP, SMALL_FRAMES, JUMP_Y, JUMP_X, JUMP_FRAMES
    );
    println!(
        "includes: input dispatch (wheel), scroll, view rebuild where needed, row/column remount, layout, text shaping, CPU frame instances; excludes GPU rasterization/draw/present (headless runtime has no GPU draw)"
    );
    let a = bench_shape(1_000, 100, 1, 1)?;
    let b = bench_shape(10_000, 100, 1, 1)?;
    println!();
    println!("small-step p95 verdict: 1,000x100 = {a}; 10,000x100 = {b}");
    Ok(())
}
