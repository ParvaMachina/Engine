//! The running definition: what the UI keeps between frames to follow the data, and the two
//! operations on it, [`Ui::update_definition`] and [`Ui::reload_definition`].
//!
//! # Reactivity
//!
//! Every binding a definition names (visibility, enabled state, text arguments, a repeat count)
//! becomes an [`Entry`]: a cached value and the columns it read. A frame asks each entry's
//! [`Binding`] whether anything it read changed, and only then evaluates and writes into the
//! tree. A read of one row ([`ReadRow::Scope`]) compares the row's version, so a panel that
//! shows the selected province ignores writes to the other provinces; the version of the
//! localisation is one more thing every translated text depends on.
//!
//! # Reload
//!
//! A reload builds the whole new tree first. Only when that succeeded are the old screens
//! removed, so a definition with an error leaves the working UI as it was. State that lives in
//! a widget (a table's sort order and scroll position, the state of a speed control, an open
//! tooltip) is carried to the new tree by the node's `id`.

use std::collections::BTreeMap;
use std::sync::Arc;

use parva_l10n::Arg;
use taffy::NodeId;

use crate::Ui;
use crate::binding::{Binding, ColumnRef, Snapshot};
use crate::build::{BuildError, Builder};
use crate::def::{
    DefError, DefSource, NodeDef, Seg, StyleDef, ThemeDef, clip_message, parse_all, path_string,
};
use crate::explain::TooltipContent;
use crate::input::ActionId;
use crate::localize::{TextSrc, parse_markup};
use crate::registry::{DefLookup, Driver, NodeState};
use crate::resolve::{
    BindingId, BindingResolver, ReadRow, ReadSpec, Scope, SourceKind, SourceRef, UiContext,
};
use crate::theme::{Theme, parse_color};
use crate::tree::Content;
use crate::widgets::Button;

/// Most copies a repeated node makes; a count above it is cut.
pub const MAX_REPEAT: usize = 64;

/// Most nodes a definition builds (the copies of repeated nodes included). A definition is
/// untrusted input, a mod's UI: past this the load fails with one problem and the old tree
/// stays.
pub const MAX_DEF_NODES: usize = 20_000;

/// Deepest nesting of nodes in a definition; deeper is a problem. (The JSON parser's own
/// recursion limit, about 64 nested nodes, sits above it.)
pub const MAX_DEF_DEPTH: usize = 32;

/// Most repeated nodes (`repeat`) a definition has.
pub const MAX_DEF_REPEATS: usize = 256;

/// Most problems a failed load reports; the rest are counted in one closing line.
pub const MAX_DEF_ERRORS: usize = 100;

/// The theme and the style classes of the loaded definition.
pub(crate) struct Shared {
    pub(crate) theme: Theme,
    pub(crate) styles: BTreeMap<String, StyleDef>,
}

/// An action a definition's button points at.
pub(crate) struct DefinedAction {
    pub(crate) action: ActionId,
    pub(crate) args: Vec<(String, i64)>,
}

/// A text that is formatted from a message and bindings.
pub(crate) struct TextBinding {
    pub(crate) src: TextSrc,
    pub(crate) args: Vec<(String, BindingId)>,
    pub(crate) markup: bool,
}

/// What an entry computes.
pub(crate) enum Compute {
    Visible(BindingId),
    Enabled(BindingId),
    Count(BindingId),
    Text(TextBinding),
    Tooltip {
        title: Option<TextBinding>,
        body: Option<TextBinding>,
    },
}

/// Where an entry's result goes.
#[derive(Clone, Copy)]
pub(crate) enum Applied {
    Node(NodeId),
    Button(usize),
    Host(usize),
}

pub(crate) enum Out {
    Bool(bool),
    Count(usize),
    Text(String),
    Tooltip(Option<Arc<TooltipContent>>),
}

