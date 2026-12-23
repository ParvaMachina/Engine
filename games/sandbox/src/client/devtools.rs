//! What the developer tools need to know about the sandbox: which tables exist, which edit is a
//! command, what the numbers of events and issuers are called, what the console can do, which
//! rules can be explained and what the localisation could not find.
//!
//! The tools are for developers and speak English whatever language the game shows.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use parva_content::ContentDb;
use parva_det::Fx;
use parva_devtools::{
    CellEdit, ConsoleCx, ConsoleHandler, ConsoleVerb, EditHandler, ExplainTree, NameSource,
    RuleEntry, RuleSource, StringsReport, StringsSource, TableSource,
};
use parva_host::{HostView, Published};
use parva_l10n::{Localization, MessageRef};
use parva_rules::{Breakdown, Ctx, ExplainNode, ModifierTarget};
use parva_sim::{AnyTable, Issuer, Snapshot};

use super::commands::{Attempt, CommandPort, submit_controller, submit_tax};
use super::numbers::parse_fx;
use super::strings::{
    EventText, country_key, country_name, event_text, localization, translation_layers,
};
use crate::sim::commands::{controller_issuer, is_ai_issuer, issuer_of};
use crate::sim::content::{CONSTRUCTION_SPEED, Runtime, event_runtime};
use crate::sim::setup::pack_tag;
use crate::sim::systems::tax_efficiency;
use crate::sim::tables::{ArmyTable, CountryId, CountryTable, OpinionTable, ProvinceTable};
use crate::sim::view::WorldData;

/// The tables of the sandbox world the inspector shows.
#[derive(Clone, Copy, Debug, Default)]
pub struct SandboxTables;

impl TableSource for SandboxTables {
    fn tables<'a>(&self, snapshot: &'a Snapshot) -> Vec<&'a dyn AnyTable> {
        let mut tables: Vec<&'a dyn AnyTable> = Vec::new();
        if let Some(table) = snapshot.table::<CountryTable>() {
            tables.push(table);
        }
        if let Some(table) = snapshot.table::<ProvinceTable>() {
            tables.push(table);
        }
        if let Some(table) = snapshot.table::<ArmyTable>() {
            tables.push(table);
        }
        if let Some(table) = snapshot.table::<OpinionTable>() {
            tables.push(table);
        }
        tables
    }
}

/// The content the tools word their answers with: the database and the layers whose
/// translations name its definitions.
#[derive(Debug)]
pub struct ToolContent {
    db: ContentDb,
    layers: Vec<PathBuf>,
}

impl ToolContent {
    /// `db` and the directories of its content and UI layers.
    pub fn new(db: ContentDb, layers: Vec<PathBuf>) -> Arc<ToolContent> {
        Arc::new(ToolContent { db, layers })
    }

    /// The English messages the tools read.
    fn english(&self) -> Result<Localization, String> {
        let mut l10n = localization(0)?;
        translation_layers(&self.layers)?
            .load_into(&mut l10n)
            .map_err(|issues| format!("{} translation issue(s)", issues.len()))?;
        Ok(l10n)
    }
}

/// Edits that are commands: only a country's tax rate has one.
pub struct SandboxEdits {
    port: Arc<CommandPort>,
    content: Arc<ToolContent>,
}

impl SandboxEdits {
    /// Edits that share `port`'s sequence numbers with the rest of the client.
    pub fn new(port: Arc<CommandPort>, content: Arc<ToolContent>) -> SandboxEdits {
        SandboxEdits { port, content }
    }
}

impl EditHandler for SandboxEdits {
    fn edit(
        &mut self,
        host: &HostView,
        published: &Published,
        edit: &CellEdit<'_>,
    ) -> Result<String, String> {
        if (edit.table, edit.column) != ("country", "tax_rate") {
            return Err(format!(
                "no command edits {}.{}; only country.tax_rate can be changed from here",
                edit.table, edit.column
            ));
        }
        let rate = parse_fx(edit.text)
            .ok_or_else(|| format!("`{}` is not a number (try 0.25 or 25%)", edit.text))?;
        let country = CountryId::new(edit.row, 0);
        let countries = published
            .snapshot
            .table::<CountryTable>()
            .ok_or("the world has no country table")?;
        if !countries.contains(country) {
            return Err(format!("row {} is not a country", edit.row));
        }
        // The command is the country's own: the edit asks the country to change its rate.
        set_tax(host, &self.port, &self.content, published, country, rate)
    }
}

/// Sends the tax command and words what came of it in English.
fn set_tax(
    host: &HostView,
    port: &CommandPort,
    content: &ToolContent,
    published: &Published,
    country: CountryId,
    rate: Fx,
) -> Result<String, String> {
    let l10n = content.english()?;
    let tag = published
        .snapshot
        .table::<CountryTable>()
        .and_then(|countries| countries.get_tag(country))
        .ok_or("there is no such country")?;
    let name = MessageRef::new(country_key(&content.db, tag));
    let attempt = submit_tax(host, port, country, country, rate, name);
    let text = attempt
        .status()
        .render(&l10n, &content.db, &published.snapshot);
    match attempt {
        Attempt::Queued(_) => Ok(text),
        Attempt::Refused(_) => Err(text),
    }
}

