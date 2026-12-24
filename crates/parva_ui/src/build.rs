//! Building the tree from a definition.
//!
//! The builder walks the [`NodeDef`]s, asks the registered widget kinds for nodes and records
//! what has to be kept fresh ([`Entry`]) in a [`Runtime`]. It collects every problem it finds
//! with the path of the definition node, so the caller can report them all with positions; a
//! failed build is thrown away with [`Runtime::discard`] and the tree is as it was.

use std::rc::Rc;

use taffy::{NodeId, Style};

use crate::Ui;
use crate::binding::Binding;
use crate::def::{
    NodeDef, Seg, StyleDef, TextDef, apply_layout, apply_text, apply_visual, clip_message,
    path_string,
};
use crate::input::Target;
use crate::localize::TextSrc;
use crate::registry::{Built, DefLookup, WidgetCx};
use crate::resolve::ReadSpec;
use crate::runtime::{
    Applied, Compute, DefinedAction, DriverSlot, Entry, Host, MAX_DEF_DEPTH, MAX_DEF_ERRORS,
    MAX_DEF_NODES, MAX_DEF_REPEATS, MAX_REPEAT, Runtime, Shared, TextBinding,
};
use crate::tree::Content;
use crate::widgets::Button;

/// A problem found while building: where in the definition and what.
#[derive(Clone, Debug)]
pub(crate) struct BuildError {
    pub(crate) path: Vec<Seg>,
    pub(crate) message: String,
}

pub(crate) struct Builder<'a> {
    pub(crate) ui: &'a mut Ui,
    lookup: &'a dyn DefLookup,
    shared: Rc<Shared>,
    pub(crate) rt: Runtime,
    pub(crate) errors: Vec<BuildError>,
    item: Option<(String, u32)>,
    owner: Option<usize>,
    depth: usize,
    /// Problems past [`MAX_DEF_ERRORS`], counted and not kept.
    dropped: usize,
    limit_reported: bool,
}

impl<'a> Builder<'a> {
    pub(crate) fn new(ui: &'a mut Ui, lookup: &'a dyn DefLookup, shared: Rc<Shared>) -> Self {
        let rt = Runtime::new(Rc::clone(&shared));
        Self::resume(ui, lookup, rt)
    }

    /// Continues building into an existing runtime (a repeated node got a new count).
    pub(crate) fn resume(ui: &'a mut Ui, lookup: &'a dyn DefLookup, rt: Runtime) -> Self {
        Self {
            ui,
            lookup,
            shared: Rc::clone(&rt.shared),
            rt,
            errors: Vec::new(),
            item: None,
            owner: None,
            depth: 0,
            dropped: 0,
            limit_reported: false,
        }
    }

    /// The runtime, the problems kept and how many more were not kept.
    pub(crate) fn finish(self) -> (Runtime, Vec<BuildError>, usize) {
        (self.rt, self.errors, self.dropped)
    }

    fn error(&mut self, path: &[Seg], extra: Option<&str>, message: impl Into<String>) {
        if self.errors.len() >= MAX_DEF_ERRORS {
            self.dropped += 1;
            return;
        }
        let mut path = path.to_vec();
        if let Some(extra) = extra {
            path.push(Seg::key(extra));
        }
        self.errors.push(BuildError {
            path,
            message: clip_message(message.into()),
        });
    }

    /// Checks every style class of the definition, so a mistake in a class nobody uses yet is
    /// reported too.
    pub(crate) fn check_styles(&mut self) {
        let scale = self.ui.scale();
        let styles = self.shared.styles.clone();
        for (name, style) in &styles {
            let path = [Seg::key("styles"), Seg::key(name.clone())];
            let mut layout = Style::default();
            if let Err(message) = apply_layout(style, &mut layout, scale) {
                self.error(&path, None, message);
            }
            let mut visual = crate::style::Visual::default();
            if let Err(message) = apply_visual(style, &mut visual, &self.shared.theme, scale) {
                self.error(&path, None, message);
            }
            if let Err(message) = apply_text(style, &mut Content::None, &self.shared.theme, scale) {
                self.error(&path, None, message);
            }
        }
    }

    /// Builds the screen `name` under the UI root.
    pub(crate) fn screen(&mut self, name: &str, def: &NodeDef) {
        let mut path = vec![Seg::key("screens"), Seg::key(name)];
        let root = self.ui.root();
        if let Some(node) = self.node(root, def, &mut path) {
            self.rt.screens.push((name.to_owned(), node));
        }
    }