/// One bound property: its inputs, its cache and its target.
pub(crate) struct Entry {
    pub(crate) apply: Applied,
    pub(crate) compute: Compute,
    pub(crate) reads: Vec<ReadSpec>,
    pub(crate) binding: Binding<Out>,
    /// The scope entry of the copy of a repeated node this entry belongs to.
    pub(crate) item: Option<(String, u32)>,
    pub(crate) owner: Option<usize>,
    pub(crate) uses_l10n: bool,
}

/// A repeated node: where its copies go and what they are copies of.
pub(crate) struct Host {
    pub(crate) node: NodeId,
    pub(crate) template: Vec<NodeDef>,
    pub(crate) path: Vec<Seg>,
    pub(crate) item: String,
    pub(crate) built: usize,
    /// Nodes the copies made, for the node limit.
    pub(crate) nodes: usize,
}

pub(crate) struct DriverSlot {
    pub(crate) id: Option<String>,
    pub(crate) owner: Option<usize>,
    pub(crate) driver: Box<dyn Driver>,
}

/// Everything the UI keeps for a loaded definition.
pub(crate) struct Runtime {
    pub(crate) shared: std::rc::Rc<Shared>,
    pub(crate) screens: Vec<(String, NodeId)>,
    pub(crate) entries: Vec<Entry>,
    pub(crate) hosts: Vec<Host>,
    pub(crate) drivers: Vec<DriverSlot>,
    pub(crate) buttons: Vec<Option<Button>>,
    pub(crate) free_buttons: Vec<usize>,
    pub(crate) actions: Vec<DefinedAction>,
    pub(crate) ids: BTreeMap<String, NodeId>,
    /// Nodes built so far, for the node limit.
    pub(crate) nodes: usize,
}

impl Runtime {
    pub(crate) fn new(shared: std::rc::Rc<Shared>) -> Self {
        Self {
            shared,
            screens: Vec::new(),
            entries: Vec::new(),
            hosts: Vec::new(),
            drivers: Vec::new(),
            buttons: Vec::new(),
            free_buttons: Vec::new(),
            actions: Vec::new(),
            ids: BTreeMap::new(),
            nodes: 0,
        }
    }

    /// Removes the screens and what the drivers registered outside the tree.
    pub(crate) fn discard(mut self, ui: &mut Ui) {
        for slot in &mut self.drivers {
            slot.driver.teardown(ui);
        }
        for (_, node) in &self.screens {
            ui.tree_mut().remove(*node);
        }
    }

    fn save_states(&self, ui: &Ui) -> BTreeMap<String, NodeState> {
        self.drivers
            .iter()
            .filter_map(|slot| Some((slot.id.clone()?, slot.driver.save(ui))))
            .collect()
    }
}

/// What a reload did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReloadReport {
    /// Screens in the new tree.
    pub screens: usize,
    /// Nodes in the whole tree afterwards.
    pub nodes: usize,
    /// Widgets whose state was carried over from the old tree.
    pub carried: usize,
}

/// What one [`Ui::update_definition`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpdateStats {
    /// Bound properties the definition has.
    pub entries: usize,
    /// Of them, how many were evaluated this frame (the others were unchanged).
    pub evaluated: usize,
    /// Repeated nodes whose copies were rebuilt.
    pub rebuilt: usize,
}

struct View<'a, S: Snapshot + ?Sized>(&'a dyn BindingResolver<S>);

impl<S: Snapshot + ?Sized> DefLookup for View<'_, S> {
    fn binding(&self, name: &str) -> Option<BindingId> {
        self.0.lookup(name)
    }

    fn reads(&self, id: BindingId) -> Vec<ReadSpec> {
        self.0.reads(id).to_vec()
    }

    fn source_kind(&self, name: &str) -> Option<SourceKind> {
        self.0.source_kind(name)
    }
}

fn read_ref(read: &ReadSpec, scope: &Scope) -> ColumnRef {
    match &read.row {
        ReadRow::All => ColumnRef::column(read.column),
        ReadRow::Fixed(row) => ColumnRef::row(read.column, *row),
        ReadRow::Scope(name) => scope.get(name).map_or_else(
            || ColumnRef::column(read.column),
            |row| ColumnRef::row(read.column, row),
        ),
    }
}

