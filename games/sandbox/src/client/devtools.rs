//! What the developer tools need to know about the sandbox: which tables exist, which edit is a
//! command, what the numbers of events and issuers are called, what the console can do, which
//! rules can be explained, what the localisation could not find, what a country knows of the
//! world and why its AI decided as it did.
//!
//! The tools are for developers and speak English whatever language the game shows.

use std::cell::OnceCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use parva_ai::{AiGoalTable, AiMemoryTable, CandidateTrace, DecisionTracer, TurnKind, TurnTrace};
use parva_app::{HostHandle, Overlay, OverlayCx};
use parva_cli::{DEFAULT_SCENARIO, Game, SimStart};
use parva_content::ContentDb;
use parva_det::Fx;
use parva_devtools::{
    ActorEntry, ActorState, AiSource, CandidateView, CellEdit, ConsoleCx, ConsoleHandler,
    ConsoleVerb, EditHandler, ExplainTree, GoalRow, KnowledgeRow, KnowledgeSource, MapRequest,
    MemoryRow, NameSource, PendingReplay, ReplayReply, Replayed, RuleEntry, RuleSource,
    StringsReport, StringsSource, TableSource, TurnView, guarded, replay_channel,
};
use parva_gfx::{GfxError, wgpu};
use parva_host::{HostView, Published};
use parva_l10n::{Localization, MessageRef};
use parva_platform::Window;
use parva_platform::winit::event::WindowEvent;
use parva_rules::{Breakdown, Ctx, ExplainNode, ModifierTarget};
use parva_sim::{
    AiDecision, AiRecord, AnyTable, CommandRecord, CommandSource, FromCellValue, Issuer, Known,
    PlayerView, RawRef, RowId, Snapshot, Source, TableTag, TaggedRow,
};

use super::commands::{Attempt, CommandPort, submit_controller, submit_tax};
use super::numbers::parse_fx;
use super::strings::{
    EventText, country_key, country_name, event_text, localization, province_name,
    translation_layers,
};
use super::view::with_country_view;
use crate::SandboxGame;
use crate::sim::ai::VOCABULARY;
use crate::sim::commands::{controller_issuer, is_ai_issuer, issuer_of};
use crate::sim::content::{CONSTRUCTION_SPEED, Runtime, event_runtime};
use crate::sim::map::graph;
use crate::sim::setup::pack_tag;
use crate::sim::systems::tax_efficiency;
use crate::sim::tables::{ArmyTable, CountryId, CountryTable, OpinionTable, ProvinceTable};
use crate::sim::view::WorldData;

/// The least ticks between two states kept to replay decisions from.
pub const KEEP_EVERY: u64 = 8;
/// The most states kept: at least [`KEEP_EVERY`] times as many ticks can be replayed.
pub const KEPT_STATES: usize = 64;
/// The records a replay keeps: more than the row systems write in one tick.
const REPLAY_LOG: usize = 4096;
/// How often a replay waiting for the command log looks whether it is still wanted.
const CANCEL_CHECK: Duration = Duration::from_millis(50);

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

/// What the client and the developer tools share. The client's localisation writes down what it
/// recorded and the tools read it and ask for it to be forgotten; the client keeps published
/// states for the tools to replay decisions from, and paints the map the tools asked for.
#[derive(Clone, Debug, Default)]
pub struct SharedStrings {
    state: Arc<Mutex<StringsState>>,
    link: Arc<Mutex<Link>>,
}

#[derive(Debug, Default)]
struct Link {
    window_open: bool,
    map: Option<MapRequest>,
    history: History,
}

/// Published states of one stretch of play: nothing was loaded, rewound or reloaded between them.
#[derive(Debug, Default)]
struct History {
    generation: u64,
    db: Option<Arc<ContentDb>>,
    newest: u64,
    kept: VecDeque<Snapshot>,
}

#[derive(Debug, Default)]
struct StringsState {
    report: StringsReport,
    clear: bool,
}