    fn text_source(
        &mut self,
        text: &TextDef,
        path: &[Seg],
        field: &str,
    ) -> (TextSrc, Vec<(String, crate::resolve::BindingId)>) {
        match text {
            TextDef::Literal(text) => (TextSrc::Literal(text.clone()), Vec::new()),
            TextDef::Message(message) => {
                let mut args = Vec::new();
                for (name, binding) in &message.args {
                    match self.lookup.binding(binding) {
                        Some(id) => args.push((name.clone(), id)),
                        None => {
                            let mut at = path.to_vec();
                            at.push(Seg::key(field));
                            at.push(Seg::key("args"));
                            at.push(Seg::key(name.clone()));
                            self.error(&at, None, format!("unknown binding `{binding}`"));
                        }
                    }
                }
                (TextSrc::Key(message.key.clone()), args)
            }
        }
    }

    fn text_binding(
        &mut self,
        text: &TextDef,
        path: &[Seg],
        field: &str,
        markup: bool,
    ) -> (TextBinding, Vec<ReadSpec>) {
        let (src, args) = self.text_source(text, path, field);
        let reads = args
            .iter()
            .flat_map(|(_, id)| self.lookup.reads(*id))
            .collect();
        (TextBinding { src, args, markup }, reads)
    }

    fn binding(
        &mut self,
        name: &str,
        path: &[Seg],
        field: &str,
    ) -> Option<crate::resolve::BindingId> {
        let id = self.lookup.binding(name);
        if id.is_none() {
            self.error(path, Some(field), format!("unknown binding `{name}`"));
        }
        id
    }

    fn push_entry(&mut self, compute: Compute, apply: Applied, reads: Vec<ReadSpec>, l10n: bool) {
        self.rt.entries.push(Entry {
            apply,
            compute,
            reads,
            binding: Binding::with_refs(Vec::new()),
            item: self.item.clone(),
            owner: self.owner,
            uses_l10n: l10n,
        });
    }

    /// The style of a node: its class with its own `style` on top.
    fn style_of(&mut self, def: &NodeDef, path: &[Seg]) -> StyleDef {
        let mut style = StyleDef::default();
        if let Some(class) = &def.class {
            match self.shared.styles.get(class) {
                Some(found) => style = found.clone(),
                None => self.error(
                    path,
                    Some("class"),
                    format!("unknown style class `{class}`"),
                ),
            }
        }
        if let Some(own) = &def.style {
            style = style.merged(own);
        }
        style
    }

    /// Builds one node and its subtree, within the limits of a definition: how many nodes and
    /// how deep. A node past a limit is one problem for the whole definition, then skipped.
    fn node(&mut self, parent: NodeId, def: &NodeDef, path: &mut Vec<Seg>) -> Option<NodeId> {
        if self.depth >= MAX_DEF_DEPTH || self.rt.nodes >= MAX_DEF_NODES {
            if !self.limit_reported {
                self.limit_reported = true;
                let message = if self.depth >= MAX_DEF_DEPTH {
                    format!("nodes are nested more than {MAX_DEF_DEPTH} levels deep")
                } else {
                    format!("the definition has more than {MAX_DEF_NODES} nodes")
                };
                self.error(path, None, message);
            }
            return None;
        }
        self.rt.nodes += 1;
        self.depth += 1;
        let built = self.build_node(parent, def, path);
        self.depth -= 1;
        built
    }

    fn build_node(&mut self, parent: NodeId, def: &NodeDef, path: &mut Vec<Seg>) -> Option<NodeId> {
        if def.kind.is_empty() {
            self.error(path, None, "a node needs a `kind`");
            return None;
        }
        let Some(builder) = self.ui.registry.get(def.kind.as_str()).copied() else {
            self.error(
                path,
                Some("kind"),
                format!("unknown widget kind `{}`", def.kind),
            );
            return None;
        };
        let scale = self.ui.scale();
        let style = self.style_of(def, path);
        let mut placement = Style::default();
        if let Err(message) = apply_layout(&style, &mut placement, scale) {
            self.error(path, Some("style"), message);
        }
        let text = def
            .text
            .as_ref()
            .map(|text| self.text_source(text, path, "text"));
        let mut cx = WidgetCx {
            ui: &mut *self.ui,
            parent,
            def,
            path: path_string(path),
            id: def.id.as_deref(),
            style: &style,
            placement,
            theme: &self.shared.theme,
            text: text.as_ref().map(|(src, _)| src.clone()),
            lookup: self.lookup,
        };
        let built = match builder(&mut cx) {
            Ok(built) => built,
            Err(message) => {
                self.error(path, None, message);
                return None;
            }
        };
        self.finish_node(built, def, &style, text, path)
    }