fn format_text<S: Snapshot + ?Sized>(
    text: &TextBinding,
    cx: &UiContext<'_, S>,
    scope: &Scope,
) -> String {
    match &text.src {
        TextSrc::Literal(literal) => literal.clone(),
        TextSrc::Key(key) => {
            let values: Vec<(&str, Arg)> = text
                .args
                .iter()
                .map(|(name, id)| {
                    (
                        name.as_str(),
                        cx.resolver.eval(*id, cx.snapshot, scope).to_arg(),
                    )
                })
                .collect();
            if text.markup {
                cx.l10n.format_markup(key, &values)
            } else {
                cx.l10n.format(key, &values)
            }
        }
    }
}

fn compute_out<S: Snapshot + ?Sized>(
    compute: &Compute,
    cx: &UiContext<'_, S>,
    scope: &Scope,
) -> Out {
    match compute {
        Compute::Visible(id) | Compute::Enabled(id) => {
            Out::Bool(cx.resolver.eval(*id, cx.snapshot, scope).truthy())
        }
        Compute::Count(id) => {
            let count = cx.resolver.eval(*id, cx.snapshot, scope).as_int();
            Out::Count(usize::try_from(count.max(0)).unwrap_or(0).min(MAX_REPEAT))
        }
        Compute::Text(text) => Out::Text(format_text(text, cx, scope)),
        Compute::Tooltip { title, body } => {
            if title.is_none() && body.is_none() {
                return Out::Tooltip(None);
            }
            let mut content = TooltipContent::titled(
                title
                    .as_ref()
                    .map_or_else(String::new, |t| format_text(t, cx, scope)),
            );
            if let Some(body) = body {
                content = content.with_body(format_text(body, cx, scope));
            }
            Out::Tooltip(Some(Arc::new(content)))
        }
    }
}

impl Ui {
    /// Teaches the UI a widget kind. A definition can then name it in `kind`. Registering a
    /// name again replaces the kind (that is how a game replaces an engine widget).
    pub fn register_widget(
        &mut self,
        kind: impl Into<String>,
        builder: crate::registry::WidgetBuilder,
    ) {
        self.registry.insert(kind.into(), builder);
    }

    /// Teaches the UI an action name: a definition's `on_click` can name it, and a click comes
    /// back as [`DefEvent::Action`](crate::DefEvent::Action) with `action`.
    pub fn register_action(&mut self, name: impl Into<String>, action: ActionId) {
        self.actions.insert(name.into(), action);
    }

    /// The node a definition gave the `id` (the first copy's tree has no ids inside repeats).
    pub fn node_by_id(&self, id: &str) -> Option<NodeId> {
        self.runtime.as_ref()?.ids.get(id).copied()
    }

    /// The root node of the screen `name`.
    pub fn screen_node(&self, name: &str) -> Option<NodeId> {
        self.runtime
            .as_ref()?
            .screens
            .iter()
            .find(|(screen, _)| screen == name)
            .map(|(_, node)| *node)
    }