/// The developer tools as the client attaches them: it says through `link` whether their window
/// is open, so that what is for developers only (the debug map) is there only then. An overlay
/// the application switches off is dropped, which closes it too.
pub struct TrackedOverlay {
    tools: Box<dyn Overlay>,
    link: SharedStrings,
    open: bool,
}

impl TrackedOverlay {
    /// Wraps `tools`, whose window starts as `start_visible` says.
    pub fn new(tools: Box<dyn Overlay>, link: SharedStrings, start_visible: bool) -> Self {
        link.set_window_open(start_visible);
        TrackedOverlay {
            tools,
            link,
            open: start_visible,
        }
    }
}

impl Overlay for TrackedOverlay {
    fn raw_event(&mut self, window: &Window, event: &WindowEvent) -> bool {
        self.tools.raw_event(window, event)
    }

    fn prepare(&mut self, cx: &mut OverlayCx<'_>) -> Result<bool, GfxError> {
        self.tools.prepare(cx)
    }

    fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.tools.draw(pass);
    }

    fn toggle(&mut self) {
        self.tools.toggle();
        self.open = !self.open;
        self.link.set_window_open(self.open);
    }

    fn name(&self) -> &str {
        self.tools.name()
    }
}

impl Drop for TrackedOverlay {
    fn drop(&mut self) {
        self.link.set_window_open(false);
    }
}

impl SharedStrings {
    fn link(&self) -> MutexGuard<'_, Link> {
        self.link.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the window of the tools is open.
    pub fn window_open(&self) -> bool {
        self.link().window_open
    }

    /// Says whether the window of the tools is open ([`TrackedOverlay`] does).
    pub fn set_window_open(&self, open: bool) {
        self.link().window_open = open;
    }

    /// The map the tools asked the client to paint.
    pub fn map_request(&self) -> Option<MapRequest> {
        self.link().map
    }

    /// Takes the map back from the tools (the player picked a map mode).
    pub fn clear_map_request(&self) {
        self.link().map = None;
    }

    /// Keeps the published state now and then, to replay decisions from. `generation` is the
    /// session's ([`HostHandle::generation`]) and `db` the content it runs with: a restart, a
    /// content reload or a rewind starts over.
    pub fn observe(&self, generation: u64, published: &Published, db: &Arc<ContentDb>) {
        let mut link = self.link();
        let history = &mut link.history;
        let same = history.generation == generation
            && history
                .db
                .as_ref()
                .is_some_and(|held| Arc::ptr_eq(held, db));
        if !same || published.tick < history.newest {
            history.kept.clear();
            history.generation = generation;
            history.db = Some(Arc::clone(db));
        }
        history.newest = published.tick;
        let due = history
            .kept
            .back()
            .is_none_or(|last| published.tick >= last.tick().saturating_add(KEEP_EVERY));
        if due {
            history.kept.push_back(published.snapshot.clone());
            if history.kept.len() > KEPT_STATES {
                history.kept.pop_front();
            }
        }
    }

    /// Keeps the states across a restart of the session around the same simulation, as a save
    /// makes: `before` and `after` are [`HostHandle::generation`] on both sides of it.
    pub fn carry_over(&self, before: u64, after: u64) {
        let history = &mut self.link().history;
        if history.generation == before {
            history.generation = after;
        }
    }

    /// The newest kept state of `tick` or before, with the content it ran with.
    fn kept_at(&self, tick: u64) -> Option<(Snapshot, Arc<ContentDb>)> {
        let link = self.link();
        let history = &link.history;
        let snapshot = history.kept.iter().rev().find(|kept| kept.tick() <= tick)?;
        Some((snapshot.clone(), Arc::clone(history.db.as_ref()?)))
    }