/// The names of the content's events and of the issuers of commands.
pub struct SandboxNames {
    events: Vec<EventNames>,
    countries: Vec<String>,
}

struct EventNames {
    title: String,
    options: Vec<String>,
    table: &'static str,
}

impl SandboxNames {
    /// The names of the events of `content`; `countries` are the country tags by row, for the
    /// issuer names.
    ///
    /// # Errors
    ///
    /// Fails when the events or the built-in translations cannot be read.
    pub fn new(content: &ToolContent, countries: &[u32]) -> Result<SandboxNames, String> {
        let l10n = content.english()?;
        let db = &content.db;
        let runtime = event_runtime(db).map_err(|error| error.to_string())?;
        let events = runtime
            .set()
            .events()
            .iter()
            .map(|event| EventNames {
                title: event_text(&l10n, db, event.id(), EventText::Title, &[]),
                options: event
                    .options()
                    .iter()
                    .map(|option| {
                        event_text(&l10n, db, event.id(), EventText::Option(option.id()), &[])
                    })
                    .collect(),
                table: event.table(),
            })
            .collect();
        Ok(SandboxNames {
            events,
            countries: countries
                .iter()
                .map(|tag| country_name(&l10n, db, *tag))
                .collect(),
        })
    }

    fn event(&self, def: u32) -> Option<&EventNames> {
        self.events.get(usize::try_from(def).ok()?)
    }
}

impl NameSource for SandboxNames {
    fn event_name(&self, def: u32) -> Option<String> {
        self.event(def).map(|event| event.title.clone())
    }

    fn option_name(&self, def: u32, option: u32) -> Option<String> {
        self.event(def)?
            .options
            .get(usize::try_from(option).ok()?)
            .cloned()
    }

    fn scope_table(&self, def: u32) -> Option<&'static str> {
        self.event(def).map(|event| event.table)
    }

    fn issuer_name(&self, issuer: Issuer) -> Option<String> {
        self.countries.iter().enumerate().find_map(|(row, name)| {
            let country = CountryId::new(u32::try_from(row).ok()?, 0);
            if issuer == issuer_of(country) {
                Some(format!("player of {name}"))
            } else if is_ai_issuer(issuer) && issuer == controller_issuer(country, true) {
                Some(format!("AI of {name}"))
            } else {
                None
            }
        })
    }
}

/// The verbs of the console: what a developer can order a country to do.
pub struct SandboxConsole {
    port: Arc<CommandPort>,
    content: Arc<ToolContent>,
}

impl SandboxConsole {
    /// Verbs that share `port`'s sequence numbers with the rest of the client.
    pub fn new(port: Arc<CommandPort>, content: Arc<ToolContent>) -> SandboxConsole {
        SandboxConsole { port, content }
    }
}

fn country_by_tag(published: &Published, tag: &str) -> Result<CountryId, String> {
    let countries = published
        .snapshot
        .table::<CountryTable>()
        .ok_or("the world has no country table")?;
    let packed = pack_tag(&tag.to_ascii_lowercase())
        .ok_or_else(|| format!("`{tag}` is not a country tag"))?;
    countries
        .ids()
        .find(|id| countries.get_tag(*id) == Some(packed))
        .ok_or_else(|| format!("there is no country `{tag}`"))
}

impl ConsoleHandler for SandboxConsole {
    fn verbs(&self) -> Vec<ConsoleVerb> {
        vec![
            ConsoleVerb {
                name: "tax",
                usage: "<country> <rate>",
                summary: "set a country's tax rate (0.25 or 25%)",
            },
            ConsoleVerb {
                name: "control",
                usage: "<country> ai|player",
                summary: "say who plays a country",
            },
        ]
    }

    fn run(&mut self, cx: &ConsoleCx<'_>, verb: &str, args: &[String]) -> Result<String, String> {
        match (verb, args) {
            ("tax", [tag, rate]) => {
                let country = country_by_tag(cx.published, tag)?;
                let rate = parse_fx(rate).ok_or_else(|| format!("`{rate}` is not a number"))?;
                set_tax(
                    cx.view,
                    &self.port,
                    &self.content,
                    cx.published,
                    country,
                    rate,
                )
            }
            ("control", [tag, who]) => {
                let country = country_by_tag(cx.published, tag)?;
                let ai = match who.as_str() {
                    "ai" => true,
                    "player" => false,
                    _ => return Err("say `ai` or `player`".to_owned()),
                };
                match submit_controller(cx.view, &self.port, country, ai) {
                    Ok(()) => Ok(format!("{tag} is played by the {who} from the next tick")),
                    Err(attempt) => Err(attempt.status().render(
                        &self.content.english()?,
                        &self.content.db,
                        &cx.published.snapshot,
                    )),
                }
            }
            _ => Err(format!("usage: see `help`; `{verb}` takes two arguments")),
        }
    }
}