    /// The theme of the loaded definition (the default theme before one is loaded).
    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// Loads a definition, or replaces the loaded one. Same as
    /// [`Ui::reload_definition`]; the name says what it is for on the first call.
    ///
    /// # Errors
    ///
    /// See [`Ui::reload_definition`].
    pub fn load_definition<S: Snapshot + ?Sized>(
        &mut self,
        sources: &[DefSource<'_>],
        resolver: &dyn BindingResolver<S>,
    ) -> Result<ReloadReport, Vec<DefError>> {
        self.reload_definition(sources, resolver)
    }

    /// Replaces the loaded definition with the one in `sources` (later files replace screens,
    /// classes and tokens of the same name).
    ///
    /// The new definition is parsed, checked against the registered widget kinds and actions and
    /// the resolver's bindings, and built, all before the old tree is touched. When anything is
    /// wrong, every problem comes back with `file:line:column` and the UI keeps showing the old
    /// tree. When it works, the old screens are removed, the new ones take their place and the
    /// state of the widgets with an `id` is carried over.
    ///
    /// # Errors
    ///
    /// Every syntax, type and reference error found, positioned in its file.
    pub fn reload_definition<S: Snapshot + ?Sized>(
        &mut self,
        sources: &[DefSource<'_>],
        resolver: &dyn BindingResolver<S>,
    ) -> Result<ReloadReport, Vec<DefError>> {
        profiling::scope!("Ui::reload_definition");
        let (def, origins, loaded) = parse_all(sources)?;
        let mut problems: Vec<BuildError> = Vec::new();
        let theme = build_theme(&def.theme, &mut problems);
        let shared = std::rc::Rc::new(Shared {
            theme,
            styles: def.styles.clone(),
        });
        let view = View(resolver);

        let old = self.runtime.take();
        let saved = old
            .as_ref()
            .map(|rt| rt.save_states(self))
            .unwrap_or_default();
        let insert_at = old
            .as_ref()
            .and_then(|rt| rt.screens.first())
            .and_then(|(_, node)| {
                let root = self.tree.root();
                (0..self.tree.child_count(root))
                    .find(|&index| self.tree.child_at(root, index) == Some(*node))
            });

        let mut builder = Builder::new(self, &view, std::rc::Rc::clone(&shared));
        builder.check_styles();
        for (name, node) in &def.screens {
            builder.screen(name, node);
        }
        let (rt, build_problems, mut dropped) = builder.finish();
        problems.extend(build_problems);

        if !problems.is_empty() || dropped > 0 {
            rt.discard(self);
            self.runtime = old;
            if problems.len() > MAX_DEF_ERRORS {
                dropped += problems.len() - MAX_DEF_ERRORS;
                problems.truncate(MAX_DEF_ERRORS);
            }
            // The problems of a file are located together, in one walk over its text.
            let files: Vec<usize> = problems
                .iter()
                .map(|problem| {
                    origins
                        .of(&problem.path)
                        .min(loaded.len().saturating_sub(1))
                })
                .collect();
            let mut located = vec![(1_u32, 1_u32); problems.len()];
            for (index, file) in loaded.iter().enumerate() {
                let mine: Vec<usize> = (0..problems.len()).filter(|&i| files[i] == index).collect();
                if mine.is_empty() {
                    continue;
                }
                let paths: Vec<&[Seg]> =
                    mine.iter().map(|&i| problems[i].path.as_slice()).collect();
                for (&i, position) in mine.iter().zip(file.positions(&paths)) {
                    located[i] = position;
                }
            }
            let mut errors: Vec<DefError> = problems
                .into_iter()
                .zip(files.into_iter().zip(located))
                .map(|(problem, (file, (line, column)))| DefError {
                    file: loaded[file].file.clone(),
                    line,
                    column,
                    message: problem.message,
                    path: path_string(&problem.path),
                })
                .collect();
            if dropped > 0 {
                let file = loaded.first().map_or_else(String::new, |l| l.file.clone());
                errors.push(DefError {
                    file,
                    line: 1,
                    column: 1,
                    message: format!(
                        "and {dropped} more problems (a failed load reports at most {MAX_DEF_ERRORS})"
                    ),
                    path: String::new(),
                });
            }
            return Err(errors);
        }
        let mut rt = rt;

        // Commit: the old screens go, the new ones take their place in the draw order.
        let anchor = self.tooltips.root_anchor().and_then(|node| {
            let old_rt = old.as_ref()?;
            let id = old_rt.ids.iter().find(|(_, n)| **n == node)?.0.clone();
            Some((node, rt.ids.get(&id).copied()?))
        });
        if let Some(old) = old {
            old.discard(self);
        }
        if let Some((old_node, new_node)) = anchor {
            self.tooltips.reanchor(old_node, new_node);
        }
        let count = self.tree.child_count(self.tree.root());
        let base = insert_at.unwrap_or(count).min(count);
        for (offset, (_, node)) in rt.screens.iter().enumerate() {
            self.tree.move_child(*node, base + offset);
        }
        let mut carried = 0;
        let mut slots = std::mem::take(&mut rt.drivers);
        for slot in &mut slots {
            slot.driver.commit(self);
        }
        for slot in &mut slots {
            if let Some(state) = slot.id.as_ref().and_then(|id| saved.get(id)) {
                slot.driver.restore(self, state);
                carried += 1;
            }
        }
        rt.drivers = slots;
        self.theme = shared.theme.clone();
        self.tooltips.set_theme(shared.theme.clone());
        let report = ReloadReport {
            screens: rt.screens.len(),
            nodes: self.tree.node_count(),
            carried,
        };
        self.runtime = Some(rt);
        Ok(report)
    }

    /// Brings the nodes of the loaded definition in line with the data: evaluates the bindings
    /// whose inputs changed, rebuilds repeated nodes whose count changed and hands each data
    /// widget its source. Call once per frame before [`Ui::layout`]; it does nothing for a
    /// binding whose columns kept their versions.
    pub fn update_definition<S: Snapshot + ?Sized>(
        &mut self,
        cx: &UiContext<'_, S>,
    ) -> UpdateStats {
        profiling::scope!("Ui::update_definition");
        let Some(mut rt) = self.runtime.take() else {
            return UpdateStats::default();
        };
        let mut stats = UpdateStats::default();
        let mut refs: Vec<ColumnRef> = Vec::new();
        for _pass in 0..2 {
            let mut rebuild: Vec<(usize, usize)> = Vec::new();
            {
                let Runtime {
                    entries,
                    buttons,
                    hosts,
                    shared,
                    ..
                } = &mut rt;
                stats.entries = entries.len();
                for entry in entries.iter_mut() {
                    let Entry {
                        apply,
                        compute,
                        reads,
                        binding,
                        item,
                        uses_l10n,
                        ..
                    } = entry;
                    let local;
                    let scope: &Scope = match item {
                        Some((name, row)) => {
                            local = cx.scope.clone().with(name.clone(), *row);
                            &local
                        }
                        None => cx.scope,
                    };
                    refs.clear();
                    refs.extend(reads.iter().map(|read| read_ref(read, scope)));
                    binding.retarget(&refs);
                    let epoch = if *uses_l10n { cx.l10n.version() } else { 0 };
                    let Some(out) =
                        binding.refresh_at(cx.snapshot, epoch, |_| compute_out(compute, cx, scope))
                    else {
                        continue;
                    };
                    stats.evaluated += 1;
                    match (&*compute, *apply, out) {
                        (Compute::Visible(_), Applied::Node(node), Out::Bool(visible)) => {
                            self.tree.set_visible(node, *visible);
                        }
                        (Compute::Enabled(_), Applied::Button(slot), Out::Bool(enabled)) => {
                            if let Some(Some(button)) = buttons.get_mut(slot) {
                                button.set_enabled(&mut self.tree, *enabled);
                            }
                        }
                        (Compute::Count(_), Applied::Host(host), Out::Count(count)) => {
                            if hosts.get(host).is_some_and(|h| h.built != *count) {
                                rebuild.retain(|(known, _)| *known != host);
                                rebuild.push((host, *count));
                            }
                        }
                        (Compute::Text(text), Applied::Node(node), Out::Text(text_out)) => {
                            set_text(self, &shared.theme, node, text_out, text.markup);
                        }
                        (Compute::Tooltip { .. }, Applied::Node(node), Out::Tooltip(content)) => {
                            let content = content.clone();
                            self.tree
                                .modify(node, |data| data.interact.tooltip = content);
                        }
                        (Compute::Tooltip { .. }, Applied::Button(slot), Out::Tooltip(content)) => {
                            if let Some(Some(button)) = buttons.get_mut(slot) {
                                button.set_tooltip(&mut self.tree, content.as_deref().cloned());
                            }
                        }
                        _ => {}
                    }
                }
            }
            if rebuild.is_empty() {
                break;
            }
            let view = View(cx.resolver);
            let mut builder = Builder::resume(self, &view, rt);
            for (host, count) in &rebuild {
                builder.rebuild_host(*host, *count);
                stats.rebuilt += 1;
            }
            let (back, problems, _) = builder.finish();
            rt = back;
            // The copies are live now: their data widgets register themselves.
            for slot in &mut rt.drivers {
                if slot
                    .owner
                    .is_some_and(|host| rebuild.iter().any(|(h, _)| *h == host))
                {
                    slot.driver.commit(self);
                }
            }
            for problem in problems {
                tracing::warn!(
                    path = %path_string(&problem.path),
                    message = %problem.message,
                    "repeated node could not be built"
                );
            }
        }

        for slot in &mut rt.drivers {
            let wanted = slot
                .driver
                .source()
                .map(|(kind, name)| (kind, name.to_owned()));
            match wanted {
                Some((SourceKind::Rows, name)) => {
                    let rows = cx.resolver.rows(&name, cx.snapshot, cx.scope);
                    let source = rows.as_deref().map_or(SourceRef::None, SourceRef::Rows);
                    slot.driver.drive(self, source, cx.l10n);
                }
                Some((SourceKind::Events, name)) => {
                    let events = cx.resolver.events(&name, cx.snapshot, cx.scope);
                    let source = events.as_deref().map_or(SourceRef::None, SourceRef::Events);
                    slot.driver.drive(self, source, cx.l10n);
                }
                Some((SourceKind::Notifications, name)) => {
                    let list = cx.resolver.notifications(&name, cx.snapshot, cx.scope);
                    let source = list
                        .as_deref()
                        .map_or(SourceRef::None, SourceRef::Notifications);
                    slot.driver.drive(self, source, cx.l10n);
                }
                None => slot.driver.drive(self, SourceRef::None, cx.l10n),
            }
        }
        self.runtime = Some(rt);
        stats
    }
}

fn set_text(ui: &mut Ui, theme: &Theme, node: NodeId, text: &str, markup: bool) {
    let rich = matches!(
        ui.tree.data(node).map(|data| &data.content),
        Some(Content::Rich(_))
    );
    if rich {
        let marked = if markup {
            parse_markup(text)
        } else {
            parva_l10n::markup::Marked::plain(text)
        };
        if let Some(mut spec) = ui.tree.rich(node).cloned() {
            spec.set_marked(&marked, theme);
            ui.tree.set_rich(node, spec);
        }
    } else {
        ui.tree.set_text(node, text);
    }
}

fn build_theme(def: &ThemeDef, problems: &mut Vec<BuildError>) -> Theme {
    let mut theme = Theme::default();
    for (token, hex) in &def.colors {
        if problems.len() > MAX_DEF_ERRORS {
            break;
        }
        match parse_color(hex) {
            Some(color) => theme.set_color(token.clone(), color),
            None => problems.push(BuildError {
                path: vec![
                    Seg::key("theme"),
                    Seg::key("colors"),
                    Seg::key(token.clone()),
                ],
                message: clip_message(format!(
                    "`{hex}` is not a colour: write #rrggbb or #rrggbbaa"
                )),
            }),
        }
    }
    for (icon, token) in &def.icons {
        if problems.len() > MAX_DEF_ERRORS {
            break;
        }
        if theme.color(token).is_some() {
            theme.set_icon(icon.clone(), token.clone());
        } else {
            problems.push(BuildError {
                path: vec![Seg::key("theme"), Seg::key("icons"), Seg::key(icon.clone())],
                message: clip_message(format!("`{token}` is not a colour token of the theme")),
            });
        }
    }
    theme
}