    /// The tick of the oldest kept state.
    pub fn oldest_kept(&self) -> Option<u64> {
        self.link().history.kept.front().map(Snapshot::tick)
    }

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

/// What the panels call the rows of the world, in English.
struct Names {
    content: Arc<ToolContent>,
    english: OnceCell<Option<Localization>>,
}

impl Names {
    fn new(content: Arc<ToolContent>) -> Names {
        Names {
            content,
            english: OnceCell::new(),
        }
    }

    fn english(&self) -> Option<&Localization> {
        self.english
            .get_or_init(|| {
                self.content
                    .english()
                    .inspect_err(|error| tracing::warn!(%error, "the tools show ids"))
                    .ok()
            })
            .as_ref()
    }

    fn country(&self, snapshot: &Snapshot, row: u32) -> String {
        if row == u32::MAX {
            return "none".to_owned();
        }
        let tag = snapshot
            .table::<CountryTable>()
            .and_then(|countries| countries.get_tag(CountryId::new(row, 0)));
        match (tag, self.english()) {
            (Some(tag), Some(l10n)) => country_name(l10n, &self.content.db, tag),
            _ => format!("country {row}"),
        }
    }

    fn province(&self, row: u32) -> String {
        if row == u32::MAX {
            return "none".to_owned();
        }
        let key = graph().ok().and_then(|graph| {
            let province = graph.provinces().get(usize::try_from(row).ok()?)?;
            Some(province.key.as_str())
        });
        match (key, self.english()) {
            (Some(key), Some(l10n)) => province_name(l10n, key),
            _ => format!("province {row}"),
        }
    }

    /// The name of a row of the country or the province table, by its table and slot.
    fn slot(&self, snapshot: &Snapshot, table: &str, row: u32) -> String {
        match table {
            "country" => self.country(snapshot, row),
            "province" => self.province(row),
            _ => format!("{table} {row}"),
        }
    }

    fn row(&self, snapshot: &Snapshot, row: TaggedRow) -> String {
        let slot = RawRef::from_raw(row.raw).index();
        if row.table == TableTag::of_table::<CountryTable>() {
            self.country(snapshot, slot)
        } else if row.table == TableTag::of_table::<ProvinceTable>() {
            self.province(slot)
        } else {
            format!("table {:#x} row {slot}", row.table.0)
        }
    }

    fn countries(&self, snapshot: &Snapshot) -> Vec<ActorEntry> {
        let Some(countries) = snapshot.table::<CountryTable>() else {
            return Vec::new();
        };
        countries
            .ids()
            .map(|id| {
                let mut name = self.country(snapshot, id.index());
                if countries.get_ai(id) == Some(false) {
                    name.push_str(" (player)");
                }
                ActorEntry {
                    row: id.index(),
                    name,
                }
            })
            .collect()
    }
}

/// The first country a player plays, by slot.
fn player_row(snapshot: &Snapshot) -> Option<u32> {
    let countries = snapshot.table::<CountryTable>()?;
    countries
        .ids()
        .find(|id| countries.get_ai(*id) == Some(false))
        .map(RowId::index)
}

fn knowledge_row<V: FromCellValue + Clone + Default + PartialEq>(
    subject: &str,
    column: &str,
    known: &Known<V>,
    truth: V,
    text: impl Fn(&V) -> String,
) -> KnowledgeRow {
    let value = known.value();
    KnowledgeRow {
        subject: subject.to_owned(),
        column: column.to_owned(),
        known: value.as_ref().map(&text),
        truth: text(&truth),
        age: known.age(),
        source: known.source(),
        differs: value.is_some_and(|value| value != truth),
    }
}

/// What the countries of the sandbox know, for the knowledge panel.
pub struct SandboxKnowledge {
    names: Names,
    link: SharedStrings,
}

impl SandboxKnowledge {
    /// A source that names rows by `content` and asks `link`'s client to paint the map.
    pub fn new(content: Arc<ToolContent>, link: SharedStrings) -> SandboxKnowledge {
        SandboxKnowledge {
            names: Names::new(content),
            link,
        }
    }

