# Rune Conventions

Rain pins `anomalyco/rune` and `rune-markdown` to revision `5139366a59856140d5703463abc706679560d013`.

## UI and Theme

- Use OKLCH color tokens (`rune::oklch` / `rune::oklcha`) across four selectable aesthetic presets (`Atelier`, `Sunshower`, `Cloudberry`, `Greenhouse`) paired with `System | Light | Dark` selection.
- Keep views free of layout overflow warnings; the headless smoke suite asserts zero overflow warnings.
- Render QR matrices natively in Rune using `el()` grid cells (no external image assets).

## Per-Block Editor

- Each editor block binds its own `TextEdit` via `El::on_edit_opt` and `edit_access_opt`.
- Edits apply optimistically in memory and flush via a 200 ms debounced `PUT` carrying `base_rev`.
- Use `Tx::focus` for cross-block focus transfer (`ArrowUp` / `ArrowDown`, `Enter` split, `Backspace` merge).

## Threading and Live Updates

- Never perform file I/O or blocking network calls on the UI thread during frames, input, or animations.
- Return `CloseResponse::Defer` / `QuitResponse::Defer` while Spreadsheet edits save and persistence flushes in the background; call `Tx::close_window` / `Tx::quit` from `poll` when done, and ask the person after a bounded wait instead of blocking a frame.
- Subscribe to `/v1/events` WebSocket on a background task via `rain-client` and push updates onto the Rune UI thread with `AppHandle::update`.

## Headless Smoke Testing

- Drive the production `RainApp` through `rune::Runtime` (`app.headless_runtime(size, env)`) connected to an ephemeral real `RainServer` on `127.0.0.1:0`.
- Run with `cargo run -p rain-app -- --smoke`.
