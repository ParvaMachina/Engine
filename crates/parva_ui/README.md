# parva_ui

The retained UI layer: node tree, layout, styling, painting, input routing, the UI data layer, the widget set and the data-driven UI definition.

- **Layer:** presentation
- **Workspace dependencies:** `parva_gfx`, `parva_text`, `parva_platform`, `parva_l10n`, `parva_det`

## What is in it

- `Tree` is a thin retained layer over `taffy`; `layout` runs and walks it.
- `binding` is the data layer: snapshot queries, bindings that re-run only when a column (or one row of a column, `ColumnRef::row` and `Snapshot::row_version`) they read changed, virtual row sources and Turkish collation. It knows nothing about widgets.
- `explain` holds tooltip content and the display of a refusal (`DenialView`). `L10nLocalizer` makes a refusal speak through `parva_l10n`. Tooltip content can be written as translation markup (`TooltipContent::with_markup`).
- `widgets`: label, button, panel, virtual sortable table, nested lockable tooltips, speed control, event window, notification list. `Ui` ties them to input routing.
- `RichSpec` is text with colours, bold, inline icons and links: the tags of `parva_l10n::markup` resolved against a `Theme`. A link `[link=concept.x]` opens the concept as a tooltip (`ConceptSource`), `[link=action:x]` fires a registered action, any other target comes back as `DefEvent::LinkActivated`.
- `def` is the data-driven definition (JSON, comments and trailing commas allowed): `UiDef`, `NodeDef`, `StyleDef`, and a JSON schema (`ui_def_schema`).
- `paint` records the tree into `parva_gfx`'s 2D draw list; `UiRenderer` draws it.
- Text is measured and painted in `TextSystem::ui_family`: the system UI font unless the game chose another.

## Data-driven UI

A definition names a widget `kind` per node, a style class, text (a literal or a message key with binding arguments), a `visible` and an `enabled` binding, an `on_click` action, a tooltip, children, a `repeat` and the `props` of the kind. The built-in kinds are `panel`, `label`, `rich_label`, `button`, `icon`, `list`, `table`, `speed_control`, `event_window` and `notification_list`; a game adds its own with `Ui::register_widget` (a Rust function, so it needs a rebuild).

```rust
let mut ui = Ui::new(width, height, scale);
ui.register_action("raise_tax", ActionId(7));
ui.reload_definition(&[DefSource { file: "ui/province.json", text }], &resolver)?;
// every frame
ui.update_definition(&UiContext { snapshot, resolver: &resolver, l10n: &l10n, scope: &scope });
ui.layout(&mut text_system);
```

- The application implements `BindingResolver` over its snapshot: `lookup` (name to id), `reads` (what a binding reads, as `ReadSpec`, with `ReadRow::Scope` for "the selected province"), `eval` (a `UiValue`), and the data sources widgets read (`rows`, `events`, `notifications`).
- `update_definition` evaluates a binding only when a column or row it reads changed, or, for a translated text, when `Localization::version()` changed. `UpdateStats` says how many were evaluated.
- `reload_definition` parses, checks and builds the whole new tree before touching the old one. Every problem comes back as a `DefError` with `file:line:column`; with any error the old tree stays. On success the old screens go and the state of widgets with an `id` (a table's sort order and scroll position, a speed control's state, an open tooltip) is carried over.
- Events of definition widgets (`DefEvent`: a defined button, an event option, a notification, a link) are a queue of their own, `Ui::drain_def_events`; `UiEvent` is unchanged, so code written against the first widget set still matches it exhaustively. A link that is a registered action comes back as `UiEvent::Action`.
- `parva_ui` reads no files and does not watch them: the caller hands over the text (the content pipeline, the file watcher and the mod layering are the application's side).
- The event window shows the first pending choice event of an `EventSource` and returns the pick as `DefEvent::EventChoice`. The notification list shows the newest entries of a `NotificationSource` and returns a click as `DefEvent::NotificationActivated`.

The crate never sees the simulation: the application maps simulation values onto `Snapshot`, `RowSource`, `BindingResolver`, `EventSource`, `NotificationSource` and `DenialView`. Not here yet: clipboard, multi-line text input, accessibility, icon textures (an inline icon or an `icon` node is a swatch of its theme colour until the asset pipeline brings atlases).

Presentation code may use floats and the clock; none of it reaches the simulation.

## Working on it

```bash
cargo test -p parva_ui
PARVA_REQUIRE_GPU=1 PARVA_REQUIRE_FONTS=1 cargo test -p parva_ui   # fail instead of skipping without a GPU or fonts
```

Run the checks of [CONTRIBUTING.md](../../CONTRIBUTING.md) before opening a pull request. The architecture and the layer rules are in [docs/architecture.md](../../docs/architecture.md); the API is in `cargo doc -p parva_ui --open`.