    fn rows(
        &self,
        snapshot: &Snapshot,
        view: &PlayerView<'_>,
    ) -> Result<Vec<KnowledgeRow>, String> {
        let names = &self.names;
        let provinces = snapshot
            .table::<ProvinceTable>()
            .ok_or("the world has no province table")?;
        let countries = snapshot
            .table::<CountryTable>()
            .ok_or("the world has no country table")?;
        let failed = |error: parva_sim::TableAccessError| error.to_string();
        let owner = |id: &CountryId| names.country(snapshot, id.index());
        let mut rows = Vec::new();
        for id in provinces.ids() {
            let subject = names.province(id.index());
            let known = view.known(ProvinceTable::OWNER, id).map_err(failed)?;
            let truth = provinces.get_owner(id).unwrap_or(CountryId::NONE);
            rows.push(knowledge_row(
                &subject,
                "province.owner",
                &known,
                truth,
                owner,
            ));
            let known = view.known(ProvinceTable::DEVELOPMENT, id).map_err(failed)?;
            let truth = provinces.get_development(id).unwrap_or_default();
            rows.push(knowledge_row(
                &subject,
                "province.development",
                &known,
                truth,
                Fx::to_string,
            ));
            let known = view
                .known(ProvinceTable::GARRISON_STRENGTH, id)
                .map_err(failed)?;
            let truth = provinces.get_garrison_strength(id).unwrap_or_default();
            rows.push(knowledge_row(
                &subject,
                "province.garrison_strength",
                &known,
                truth,
                Fx::to_string,
            ));
        }
        for id in countries.ids() {
            let subject = names.country(snapshot, id.index());
            let known = view.known(CountryTable::TREASURY, id).map_err(failed)?;
            let truth = countries.get_treasury(id).unwrap_or_default();
            rows.push(knowledge_row(
                &subject,
                "country.treasury",
                &known,
                truth,
                Fx::to_string,
            ));
            let known = view.known(CountryTable::AT_WAR, id).map_err(failed)?;
            let truth = countries.get_at_war(id).unwrap_or_default();
            rows.push(knowledge_row(
                &subject,
                "country.at_war",
                &known,
                truth,
                bool::to_string,
            ));
            let known = view
                .known(CountryTable::ARMY_STRENGTH, id)
                .map_err(failed)?;
            let truth = countries.get_army_strength(id).unwrap_or_default();
            rows.push(knowledge_row(
                &subject,
                "country.army_strength",
                &known,
                truth,
                Fx::to_string,
            ));
        }
        Ok(rows)
    }
}

impl KnowledgeSource for SandboxKnowledge {
    fn observers(&self, snapshot: &Snapshot) -> Vec<ActorEntry> {
        self.names.countries(snapshot)
    }

    fn default_observer(&self, snapshot: &Snapshot) -> Option<u32> {
        player_row(snapshot)
    }

    fn report(&self, snapshot: &Snapshot, observer: u32) -> Result<Vec<KnowledgeRow>, String> {
        with_country_view(snapshot, observer, |view| self.rows(snapshot, view))?
    }

    fn paint(&mut self, request: Option<MapRequest>) {
        self.link.link().map = request;
    }