    fn finish_node(
        &mut self,
        built: Built,
        def: &NodeDef,
        style: &StyleDef,
        text: Option<(TextSrc, Vec<(String, crate::resolve::BindingId)>)>,
        path: &mut Vec<Seg>,
    ) -> Option<NodeId> {
        let Built {
            node,
            body,
            text: text_node,
            mut button,
            driver,
        } = built;
        let scale = self.ui.scale();

        if let Some(id) = &def.id {
            if self.owner.is_some() {
                self.error(
                    path,
                    Some("id"),
                    "ids are not allowed inside a repeated node",
                );
            } else if self.rt.ids.insert(id.clone(), node).is_some() {
                self.error(path, Some("id"), format!("the id `{id}` is used twice"));
            }
        }

        // Style: layout on the node, looks on the node, text looks on the text node.
        let shared = Rc::clone(&self.shared);
        let mut layout = self.ui.tree().style(node);
        if let Err(message) = apply_layout(style, &mut layout, scale) {
            self.error(path, Some("style"), message);
        }
        self.ui.tree_mut().set_style(node, layout);
        let mut failure = None;
        self.ui.tree_mut().modify(node, |data| {
            if let Err(message) = apply_visual(style, &mut data.visual, &shared.theme, scale) {
                failure = Some(message);
            }
        });
        let text_target = text_node.unwrap_or(node);
        self.ui.tree_mut().modify(text_target, |data| {
            if let Err(message) = apply_text(style, &mut data.content, &shared.theme, scale) {
                failure = Some(message);
            }
        });
        if let Some(message) = failure {
            self.error(path, Some("style"), message);
        }

        // Button: the action, then the slot that `enabled` and `tooltip` go through.
        let mut button_slot = None;
        if let Some(button) = &mut button {
            match &def.on_click {
                Some(click) => match self.ui.actions.get(&click.action).copied() {
                    Some(action) => {
                        let args: Vec<(String, i64)> = click
                            .args
                            .iter()
                            .map(|(name, value)| (name.clone(), *value))
                            .collect();
                        let index = self.rt.define_action(DefinedAction { action, args });
                        button.set_target(self.ui.tree_mut(), Target::Defined(index));
                    }
                    None => self.error(
                        path,
                        Some("on_click"),
                        format!("unknown action `{}`", click.action),
                    ),
                },
                None if def.kind == "button" => {
                    self.error(path, None, "a button needs `on_click`");
                }
                None => {}
            }
        } else if def.on_click.is_some() {
            self.error(
                path,
                Some("on_click"),
                format!("`{}` has no button to click", def.kind),
            );
        }
        let has_button = button.is_some();
        if let Some(button) = button
            && (def.enabled.is_some() || def.tooltip.is_some())
        {
            button_slot = Some(self.rt.alloc_button(button));
        }

        if let Some(name) = &def.enabled {
            if has_button {
                if let Some(id) = self.binding(name, path, "enabled")
                    && let Some(slot) = button_slot
                {
                    let reads = self.lookup.reads(id);
                    self.push_entry(Compute::Enabled(id), Applied::Button(slot), reads, false);
                }
            } else {
                self.error(
                    path,
                    Some("enabled"),
                    format!("`{}` has no button to enable", def.kind),
                );
            }
        }
        if let Some(name) = &def.visible
            && let Some(id) = self.binding(name, path, "visible")
        {
            let reads = self.lookup.reads(id);
            self.push_entry(Compute::Visible(id), Applied::Node(node), reads, false);
        }

        // Text: a localised text becomes an entry; a literal was set by the builder.
        if let Some((src, args)) = text {
            match (&src, text_node) {
                (TextSrc::Key(_), Some(target)) => {
                    let markup = self.ui.tree().rich(target).is_some();
                    let reads = args
                        .iter()
                        .flat_map(|(_, id)| self.lookup.reads(*id))
                        .collect();
                    let binding = TextBinding { src, args, markup };
                    self.push_entry(Compute::Text(binding), Applied::Node(target), reads, true);
                }
                (TextSrc::Literal(_), Some(_)) => {}
                (_, None) => {
                    self.error(path, Some("text"), format!("`{}` has no text", def.kind));
                }
            }
        }

        if let Some(tooltip) = &def.tooltip {
            let mut reads = Vec::new();
            let mut parts = [None, None];
            for (slot, (field, part)) in [("title", &tooltip.title), ("body", &tooltip.body)]
                .into_iter()
                .enumerate()
            {
                if let Some(part) = part {
                    let mut at = path.clone();
                    at.push(Seg::key("tooltip"));
                    let (binding, part_reads) = self.text_binding(part, &at, field, false);
                    reads.extend(part_reads);
                    parts[slot] = Some(binding);
                }
            }
            let [title, body] = parts;
            let apply = button_slot.map_or(Applied::Node(node), Applied::Button);
            self.push_entry(Compute::Tooltip { title, body }, apply, reads, true);
        }

        if let Some(driver) = driver {
            self.rt.drivers.push(DriverSlot {
                id: def.id.clone(),
                owner: self.owner,
                driver,
            });
        }

        // Children.
        if let Some(repeat) = &def.repeat {
            let Some(body) = body else {
                self.error(
                    path,
                    Some("repeat"),
                    format!("`{}` takes no children", def.kind),
                );
                return Some(node);
            };
            if self.owner.is_some() {
                self.error(path, Some("repeat"), "a repeated node cannot repeat again");
                return Some(node);
            }
            if self.rt.hosts.len() >= MAX_DEF_REPEATS {
                self.error(
                    path,
                    Some("repeat"),
                    format!("a definition may have at most {MAX_DEF_REPEATS} repeated nodes"),
                );
            } else if let Some(count) = self.binding(&repeat.count, path, "repeat") {
                let host = self.rt.hosts.len();
                self.rt.hosts.push(Host {
                    node: body,
                    template: def.children.clone(),
                    path: path.clone(),
                    item: repeat.item.clone(),
                    built: 0,
                    nodes: 0,
                });
                let reads = self.lookup.reads(count);
                self.push_entry(Compute::Count(count), Applied::Host(host), reads, false);
                // Build one copy and throw it away, so a mistake in the template is reported
                // when the definition loads and not when the first copy appears.
                self.rebuild_host(host, 1);
                self.rebuild_host(host, 0);
            }
        } else if let Some(body) = body {
            for (index, child) in def.children.iter().enumerate() {
                path.push(Seg::key("children"));
                path.push(Seg::Index(index));
                self.node(body, child, path);
                path.pop();
                path.pop();
            }
        } else if !def.children.is_empty() {
            self.error(
                path,
                Some("children"),
                format!("`{}` takes no children", def.kind),
            );
        }
        Some(node)
    }

