//! The rule inspector: the rules, modifiers and derived values a game's content defines, and the
//! explanation of what one of them evaluates to for one row.
//!
//! The rule language lives in `parva_rules`, which this crate does not link against (the tools sit
//! on the presentation side of the layers). The game owns a [`RuleSource`]: it lists its rules and
//! explains one on request, as an [`ExplainTree`], plain data that mirrors the engine's explanation:
//! every node has the text of the sub-expression and the value it came to, and its operands as
//! children. The panel only draws it.

use parva_sim::Snapshot;

use crate::panel::{Panel, PanelCx};

/// One rule the game's content defines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleEntry {
    /// What it is: `trigger`, `modifier`, `derived`, `effect`... (the game's words).
    pub kind: String,
    /// Its name in the content.
    pub name: String,
    /// The table whose rows it is evaluated for; `None` when it needs no row.
    pub scope_table: Option<String>,
    /// Its source text.
    pub source: String,
}

/// One node of an explanation: a sub-expression and the value it came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExplainTree {
    /// The sub-expression, or a label (a modifier's name).
    pub text: String,
    /// The value it evaluated to, as text.
    pub value: String,
    /// Its operands or the items of a breakdown, in order.
    pub children: Vec<ExplainTree>,
}

impl ExplainTree {
    /// Indented text: one `text = value` line per node.
    pub fn render(&self) -> String {
        let mut out = String::new();
        self.render_into(&mut out, 0);
        out
    }

    fn render_into(&self, out: &mut String, depth: usize) {
        out.push_str(&"  ".repeat(depth));
        out.push_str(&one_line(&self.text));
        out.push_str(" = ");
        out.push_str(&self.value);
        out.push('\n');
        for child in &self.children {
            child.render_into(out, depth + 1);
        }
    }

    /// Nodes in the tree, this one included.
    pub fn node_count(&self) -> usize {
        1 + self
            .children
            .iter()
            .map(ExplainTree::node_count)
            .sum::<usize>()
    }
}

/// The text collapsed onto one line.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The rules of a game and their explanations.
pub trait RuleSource {
    /// Every rule, in the order the panel lists them.
    fn rules(&self) -> Vec<RuleEntry>;

    /// Explains `rule` against `snapshot`, for the row at slot `row` of its scope table (`None` for
    /// a rule that needs none).
    ///
    /// # Errors
    ///
    /// Why it cannot be explained (no such rule, no such row, a failure while evaluating).
    fn explain(
        &self,
        snapshot: &Snapshot,
        rule: &str,
        row: Option<u32>,
    ) -> Result<ExplainTree, String>;
}

/// The rules in `rules` that read as `filter` (case-insensitive substring of the kind or the
/// name); all of them for an empty filter. Indexes into `rules`.
pub fn filter_rules(rules: &[RuleEntry], filter: &str) -> Vec<usize> {
    let filter = filter.trim().to_lowercase();
    rules
        .iter()
        .enumerate()
        .filter(|(_, rule)| {
            filter.is_empty()
                || rule.name.to_lowercase().contains(&filter)
                || rule.kind.to_lowercase().contains(&filter)
        })
        .map(|(index, _)| index)
        .collect()
}

/// The rule inspector tab.
pub struct RulesPanel {
    source: Box<dyn RuleSource>,
    rules: Vec<RuleEntry>,
    filter: String,
    selected: Option<usize>,
    row: u32,
    follow: bool,
    last: Option<Explained>,
}

struct Explained {
    key: (u64, u64, usize, u32),
    result: Result<ExplainTree, String>,
}

impl RulesPanel {
    /// A panel over the rules of `source`.
    pub fn new(source: Box<dyn RuleSource>) -> RulesPanel {
        let rules = source.rules();
        RulesPanel {
            source,
            rules,
            filter: String::new(),
            selected: None,
            row: 0,
            follow: false,
            last: None,
        }
    }

    fn explain(&mut self, cx: &PanelCx<'_>) {
        let Some(index) = self.selected else {
            return;
        };
        let Some(rule) = self.rules.get(index) else {
            return;
        };
        let row = rule.scope_table.is_some().then_some(self.row);
        let result = self.source.explain(&cx.published.snapshot, &rule.name, row);
        self.last = Some(Explained {
            key: (cx.generation, cx.published.sequence, index, self.row),
            result,
        });
    }
}