    fn painted(&self) -> Option<MapRequest> {
        self.link.map_request()
    }
}

/// How a replayed turn reads.
impl Names {
    fn candidate(&self, snapshot: &Snapshot, candidate: &CandidateTrace) -> CandidateView {
        CandidateView {
            name: candidate.name.to_owned(),
            target: candidate
                .target
                .map_or_else(|| "-".to_owned(), |row| self.row(snapshot, row)),
            score: candidate.score.map(|score| score.to_string()),
            verdict: verdict_words(candidate.verdict),
            weight: candidate.weight,
            features: candidate
                .features
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.to_string()))
                .collect(),
            reads: candidate
                .reads
                .iter()
                .map(|read| {
                    let subject = self.slot(snapshot, read.table, read.row);
                    let value = read
                        .value
                        .map_or_else(|| "?".to_owned(), |value| value.to_string());
                    let age = match read.source {
                        Source::Live => "live".to_owned(),
                        Source::Report => format!("report, {} tick(s) old", read.age),
                        Source::Unknown => "unknown".to_owned(),
                    };
                    format!(
                        "{}.{} of {subject} = {value} ({age})",
                        read.table, read.column
                    )
                })
                .collect(),
            condition: candidate.condition.as_ref().map(node_tree),
            tree: candidate.tree.as_ref().map(node_tree),
            orders: candidate
                .orders
                .iter()
                .map(|order| format!("`{}`", order.kind))
                .collect(),
        }
    }

    fn turn(&self, snapshot: &Snapshot, turn: &TurnTrace) -> TurnView {
        let used = turn.used;
        TurnView {
            kind: match turn.kind {
                TurnKind::Strategy => "strategy",
                TurnKind::Operation => "operation",
            }
            .to_owned(),
            budget: format!(
                "{} candidates, {} nodes, {} routes, {} orders",
                used.candidates, used.nodes, used.routes, used.orders
            ),
            truncated: turn.truncated,
            candidates: turn
                .candidates
                .iter()
                .map(|candidate| self.candidate(snapshot, candidate))
                .collect(),
        }
    }
}

/// A decision played again beside the game.
struct DecisionReplay {
    /// The turns the actor took in the system of the decision, with their score trees.
    turns: Vec<TurnTrace>,
    /// What the replay recorded for the decision; `None` when the actor did not decide.
    decision: Option<AiDecision>,
}

/// Plays the ticks from `start` to the one of `record` in a simulation of its own, feeding it the
/// external `commands` that ran in them, and watches the actor of `record`. The running game is
/// not touched.
///
/// # Errors
///
/// The content or the tables of `start` are not those of `db`, the replay fails, or `reply` says
/// that nobody wants it any more.
fn replay_decision(
    db: &ContentDb,
    seed: u64,
    start: &Snapshot,
    commands: &[CommandRecord],
    record: &AiRecord,
    reply: &ReplayReply,
) -> Result<DecisionReplay, String> {
    let mut sim = SandboxGame
        .build_sim(
            db,
            seed,
            SimStart::New {
                scenario: DEFAULT_SCENARIO,
            },
        )
        .map_err(|error| error.to_string())?;
    sim.rewind_to(start.as_world(), &[], &[], &[])
        .map_err(|error| format!("the kept state cannot be played: {error}"))?;
    // A row that fails is something to explain, not to stop at.
    sim.set_strict(false);
    sim.set_causality(Some(REPLAY_LOG));
    let slot = RawRef::from_raw(record.decision.actor).index();
    let tracer = Arc::new(DecisionTracer::new(
        record.decision.table,
        slot,
        Some(record.tick),
    ));
    sim.set_probe(Some(tracer.clone()));
    while sim.tick() <= record.tick {
        if reply.is_cancelled() {
            return Err("the replay was cancelled".to_owned());
        }
        let now = sim.tick();
        let due: Vec<&CommandRecord> = commands
            .iter()
            .filter(|command| command.tick == now)
            .collect();
        sim.submit_replay(&due).map_err(|error| error.to_string())?;
        sim.step().map_err(|error| error.to_string())?;
    }
    let same = |other: &&AiRecord| {
        other.tick == record.tick
            && other.decision.system == record.decision.system
            && other.decision.actor == record.decision.actor
    };
    let decision = sim
        .causality()
        .and_then(|log| log.ai_decisions().find(same))
        .map(|found| found.decision.clone());
    let mut turns = tracer.turns();
    turns.retain(|turn| turn.system == record.decision.system);
    Ok(DecisionReplay { turns, decision })
}