/// The two modifier keys of the sandbox, explained per country.
#[derive(Clone, Copy, Debug, Default)]
pub struct SandboxRules;

const RULE_TAX: &str = "tax_efficiency";
const RULE_CONSTRUCTION: &str = "construction_speed";

impl RuleSource for SandboxRules {
    fn rules(&self) -> Vec<RuleEntry> {
        [
            (
                RULE_TAX,
                "base 0 plus the modifiers, held between -0.5 and 0.5",
            ),
            (
                RULE_CONSTRUCTION,
                "base 1 plus the modifiers, held between 0.25 and 2",
            ),
        ]
        .into_iter()
        .map(|(name, source)| RuleEntry {
            kind: "modifier key".to_owned(),
            name: name.to_owned(),
            scope_table: Some("country".to_owned()),
            source: source.to_owned(),
        })
        .collect()
    }

    fn explain(
        &self,
        snapshot: &Snapshot,
        rule: &str,
        row: Option<u32>,
    ) -> Result<ExplainTree, String> {
        let row = row.ok_or("pick a country row")?;
        let country = CountryId::new(row, 0);
        let breakdown = match rule {
            RULE_TAX => tax_efficiency(snapshot, country).ok_or("there is no such country")?,
            RULE_CONSTRUCTION => construction_breakdown(snapshot, country)?,
            _ => return Err(format!("there is no rule `{rule}`")),
        };
        Ok(explain_tree(rule, &breakdown))
    }
}

fn construction_breakdown(snapshot: &Snapshot, country: CountryId) -> Result<Breakdown, String> {
    let runtime = snapshot
        .resource::<Runtime>()
        .ok_or_else(|| "the content runtime is not available".to_owned())?;
    if !snapshot
        .table::<CountryTable>()
        .is_some_and(|countries| countries.contains(country))
    {
        return Err("there is no such country".to_owned());
    }
    let data = WorldData(snapshot);
    let mut scopes = vec![None; runtime.actor_scope + 1];
    scopes[runtime.actor_scope] = Some(country.index());
    runtime
        .modifiers
        .breakdown_in(
            &runtime.schema,
            ModifierTarget {
                table: "country",
                row: country.index(),
            },
            CONSTRUCTION_SPEED,
            Fx::ONE,
            runtime.actor_scope,
            &Ctx::new(&data, &scopes),
        )
        .map_err(|error| error.to_string())
}

fn node_tree(node: &ExplainNode) -> ExplainTree {
    ExplainTree {
        text: node.text.clone(),
        value: node.value.to_string(),
        children: node.children.iter().map(node_tree).collect(),
    }
}

fn explain_tree(rule: &str, breakdown: &Breakdown) -> ExplainTree {
    ExplainTree {
        text: rule.to_owned(),
        value: breakdown.total.to_string(),
        children: breakdown
            .items
            .iter()
            .map(|item| ExplainTree {
                text: format!(
                    "source {}:{} ({})",
                    item.source.kind,
                    item.source.id,
                    item.layer.name()
                ),
                value: if item.active {
                    item.amount.to_string()
                } else {
                    format!("inactive ({})", item.amount)
                },
                children: item
                    .condition
                    .iter()
                    .chain(item.amount_explain.iter())
                    .map(node_tree)
                    .collect(),
            })
            .collect(),
    }
}

/// What the client's localisation recorded, shared with the developer tools: the client writes
/// it, the tools read it and ask for it to be forgotten.
#[derive(Clone, Debug, Default)]
pub struct SharedStrings {
    state: Arc<Mutex<StringsState>>,
}

#[derive(Debug, Default)]
struct StringsState {
    report: StringsReport,
    clear: bool,
}

impl SharedStrings {
    /// Writes down what `l10n` recorded, after forgetting it first when the tools asked.
    pub fn record(&self, l10n: &Localization) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if std::mem::take(&mut state.clear) {
            l10n.clear_missing();
            l10n.clear_format_errors();
        }
        state.report = StringsReport {
            locale: l10n.active().to_string(),
            missing: l10n
                .missing()
                .into_iter()
                .map(|(locale, key)| (locale.to_string(), key))
                .collect(),
            format_errors: l10n
                .format_errors()
                .into_iter()
                .map(|(locale, key, error)| (locale.to_string(), key, error))
                .collect(),
        };
    }
}

impl StringsSource for SharedStrings {
    fn report(&self) -> StringsReport {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .report
            .clone()
    }

    fn clear(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.clear = true;
        state.report.missing.clear();
        state.report.format_errors.clear();
    }
}
