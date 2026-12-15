# AGENTS.md

Incline is a Rust 2024 mine design app, one binary for Windows/macOS/Linux/WebAssembly on `winit` + `wgpu` + `egui`.

This file is shared by every contributor's agent. Treat it and the other rule files as read-only: `CLAUDE.md`, `ROLES.md`, `CONTRIBUTING.md`, `docs/specs/README.md`, and the issue forms and PR template in `.github/`. They change only in their own small PR, approved by a maintainer, never as part of other work. CI fails if AGENTS.md grows past 10240 bytes, so an addition pays with a cut. A maintainer prunes it at each release. Personal rules go in your tool's own local file; git ignores `CLAUDE.local.md`, which Claude Code loads, and `AGENTS.local.md`, a spare name no tool loads. Detail about one area goes in a doc comment at the top of its module, not here.

## Working economy

Search the relevant subtree, not the repo: `rg -n 'draw_screen_cross' src/rendering`. Exclude `target/` and `dist/`. Read matching functions and their callers, not whole files. Don't re-read a file you just edited or re-run a check that passed until code changed. While working, run only the checks the change warrants: a UI tweak needs no web build. Before a PR, run the checks in `CONTRIBUTING.md`; CI covers the other platforms. If you move code the table below points to, leave the table alone and tell your user which row is now wrong.

### Where things live

Paths relative to `src/`, except `crates/`, `i18n/`, `web/` and `Trunk.toml`, which are relative to the repository root. One line per area.

| Task | Start here |
| --- | --- |
| Add a UI action | `ui/state.rs` (`UiCommand`, `console_report_spec`) → UI call site → `app/commands/mod.rs` (match arm, `requires_project`) |
| Change state | `app/mod.rs` (durable), `ui/state.rs` (`EditorState`, transient), `model/project.rs` (projects) |
| Fix rendering | `rendering/graphics/init.rs` (pipelines), `passes.rs` (draw passes), `rendering/scene/` (geometry + caches), `rendering/shaders/` (WGSL) |
| Title bar and window frame | `ui/elements/title_bar.rs` → `app/window_frame.rs` |
| Add or change a side panel | `ui/widgets/island.rs`, then the panel's own `ui/elements/*.rs` |
| Reusable UI widgets | `ui/widgets/` |
| Surfaces and cuts | `app/commands/triangulation/` (`cuts.rs`, `session.rs`), `model/triangulation.rs` |
| Drillholes | `app/commands/drill_hole.rs`, `model/formats/csv_drill_hole.rs` |
| Survey and coordinates | `model/survey.rs`, `model/crs.rs`, `app/commands/survey.rs` |
| Explorer tree | `ui/elements/explorer.rs` |
| Planning solids | `app/commands/solids.rs`, `app/planning_pipeline.rs`, `model/solid_reserves.rs` |
| Schedule | `model/schedule/` → `app/commands/schedule.rs` → `ui/elements/schedule_*.rs`; runs in `app/schedule_run.rs` |
| Schedule optimisation | `model/schedule/optimisation/`, on `crates/solver` and `crates/minlp` |
| Haul roads | `model/haulage/` → `app/commands/haulage.rs` → `ui/elements/haulage.rs` |
| Drill & Blast | `model/drill_hole.rs`, `model/blast.rs`, `app/blast.rs`, `ui/elements/blast.rs` |
| Pit optimization | `model/optimization.rs`, `model/optimization_run/`, `app/commands/optimization.rs` |
| Ultimate pit optimization | `crates/mineflow/src/` |
| Background work | `app/jobs.rs` |
| Persistence | `model/formats/`, `model/atomic_file.rs` (native), `app/web_storage.rs` (browser) |
| Translations | `i18n.rs` (`tr!` macro, loader), `i18n/en/incline_design.ftl` |
| Web shell | `web/`, built by Trunk via `Trunk.toml` |

`examples/` holds an import-ready project for manual validation; format fixtures live in `src/model/formats/fixtures/`.

## Commands

Toolchain is pinned **nightly**; `.cargo/config.toml` sets `build-std`, so a cold build compiles `std` too. Linux links with `clang` + `mold`.

```bash
cargo check                 # fast loop
cargo clippy --workspace --all-targets -- -D warnings
cargo run                   # desktop app
cargo build --release
cargo fmt
cargo test
trunk serve                 # web build on 127.0.0.1:8080
trunk build --release       # into dist/
```

`rustfmt.toml` sets `max_width = 180`: long single-line signatures are deliberate, don't hand-wrap them.

Never delete an existing test. For substantive logic changes add a focused `#[test]` in an adjacent `#[cfg(test)]` module and run it with `cargo test <name>`. Validate rendering and interaction changes against `examples/`, and report validation gaps.

## Architecture

### The command round-trip

Data flows one way; the UI never mutates application state.

```
winit event → App::window_event (app/mod.rs) → app/events.rs (input, redraw)
  → Gui::render (ui/mod.rs) → draw_ui → UiFrameOutput { commands, geometry_dirty }
  → App::handle_ui_commands (app/commands/mod.rs) → per-domain impl in app/commands/*.rs
```