/// What a replay takes to the thread it runs on.
struct ReplayJob {
    content: Arc<ToolContent>,
    db: Arc<ContentDb>,
    start: Snapshot,
    record: AiRecord,
    /// The seed, the external commands since `start` and whether the content was swapped, as the
    /// simulation's thread will send them.
    log: Receiver<(u64, Vec<CommandRecord>, bool)>,
}

impl ReplayJob {
    /// Waits for the command log, replays and words the result. Never on the render thread.
    fn run(self, reply: &ReplayReply) -> Result<Replayed, String> {
        let (seed, commands, swapped) = loop {
            match self.log.recv_timeout(CANCEL_CHECK) {
                Ok(read) => break read,
                Err(RecvTimeoutError::Timeout) if !reply.is_cancelled() => {}
                Err(RecvTimeoutError::Timeout) => {
                    return Err("the replay was cancelled".to_owned());
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err("the session ended before its command log was read".to_owned());
                }
            }
        };
        let (tick, from) = (self.record.tick, self.start.tick());
        if swapped {
            return Err(format!(
                "tick {tick} cannot be replayed: the content was swapped after tick {from}"
            ));
        }
        let replay = replay_decision(&self.db, seed, &self.start, &commands, &self.record, reply)?;
        let names = Names::new(self.content);
        Ok(Replayed {
            tick,
            from,
            matches_record: replay.decision.as_ref() == Some(&self.record.decision),
            turns: replay
                .turns
                .iter()
                .map(|turn| names.turn(&self.start, turn))
                .collect(),
        })
    }
}

/// The AI of the sandbox's countries, for the AI panel.
pub struct SandboxAi {
    names: Names,
    link: SharedStrings,
}

impl SandboxAi {
    /// A source that names rows by `content` and replays from the states `link` keeps.
    pub fn new(content: Arc<ToolContent>, link: SharedStrings) -> SandboxAi {
        SandboxAi {
            names: Names::new(content),
            link,
        }
    }

    /// What replaying `record` needs: the kept state before it, and the command log asked of the
    /// simulation's thread without waiting for it.
    fn job(&self, host: &HostHandle, record: &AiRecord) -> Result<ReplayJob, String> {
        let tick = record.tick;
        let (start, db) = self.link.kept_at(tick).ok_or_else(|| {
            let since = self.link.oldest_kept().map_or_else(
                || "no state is kept yet".to_owned(),
                |oldest| format!("states are kept from tick {oldest}"),
            );
            format!(
                "tick {tick} cannot be replayed: {since}. States are kept while the game runs, \
                 from its start, a load, a content reload or a rewind."
            )
        })?;
        let from = start.tick();
        let log = host
            .inspect_later(move |host| {
                let sim = host.sim();
                let mut swapped = false;
                let commands: Vec<CommandRecord> = sim
                    .command_log()
                    .sourced()
                    .filter(|(command, _)| (from..=tick).contains(&command.tick))
                    .filter_map(|(command, source)| {
                        // A content swap at the tick of the state is part of the state.
                        swapped |= source == CommandSource::Engine && command.tick > from;
                        (source == CommandSource::External).then(|| command.clone())
                    })
                    .collect();
                (sim.config().seed, commands, swapped)
            })
            .map_err(|error| error.to_string())?;
        Ok(ReplayJob {
            content: Arc::clone(&self.names.content),
            db,
            start,
            record: record.clone(),
            log,
        })
    }
}

/// Runs `work` (a [`ReplayJob`]) on a thread of its own and sends what it returns through `reply`;
/// a panic in it arrives as the error. The game waits for nobody: the handle of the thread is for a
/// test, and is `None` when the thread could not be started.
fn spawn_replay(
    reply: ReplayReply,
    work: impl FnOnce(&ReplayReply) -> Result<Replayed, String> + Send + 'static,
) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("parva-replay".to_owned())
        .spawn(move || {
            let result = guarded(|| work(&reply))
                .unwrap_or_else(|panic| Err(format!("the replay panicked: {panic}")));
            reply.send(result);
        })
        // The reply went down with the closure, so the panel says that there is no result.
        .inspect_err(|error| tracing::error!(%error, "the replay thread could not be started"))
        .ok()
}