fn show_tree(ui: &mut egui::Ui, tree: &ExplainTree, path: &mut Vec<usize>) {
    let title = format!("{} = {}", one_line(&tree.text), tree.value);
    if tree.children.is_empty() {
        ui.label(title);
        return;
    }
    let depth = path.len();
    egui::CollapsingHeader::new(title)
        .id_salt(path.clone())
        .default_open(depth < 2)
        .show(ui, |ui| {
            for (index, child) in tree.children.iter().enumerate() {
                path.push(index);
                show_tree(ui, child, path);
                path.pop();
            }
        });
}

impl Panel for RulesPanel {
    fn title(&self) -> &str {
        "Rules"
    }

    fn show(&mut self, ui: &mut egui::Ui, cx: &mut PanelCx<'_>) {
        if self.rules.is_empty() {
            ui.label("The game's content defines no rules.");
            return;
        }
        ui.horizontal(|ui| {
            ui.label("filter");
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .desired_width(160.0)
                    .hint_text("name or kind"),
            );
            ui.weak(format!("{} rules", self.rules.len()));
        });
        let shown = filter_rules(&self.rules, &self.filter);
        egui::ScrollArea::vertical()
            .id_salt("rules_list")
            .max_height(120.0)
            .show(ui, |ui| {
                for index in &shown {
                    let rule = &self.rules[*index];
                    let chosen = self.selected == Some(*index);
                    if ui
                        .selectable_label(chosen, format!("{}: {}", rule.kind, rule.name))
                        .clicked()
                        && !chosen
                    {
                        self.selected = Some(*index);
                        self.last = None;
                    }
                }
            });
        ui.separator();

        let Some(index) = self.selected else {
            ui.weak("Pick a rule to read its source and explain it.");
            return;
        };
        let Some(rule) = self.rules.get(index) else {
            return;
        };
        ui.strong(format!("{} `{}`", rule.kind, rule.name));
        ui.monospace(rule.source.clone());
        let needs_row = rule.scope_table.clone();
        ui.horizontal(|ui| {
            if let Some(table) = &needs_row {
                ui.label(format!("row of `{table}`"));
                ui.add(egui::DragValue::new(&mut self.row).speed(0.2));
            }
            ui.checkbox(&mut self.follow, "follow the simulation");
        });
        let key = (cx.generation, cx.published.sequence, index, self.row);
        let stale = self.last.as_ref().is_none_or(|last| last.key != key);
        let explain_now = ui.button("Explain").clicked();
        if explain_now || (self.follow && stale) {
            self.explain(cx);
        }
        match &self.last {
            None => {
                ui.weak("Not explained yet.");
            }
            Some(Explained { key: at, result }) => {
                if at.1 != cx.published.sequence {
                    ui.weak(format!(
                        "As of an earlier publication (now {}).",
                        cx.published.sequence
                    ));
                }
                match result {
                    Ok(tree) => {
                        ui.label(format!("{} node(s)", tree.node_count()));
                        egui::ScrollArea::vertical()
                            .id_salt("rules_tree")
                            .auto_shrink(false)
                            .show(ui, |ui| show_tree(ui, tree, &mut Vec::new()));
                    }
                    Err(why) => {
                        ui.colored_label(ui.visuals().error_fg_color, why.clone());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(text: &str, value: &str) -> ExplainTree {
        ExplainTree {
            text: text.to_owned(),
            value: value.to_owned(),
            children: Vec::new(),
        }
    }

    #[test]
    fn a_tree_renders_one_indented_line_per_node() {
        let tree = ExplainTree {
            text: "a\n  and b".to_owned(),
            value: "false".to_owned(),
            children: vec![leaf("a", "true"), leaf("b", "false")],
        };
        assert_eq!(tree.node_count(), 3);
        assert_eq!(tree.render(), "a and b = false\n  a = true\n  b = false\n");
    }

    #[test]
    fn rules_filter_by_name_and_kind() {
        let rules = vec![
            RuleEntry {
                kind: "trigger".to_owned(),
                name: "can_declare_war".to_owned(),
                scope_table: Some("country".to_owned()),
                source: String::new(),
            },
            RuleEntry {
                kind: "modifier".to_owned(),
                name: "tax_income".to_owned(),
                scope_table: None,
                source: String::new(),
            },
        ];
        assert_eq!(filter_rules(&rules, ""), [0, 1]);
        assert_eq!(filter_rules(&rules, "WAR"), [0]);
        assert_eq!(filter_rules(&rules, "modifier"), [1]);
        assert!(filter_rules(&rules, "zzz").is_empty());
    }
}