`draw_ui` gets an immutable `UiProjectView`, `&mut EditorState`, and `&Document`; anything else it wants changed it requests by pushing a `UiCommand`.

### Menus exist in three parallel places

`ui/elements/main_menu.rs` (menu bar), egui context menus (`ui/elements/explorer.rs` for tree entries, `ui/dialogs/editing.rs::draw_right_click_context` for the canvas), and `src/mac.rs` (native `NSMenu`). Adding or removing an item means editing the egui site *and* `mac.rs`. The workspace menus are the exception: one table, `main_menu.rs::workspace_menus`, of `MenuRow`s, read by the egui bar and the macOS menus alike.

### State ownership

- **`App`** (`app/mod.rs`): durable, the `ProjectStore` workspace, open entities, undo `History`.
- **`EditorState`** (`ui/state.rs`): transient, active tool, `selected_handles`, dialog flags. Larger transitions via `EditorState::apply_action(EditorAction)`, which returns whether geometry must rebuild; propagate it.
- **`UiProjectView`**: derived from `App` each frame, cached behind a fingerprint.

Selection is uniform via `SceneEntityId`, so viewport features match on the variant rather than consulting per-kind lists.

Tools that work on a named item (a surface, a point cloud, a block model, a drillhole collection) are always in the menu, and choose that item in their dialog; the selection only prefills it (`app/commands/tool_subject.rs`).

### Invalidation and caching

Caches rebuild only when `ProjectStore::composite_key()` changes. **Never introduce an unconditional per-frame rebuild of scene or cache data.**

### Rendering

Vertex positions are chunk-origin-relative so `f32` stays precise far from the world origin: keep domain coordinates in `f64` and rebase before GPU conversion. A new **top-level** panel takes `chrome::region_frame` *and* hands its fill rect to `chrome::paint_regions` as a `chrome::Region`.

### Persistence, jobs, wasm

Each item's `revision` invalidates caches, while `epoch` vs `saved_epoch` drives the dirty markers; preserve that distinction. Native format is **OMF**. Writes go through `model/atomic_file.rs`.

`app/jobs.rs` is one generic job queue: `JobKey` dependencies cancel stale jobs when their source changes; poll cancellation in long loops. Use it instead of another bespoke `pending_*` vec and poll function.

wasm is `panic = "abort"` and needs COOP/COEP for shared memory. Anything touching files or threads needs a native path *and* a wasm path. The COOP/COEP headers live in `Trunk.toml` (dev server) and `web/_headers` (deployments); keep both.

## Conventions

- **Never use anything taken from commercial mining packages or their documentation.** Never put real site data in code, tests, specs or issues, even anonymised. Use synthetic data instead.
- **Never reference anything that exists only on one machine.** Docs, comments, code and commit messages must not point at sibling directories, home-directory paths, local scratch files or tools outside the repo.
- **Translate user-facing text, and give every string a hand-written id in `i18n/en/incline_design.ftl`.** Use `tr!("message-id")` or `tr!("greeting", name = value)`; pass arguments as strings. `cargo check` enforces it. Ids are kebab-case with an area prefix (`menu-`, `tri-`, `common-`).
- **Build UI from `ui/widgets/`, not bare egui.** `menu::MenuButton` over `egui::Button`, `MenuField*` for labelled controls, `CollapsibleSection` for grouping, `DataTable` for tabular data, `hint::Hint` for hover hints (`clippy.toml` refuses egui's `on_hover_*`). When a look or behaviour is needed a second time, make it a widget in `ui/widgets/` instead of copying it.
- **Clippy runs clean with nothing silenced but `too_many_arguments`.** No other `#[allow(clippy::...)]` or `#[expect(clippy::...)]`; fix the code instead. Where a fix would change floating-point behaviour, keep the old result explicitly.
- **Reuse before new code.** Find the closest existing function, type or widget and use or extend it before adding a new one.
- **Keep comments short.** No history or change notes in them.
- `userspace_log!` / `userspace_warn!` / `userspace_error!` surface messages in the in-app console; finished warnings open a dialog, so don't warn about routine things.
- `themed_icon!(ui, "name.svg")` / `unthemed_icon!("name.svg")` embed SVGs from `res/ui/` at compile time.
- **One corner radius for the whole window:** `widgets::toolbar::GROUP_CORNER_RADIUS`. Never pick a radius by eye.
- Naming: `snake_case` functions/modules, `PascalCase` types, `SCREAMING_SNAKE_CASE` constants.

## Git

- Read `CONTRIBUTING.md` before opening a PR. Don't push or open a PR until your user asks.
- **Never open a PR against `main`.** A push to `main` triggers `.github/workflows/release.yml`. PRs go to `staging` or to a lane (see `ROLES.md`).
- A feature PR adds its approved spec under `docs/specs/` and names its Spec issue; a fix names its Bug issue. Signing off commits (`git commit -s`) is welcome.
- Short, action-oriented commit subjects; no mandatory prefix scheme. Keep PRs focused: problem, resulting behaviour, validation, platform limitations. Include screenshots for visual changes.