fn verdict_words(verdict: parva_ai::Verdict) -> String {
    use parva_ai::Verdict;
    match verdict {
        Verdict::Chosen => "chosen".to_owned(),
        Verdict::Ineligible => "ineligible".to_owned(),
        Verdict::NotPositive => "not positive".to_owned(),
        Verdict::BackingOff { until } => format!("backing off until tick {until}"),
        Verdict::Outranked => "outranked".to_owned(),
        Verdict::Declined => "declined".to_owned(),
        Verdict::OverBudget => "over budget".to_owned(),
    }
}

/// The name of the memory key `key`: the actions of the vocabulary, then its notes.
fn memory_key_name(key: u32) -> String {
    let index = usize::try_from(key).unwrap_or(usize::MAX);
    VOCABULARY
        .actions
        .iter()
        .map(|action| action.name)
        .chain(VOCABULARY.notes.iter().copied())
        .nth(index)
        .map_or_else(|| format!("key {key}"), str::to_owned)
}

impl AiSource for SandboxAi {
    fn table(&self) -> &str {
        "country"
    }

    fn actors(&self, snapshot: &Snapshot) -> Vec<ActorEntry> {
        self.names.countries(snapshot)
    }

    fn state(&self, snapshot: &Snapshot, row: u32) -> Result<ActorState, String> {
        let country = CountryId::new(row, 0);
        if !snapshot
            .table::<CountryTable>()
            .is_some_and(|countries| countries.contains(country))
        {
            return Err(format!("row {row} is not a country"));
        }
        let actor = TaggedRow::of(country);
        let goals = snapshot
            .table::<AiGoalTable>()
            .ok_or("the world has no `ai_goal` table")?;
        let memory = snapshot
            .table::<AiMemoryTable>()
            .ok_or("the world has no `ai_memory` table")?;
        let target = |row: Option<TaggedRow>| {
            row.map_or_else(|| "-".to_owned(), |row| self.names.row(snapshot, row))
        };
        Ok(ActorState {
            goals: goals
                .of(actor)
                .into_iter()
                .map(|goal| GoalRow {
                    kind: usize::try_from(goal.kind)
                        .ok()
                        .and_then(|index| VOCABULARY.goals.get(index))
                        .map_or_else(|| format!("kind {}", goal.kind), |k| k.name.to_owned()),
                    target: target(goal.target),
                    priority: goal.priority.to_string(),
                    stage: format!("{:?}", goal.stage).to_lowercase(),
                    adopted_at: goal.adopted_at,
                    expires_at: goal.expires_at,
                })
                .collect(),
            memory: memory
                .of(actor)
                .into_iter()
                .map(|entry| MemoryRow {
                    key: memory_key_name(entry.key),
                    subject: target(entry.subject),
                    value: entry.value.to_string(),
                    updated_at: entry.updated_at,
                    expires_at: entry.expires_at,
                })
                .collect(),
        })
    }

    fn row_name(&self, snapshot: &Snapshot, row: TaggedRow) -> String {
        self.names.row(snapshot, row)
    }