    /// Replaces the copies of a repeated node by `count` fresh ones.
    pub(crate) fn rebuild_host(&mut self, host: usize, count: usize) {
        self.rt.clear_host(self.ui, host);
        let count = count.min(MAX_REPEAT);
        let Some(h) = self.rt.hosts.get(host) else {
            return;
        };
        // The copies that went count no more towards the limit.
        self.rt.nodes = self.rt.nodes.saturating_sub(h.nodes);
        let nodes_before = self.rt.nodes;
        let (body, template, base, item) =
            (h.node, h.template.clone(), h.path.clone(), h.item.clone());
        for index in 0..count {
            let index_u32 = u32::try_from(index).unwrap_or(u32::MAX);
            self.item = Some((item.clone(), index_u32));
            self.owner = Some(host);
            let mut path = base.clone();
            for (child_index, child) in template.iter().enumerate() {
                path.push(Seg::key("children"));
                path.push(Seg::Index(child_index));
                self.node(body, child, &mut path);
                path.pop();
                path.pop();
            }
        }
        self.item = None;
        self.owner = None;
        let made = self.rt.nodes - nodes_before;
        if let Some(h) = self.rt.hosts.get_mut(host) {
            h.built = count;
            h.nodes = made;
        }
    }
}

impl Runtime {
    pub(crate) fn alloc_button(&mut self, button: Button) -> usize {
        if let Some(slot) = self.free_buttons.pop() {
            self.buttons[slot] = Some(button);
            slot
        } else {
            self.buttons.push(Some(button));
            self.buttons.len() - 1
        }
    }

    pub(crate) fn define_action(&mut self, action: DefinedAction) -> u32 {
        let index = match self
            .actions
            .iter()
            .position(|known| known.action == action.action && known.args == action.args)
        {
            Some(index) => index,
            None => {
                self.actions.push(action);
                self.actions.len() - 1
            }
        };
        u32::try_from(index).unwrap_or(u32::MAX)
    }

    /// Removes the copies of a repeated node: their nodes, their entries and their data
    /// drivers.
    pub(crate) fn clear_host(&mut self, ui: &mut Ui, host: usize) {
        let Some(h) = self.hosts.get(host) else {
            return;
        };
        ui.tree_mut().clear_children(h.node);
        let mut freed = Vec::new();
        self.entries.retain(|entry| {
            if entry.owner == Some(host) {
                if let Applied::Button(slot) = entry.apply {
                    freed.push(slot);
                }
                false
            } else {
                true
            }
        });
        for slot in freed {
            if let Some(entry) = self.buttons.get_mut(slot) {
                *entry = None;
            }
            if !self.free_buttons.contains(&slot) {
                self.free_buttons.push(slot);
            }
        }
        let mut kept = Vec::new();
        for mut slot in std::mem::take(&mut self.drivers) {
            if slot.owner == Some(host) {
                slot.driver.teardown(ui);
            } else {
                kept.push(slot);
            }
        }
        self.drivers = kept;
    }
}