    fn explain(&mut self, host: &HostHandle, record: &AiRecord) -> PendingReplay {
        let (reply, pending) = replay_channel();
        match self.job(host, record) {
            Ok(job) => {
                spawn_replay(reply, |reply| job.run(reply));
            }
            Err(why) => reply.send(Err(why)),
        }
        pending
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{self, Sender};

    use parva_content::{DiskSource, Vfs};

    use super::*;
    use crate::client::content_layers;

    /// How long a test waits for a thread before it calls it stuck. A passing test never does.
    const STUCK: Duration = Duration::from_secs(60);
    const CANCELLED: &str = "the replay was cancelled";

    /// What the simulation's thread sends a replay: the seed, the commands, whether the content
    /// was swapped.
    type Log = (u64, Vec<CommandRecord>, bool);

    /// The replay of a recorded decision of a new game, as [`SandboxAi`] would set it up, with the
    /// sending end of its command log and the log itself.
    fn replay_job() -> (ReplayJob, Sender<Log>, Log) {
        let layers: Vec<PathBuf> = content_layers(&[])
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        let mut vfs = Vfs::new();
        let base = DiskSource::new(&layers[0]).expect("the layer opens");
        vfs.add_layer("base", base).expect("the layer is added");
        let compiler = SandboxGame.content_compiler().expect("the compiler");
        let db = Arc::new(compiler.build(&vfs).expect("valid content").db);
        let start = SimStart::New {
            scenario: DEFAULT_SCENARIO,
        };
        let mut sim = SandboxGame
            .build_sim(&db, 1, start)
            .expect("the simulation");
        sim.set_causality(Some(REPLAY_LOG));
        let start = sim.snapshot();
        sim.run(2).expect("the ticks run");
        let record = sim
            .causality()
            .and_then(|log| log.ai_decisions().next())
            .expect("a recorded decision")
            .clone();
        let (sender, log) = mpsc::channel();
        let job = ReplayJob {
            content: ToolContent::new((*db).clone(), layers),
            db,
            start,
            record,
            log,
        };
        (job, sender, (sim.config().seed, Vec::new(), false))
    }

    /// Runs `job` as the game does, on the worker thread, and also reports what it returned:
    /// nobody else learns that of a replay that was cancelled.
    fn spawn_job(
        job: ReplayJob,
        reply: ReplayReply,
    ) -> (JoinHandle<()>, Receiver<Result<Replayed, String>>) {
        let (report, returned) = mpsc::channel();
        let worker = spawn_replay(reply, move |reply| {
            let result = job.run(reply);
            // A test that gave up is not listening any more.
            let _ = report.send(result.clone());
            result
        })
        .expect("a thread");
        (worker, returned)
    }

    #[test]
    fn a_replay_that_is_still_wanted_comes_back_with_the_recorded_decision() {
        let (job, sender, log) = replay_job();
        sender.send(log).expect("the job listens");
        let (reply, mut pending) = replay_channel();
        let (worker, returned) = spawn_job(job, reply);
        let returned = returned.recv_timeout(STUCK).expect("the worker ends");
        assert!(
            returned
                .as_ref()
                .is_ok_and(|replayed| replayed.matches_record),
            "{returned:?}"
        );
        // The answer is sent after the report: it is there once the thread has ended.
        worker.join().expect("the worker ends");
        assert_eq!(pending.poll(), Some(returned));
    }

    #[test]
    fn a_replay_dropped_while_it_waits_for_the_log_ends() {
        let (job, sender, _log) = replay_job();
        let (reply, pending) = replay_channel();
        let (_, returned) = spawn_job(job, reply);
        drop(pending);
        // The log is never sent and its sender stays: nothing but the cancel ends the wait.
        assert_eq!(returned.recv_timeout(STUCK), Ok(Err(CANCELLED.to_owned())));
        drop(sender);
    }

    #[test]
    fn a_replay_dropped_with_the_log_at_hand_is_not_played() {
        let (job, sender, log) = replay_job();
        sender.send(log).expect("the job listens");
        let (reply, pending) = replay_channel();
        drop(pending);
        let (_, returned) = spawn_job(job, reply);
        assert_eq!(returned.recv_timeout(STUCK), Ok(Err(CANCELLED.to_owned())));
    }

    #[test]
    fn a_panic_in_the_replay_reaches_the_panel_as_its_error() {
        let (reply, mut pending) = replay_channel();
        spawn_replay(reply, |_| panic!("the replay broke"))
            .expect("a thread")
            .join()
            .expect("the panic stays inside the worker");
        assert_eq!(
            pending.poll(),
            Some(Err("the replay panicked: the replay broke".to_owned()))
        );
    }
}
