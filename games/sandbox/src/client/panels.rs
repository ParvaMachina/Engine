//! The panels: the UI definition of the content (`content/ui`), its translations and everything
//! the client tells it on a frame.
//!
//! The layout, the texts and most of the values of the panels are data: screens, styles and
//! bindings written as content, which a mod layer patches like the rest of the game. This module
//! is the code half: it fills the [`ClientSnapshot`] the definition reads, registers the actions
//! and widget kinds the definition names, and adds what a definition cannot express (the nested
//! explanation tooltips and the pressed look of the chosen map mode).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use parva_app::{UiContentCompiler, UiContentError, UiLayer, UiPipeline};
use parva_content::{ContentDb, Severity};
use parva_det::Fx;
use parva_host::{HostView, Published};
use parva_l10n::{Arg, Localization};
use parva_map::{BakedMap, ProvinceId};
use parva_rules::Breakdown;
use parva_rules::event::EventRuntime;
use parva_sim::{PendingChoiceTable, RowId, Snapshot};
use parva_ui::style::pal;
use parva_ui::taffy::NodeId;
use parva_ui::{
    ActionId, DefEvent, EventOptionView, EventView, Scope, TableId, TooltipContent, TooltipLabels,
    Ui,
};

use super::commands::{Status, TaxGate, failure_status, why_not_title};
use super::explain::breakdown_tooltip;
use super::map_modes::{DEBUG_COLUMNS, ModeKind};
use super::notices::{NoticeLog, Problem};
use super::sources::{SpeedRow, digest};
use super::strings::{
    self, EventText, builtin_layer, country_name, date_text, event_text, province_name,
    signed_percent, text,
};
use super::view::{ClientResolver, ClientSnapshot, ClientSources, rule_schema, shown_precision};
use super::widgets::speed_bar;
use crate::sim::commands::issuer_of;
use crate::sim::systems::tax_efficiency;
use crate::sim::tables::{CountryId, CountryTable, ProvinceId as ProvinceRow, ProvinceTable};

/// A button that selects a map mode; its argument `mode` says which.
pub const ACTION_MAP_MODE: ActionId = ActionId(1);
/// A tax button; its argument `up` is `1` to raise the rate, `0` to lower it.
pub const ACTION_SET_TAX: ActionId = ActionId(2);
/// Play the country that owns the selected province.
pub const ACTION_PLAY_AS: ActionId = ActionId(3);
/// Save the game.
pub const ACTION_SAVE: ActionId = ActionId(4);
/// Load the saved game.
pub const ACTION_LOAD: ActionId = ActionId(5);
/// Show the next language.
pub const ACTION_LANGUAGE: ActionId = ActionId(6);

const ACTIONS: [(&str, ActionId); 6] = [
    ("map_mode", ACTION_MAP_MODE),
    ("set_tax", ACTION_SET_TAX),
    ("play_as", ACTION_PLAY_AS),
    ("save", ACTION_SAVE),
    ("load", ACTION_LOAD),
    ("switch_language", ACTION_LANGUAGE),
];

const MODE_BUTTONS: [(&str, ModeKind); 3] = [
    ("mode_political", ModeKind::Political),
    ("mode_development", ModeKind::Development),
    ("mode_debug", ModeKind::Debug),
];

/// The tax efficiency of the owner and where it comes from.
#[derive(Clone, Debug, PartialEq)]
pub struct Efficiency {
    /// The itemised value.
    pub breakdown: Breakdown,
    /// Its tooltip, formatted again only when the breakdown or the language changed.
    pub tooltip: Arc<TooltipContent>,
}

/// The owner of the selected province: what the panel shows of it, and what the player's country
/// may do with it, and why not.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnerDetails {
    /// The country.
    pub id: CountryId,
    /// Its name.
    pub name: String,
    /// Whether it is the country the player plays.
    pub is_player: bool,
    /// Gold in the treasury, as precisely as it is shown.
    pub treasury: Fx,
    /// Tax rate in per cent, as precisely as it is shown.
    pub tax_percent: Fx,
    /// Stability, as precisely as it is shown.
    pub stability: Fx,
    /// Whether it is at war.
    pub at_war: bool,
    /// The command one step down.
    pub down: TaxGate,
    /// The command one step up.
    pub up: TaxGate,
    /// The tax efficiency and its explanation.
    pub efficiency: Option<Efficiency>,
}

/// Everything the province panel shows of the selected province. Two equal values look the same,
/// so the panel changes exactly when this does.
#[derive(Clone, Debug, PartialEq)]
pub struct ProvinceDetails {
    /// The language and content the texts are in (a digest).
    pub labels: u64,
    /// Its row.
    pub row: u32,
    /// Its kind, as the column holds it.
    pub kind: u8,
    /// Its development, as precisely as it is shown.
    pub development: Fx,
    /// Its population in thousands, as precisely as it is shown.
    pub population: Fx,
    /// Its name.
    pub title: String,
    /// Who is besieging it, or empty.
    pub besieger: String,
    /// Its owner, if it has one.
    pub owner: Option<OwnerDetails>,
}

/// What the province query reads.
pub struct ProvinceQuery<'a> {
    /// The messages.
    pub l10n: &'a Localization,
    /// The content (the names of the modifiers).
    pub db: &'a ContentDb,
    /// The host, for the pre-validation of the tax commands.
    pub host: &'a HostView,
    /// The map.
    pub map: &'a BakedMap,
    /// The world.
    pub snapshot: &'a Snapshot,
    /// The province selected on the map.
    pub selected: Option<ProvinceId>,
    /// The country the player plays.
    pub player: Option<CountryId>,
    /// What the last query answered: its tooltip is reused when it still holds.
    pub previous: Option<&'a ProvinceDetails>,
}

/// The digest of the language and the content the texts of the panels are in.
fn labels_of(l10n: &Localization, db: &ContentDb) -> u64 {
    digest(&(l10n.version(), db.fingerprint()))
}

/// The selected province, its owner, the owner's tax commands as the rules would take them now
/// and the explanation of the tax efficiency.
pub fn province_details(query: &ProvinceQuery<'_>) -> Option<ProvinceDetails> {
    let id = query.selected?;
    let row = query.map.graph().index_of(id)?;
    let info = query.map.graph().provinces().get(row)?;
    let row = u32::try_from(row).ok()?;
    let provinces = query.snapshot.table::<ProvinceTable>()?;
    let countries = query.snapshot.table::<CountryTable>()?;
    let province = provinces.get(ProvinceRow::new(row, 0))?;
    let labels = labels_of(query.l10n, query.db);
    let owner = (!province.owner.is_none())
        .then(|| countries.get(province.owner))
        .flatten()
        .map(|country| {
            let id = province.owner;
            let gate = |up: bool| match query.player {
                Some(player) => TaxGate::check(query.host, player, id, country.tax_rate, up),
                None => TaxGate {
                    target: country.tax_rate,
                    allowed: false,
                    why_not: None,
                },
            };
            let known = query
                .previous
                .filter(|previous| previous.labels == labels)
                .and_then(|previous| previous.owner.as_ref())
                .filter(|owner| owner.id == id)
                .and_then(|owner| owner.efficiency.as_ref());
            let efficiency = tax_efficiency(query.snapshot, id).map(|breakdown| {
                let tooltip = match known {
                    Some(known) if known.breakdown == breakdown => Arc::clone(&known.tooltip),
                    _ => Arc::new(breakdown_tooltip(query.l10n, query.db, &breakdown)),
                };
                Efficiency { breakdown, tooltip }
            });
            OwnerDetails {
                id,
                name: country_name(query.l10n, query.db, country.tag),
                is_player: query.player == Some(id),
                treasury: shown_precision(country.treasury),
                tax_percent: shown_precision(country.tax_rate * Fx::from_int(100)),
                stability: shown_precision(country.stability),
                at_war: country.at_war,
                down: gate(false),
                up: gate(true),
                efficiency,
            }
        });
    let besieger = (!province.besieger.is_none())
        .then(|| countries.get_tag(province.besieger))
        .flatten()
        .map_or_else(String::new, |tag| country_name(query.l10n, query.db, tag));
    Some(ProvinceDetails {
        labels,
        row,
        kind: province.kind,
        development: shown_precision(province.development),
        population: shown_precision(province.population),
        title: province_name(query.l10n, &info.key),
        besieger,
        owner,
    })
}

/// The first error of `error`, with its place, and how many more problems there are.
fn first_ui_problem(error: &UiContentError) -> (String, usize) {
    let UiContentError::Diagnostics(diagnostics) = error else {
        return (error.to_string(), 0);
    };
    let first = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.severity == Severity::Error)
        .or_else(|| diagnostics.first())
        .map_or_else(
            || error.to_string(),
            |diagnostic| {
                if diagnostic.line > 0 {
                    format!(
                        "{}:{}:{}: {}",
                        diagnostic.file, diagnostic.line, diagnostic.column, diagnostic.message
                    )
                } else {
                    diagnostic.message.clone()
                }
            },
        );
    (first, diagnostics.len().saturating_sub(1))
}

/// What the client tells the panels on one frame.
pub struct Frame<'a> {
    /// The content.
    pub db: &'a ContentDb,
    /// The host.
    pub host: &'a HostView,
    /// The map.
    pub map: &'a BakedMap,
    /// The newest published world.
    pub published: Arc<Published>,
    /// The country the player plays.
    pub player: Option<CountryId>,
    /// The selected province.
    pub selected: Option<ProvinceId>,
    /// The map mode.
    pub mode: ModeKind,
    /// The column the debug mode shows.
    pub debug_column: usize,
    /// The speed control.
    pub speed: SpeedRow,
    /// The status line.
    pub status: Option<&'a Status>,
    /// The notifications.
    pub notices: &'a NoticeLog,
    /// The choices the player already answered that the simulation has not taken yet.
    pub answered: &'a BTreeMap<u64, u64>,
    /// Whether the client holds the game paused until the waiting choices are answered.
    pub held: bool,
    /// Whether the window is too narrow for the whole country table.
    pub narrow: bool,
}

/// What a look for development changes of the panels' files found.
#[derive(Debug, Default)]
pub struct UiPoll {
    /// What did not reload, and why.
    pub failures: Vec<(Problem, Status)>,
    /// What reloaded.
    pub reloaded: Vec<Problem>,
}

/// The definition, the messages and what they read.
pub struct Panels {
    pipeline: UiPipeline<ClientSnapshot>,
    l10n: Localization,
    locale: usize,
    snapshot: Option<ClientSnapshot>,
    scope: Scope,
    texts: BTreeMap<&'static str, String>,
    revision: u64,
    details: Option<ProvinceDetails>,
    details_key: Option<u64>,
    /// Why the tax buttons are refused (down, up), built when the details change.
    refusals: [Option<TooltipContent>; 2],
    rebuilds: u64,
    notices_key: Option<(u64, u64)>,
    labels_language: Option<u64>,
}

impl Panels {
    /// The panels in the language at `locale` of [`strings::LOCALES`]; `layers` are the content
    /// layers (whose translations name their definitions) and the UI layers of a run, base
    /// first: the `ui/` and `l10n/` of each are layered over the built-in ones.
    ///
    /// # Errors
    ///
    /// Fails when a directory cannot be opened or the rule schema is wrong.
    pub fn new(locale: usize, layers: &[PathBuf]) -> Result<Panels, String> {
        let compiler = UiContentCompiler::new(rule_schema()?).map_err(|error| error.to_string())?;
        let mut definitions = vec![
            UiLayer::from_dir("sandbox", builtin_layer().join("ui"))
                .map_err(|error| error.to_string())?,
        ];
        for (index, dir) in layers.iter().enumerate() {
            let ui = dir.join("ui");
            if ui.is_dir() {
                definitions.push(
                    UiLayer::from_dir(format!("mod-{index}"), ui)
                        .map_err(|error| error.to_string())?,
                );
            }
        }
        let pipeline = UiPipeline::new(compiler, definitions)
            .with_translations(strings::translation_layers(layers)?)
            .with_sources(Arc::new(ClientSources));
        let mut panels = Panels {
            pipeline,
            l10n: strings::localization(locale)?,
            locale,
            snapshot: None,
            scope: Scope::new(),
            texts: BTreeMap::new(),
            revision: 0,
            details: None,
            details_key: None,
            refusals: [None, None],
            rebuilds: 0,
            notices_key: None,
            labels_language: None,
        };
        panels
            .pipeline
            .reload_l10n(&mut panels.l10n)
            .map_err(|issues| {
                issues
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
        Ok(panels)
    }

    /// The messages.
    pub fn l10n(&self) -> &Localization {
        &self.l10n
    }

    /// The message keys the built definition shows that the language in use lacks.
    pub fn missing_text_keys(&self) -> Vec<String> {
        self.pipeline
            .missing_text_keys(&self.l10n)
            .iter()
            .map(|missing| format!("{missing:?}"))
            .collect()
    }

    /// The pipeline (watching and reloading in development).
    pub fn pipeline(&mut self) -> &mut UiPipeline<ClientSnapshot> {
        &mut self.pipeline
    }

    /// Applies the development changes of the definition and the translations on disk and says
    /// what failed, if something did.
    pub fn poll_dev(&mut self, ui: &mut Ui) -> UiPoll {
        let reload = self.pipeline.poll_dev(ui, &mut self.l10n);
        let mut poll = UiPoll::default();
        match reload.ui {
            Some(Ok(_)) => poll.reloaded.push(Problem::Interface),
            Some(Err(error)) => {
                tracing::warn!("the UI definition was not reloaded: {error}");
                let (first, more) = first_ui_problem(&error);
                let status = failure_status("notice-ui-failed", first, more);
                poll.failures.push((Problem::Interface, status));
            }
            None => {}
        }
        match reload.l10n {
            Some(Ok(_)) => poll.reloaded.push(Problem::Translations),
            Some(Err(issues)) => {
                for issue in &issues {
                    tracing::warn!("the translations were not reloaded: {issue}");
                }
                let first = issues.first().map(ToString::to_string).unwrap_or_default();
                let more = issues.len().saturating_sub(1);
                let status = failure_status("notice-l10n-failed", first, more);
                poll.failures.push((Problem::Translations, status));
            }
            None => {}
        }
        poll
    }

    /// The index of the language in use in [`strings::LOCALES`].
    pub fn locale(&self) -> usize {
        self.locale
    }

    /// Shows the next language.
    pub fn switch_language(&mut self) {
        self.locale = (self.locale + 1) % strings::LOCALES.len();
        strings::request_locale(&mut self.l10n, self.locale);
    }

    /// The column numbering the definition's bindings read with.
    fn client_snapshot(&self, published: Arc<Published>) -> ClientSnapshot {
        ClientSnapshot::new(published, self.pipeline.compiler().columns())
    }

    /// Registers what the definition names and builds it into `ui` (a fresh one after a change
    /// of the display scale).
    ///
    /// # Errors
    ///
    /// The diagnostics of a definition that does not build.
    pub fn build(&mut self, ui: &mut Ui) -> Result<(), String> {
        ui.register_widget("speed_bar", speed_bar);
        for (name, action) in ACTIONS {
            ui.register_action(name, action);
        }
        self.pipeline
            .reload_ui(ui)
            .map_err(|error| error.to_string())?;
        for missing in self.pipeline.missing_text_keys(&self.l10n) {
            tracing::warn!(?missing, "a text of the UI definition has no message");
        }
        self.labels_language = None;
        Ok(())
    }

    fn set_text(&mut self, name: &'static str, value: String) -> bool {
        if self.texts.get(name) == Some(&value) {
            return false;
        }
        self.texts.insert(name, value);
        true
    }

    fn details_key(&self, snapshot: &ClientSnapshot, frame: &Frame<'_>) -> u64 {
        let province = ["owner", "kind", "development", "population", "besieger"]
            .map(|column| snapshot.world_column("province", column));
        let country = ["treasury", "tax_rate", "stability", "at_war", "ai"]
            .map(|column| snapshot.world_column("country", column));
        digest(&(
            frame.selected,
            frame.player,
            self.l10n.version(),
            frame.db.fingerprint(),
            province,
            country,
        ))
    }

    fn events(&self, frame: &Frame<'_>) -> Vec<EventView> {
        let snapshot = &frame.published.snapshot;
        let (Some(player), Some(runtime), Some(pending)) = (
            frame.player,
            snapshot.resource::<EventRuntime>(),
            snapshot.table::<PendingChoiceTable>(),
        ) else {
            return Vec::new();
        };
        let l10n = &self.l10n;
        let country = snapshot
            .table::<CountryTable>()
            .and_then(|countries| countries.get_tag(player))
            .map_or_else(String::new, |tag| country_name(l10n, frame.db, tag));
        let issuer = issuer_of(player).0;
        pending
            .ids()
            .filter_map(|id| pending.get(id).map(|choice| (id, choice)))
            .filter(|(_, choice)| choice.owner == issuer)
            // An answered choice leaves the window at once, before the simulation takes it.
            .filter(|(id, _)| !frame.answered.contains_key(&id.to_raw()))
            .filter_map(|(id, choice)| {
                let def = runtime.set().get(choice.def)?;
                let instance = id.to_raw();
                let args = [("country", Arg::Text(country.clone()))];
                let options: Vec<EventOptionView> = def
                    .options()
                    .iter()
                    .enumerate()
                    .map(|(index, option)| EventOptionView {
                        text: event_text(
                            l10n,
                            frame.db,
                            def.id(),
                            EventText::Option(option.id()),
                            &args,
                        ),
                        enabled: choice.options & (1 << index.min(63)) != 0,
                        tooltip: None,
                    })
                    .collect();
                let fallback = usize::try_from(choice.default_option)
                    .ok()
                    .and_then(|index| options.get(index))
                    .map_or_else(String::new, |option| option.text.clone());
                let mut footer = l10n.format(
                    "event-deadline",
                    &[
                        ("date", Arg::Text(date_text(l10n, choice.deadline))),
                        ("option", Arg::Text(fallback)),
                    ],
                );
                if frame.held {
                    footer = format!("{}\n{footer}", text(l10n, "event-held"));
                }
                Some(EventView {
                    instance,
                    title: event_text(l10n, frame.db, def.id(), EventText::Title, &args),
                    body: format!(
                        "{}\n{footer}",
                        event_text(l10n, frame.db, def.id(), EventText::Body, &args)
                    ),
                    options,
                })
            })
            .collect()
    }

    /// Asks for the selected province again when a column it may depend on changed. The columns
    /// are those of every country and province, so most answers are the one already shown;
    /// only a different one counts and is shown.
    fn read_details(&mut self, snapshot: &ClientSnapshot, frame: &Frame<'_>) {
        let key = self.details_key(snapshot, frame);
        if self.details_key == Some(key) {
            return;
        }
        self.details_key = Some(key);
        let world = &frame.published.snapshot;
        let details = province_details(&ProvinceQuery {
            l10n: &self.l10n,
            db: frame.db,
            host: frame.host,
            map: frame.map,
            snapshot: world,
            selected: frame.selected,
            player: frame.player,
            previous: self.details.as_ref(),
        });
        if details == self.details {
            return;
        }
        self.rebuilds += 1;
        let owner = details.as_ref().and_then(|details| details.owner.as_ref());
        let why_not = |gate: Option<&TaxGate>| {
            gate.and_then(|gate| gate.why_not.as_ref()).map(|why| {
                why.to_tooltip(
                    &why_not_title(&self.l10n),
                    &super::commands::DenialText {
                        l10n: &self.l10n,
                        db: frame.db,
                        snapshot: world,
                    },
                )
            })
        };
        self.refusals = [
            why_not(owner.map(|owner| &owner.down)),
            why_not(owner.map(|owner| &owner.up)),
        ];
        self.details = details;
    }

    /// Brings the panels up to date with `frame` and returns what the player did with them.
    pub fn update(&mut self, ui: &mut Ui, frame: &Frame<'_>) -> Vec<DefEvent> {
        if self.pipeline.resolver().is_none() {
            return Vec::new();
        }
        let mut snapshot = match self.snapshot.take() {
            Some(mut snapshot) => {
                snapshot.publish(Arc::clone(&frame.published));
                snapshot
            }
            None => self.client_snapshot(Arc::clone(&frame.published)),
        };

        self.read_details(&snapshot, frame);

        let l10n_version = self.l10n.version();
        let content = frame.db.fingerprint();
        let world = &frame.published.snapshot;
        let countries = digest(&(
            ["treasury", "tax_rate", "stability", "at_war"]
                .map(|column| snapshot.world_column("country", column)),
            snapshot.world_column("province", "owner"),
        ));
        snapshot.countries.refresh(
            world,
            &self.l10n,
            frame.db,
            labels_of(&self.l10n, frame.db),
            countries,
        );
        snapshot.events.set(self.events(frame));
        let notices_key = (frame.notices.version(), digest(&(l10n_version, content)));
        if self.notices_key != Some(notices_key) || snapshot.notices.notices().is_empty() {
            self.notices_key = Some(notices_key);
            snapshot
                .notices
                .set(frame.notices.views(&self.l10n, frame.db, world));
        }
        snapshot.speed = frame.speed;

        let player = frame
            .player
            .and_then(|id| world.table::<CountryTable>()?.get_tag(id))
            .map_or_else(
                || text(&self.l10n, "nobody"),
                |tag| country_name(&self.l10n, frame.db, tag),
            );
        let status = frame.status.map_or_else(String::new, |status| {
            status.render(&self.l10n, frame.db, world)
        });
        let column = DEBUG_COLUMNS[frame.debug_column % DEBUG_COLUMNS.len()];
        let details = self.details.as_ref();
        let owner = details.and_then(|details| details.owner.as_ref());
        let efficiency = owner
            .and_then(|owner| owner.efficiency.as_ref())
            .map_or_else(String::new, |efficiency| {
                signed_percent(&self.l10n, efficiency.breakdown.total)
            });
        let texts = [
            ("date_text", date_text(&self.l10n, frame.published.tick)),
            ("hash_text", format!("{:#018x}", frame.published.hash)),
            ("player_name", player),
            ("status_text", status),
            (
                "debug_column",
                text(&self.l10n, &format!("column-{column}")),
            ),
            (
                "province_title",
                details.map_or_else(String::new, |details| details.title.clone()),
            ),
            (
                "owner_name",
                owner.map_or_else(|| text(&self.l10n, "nobody"), |owner| owner.name.clone()),
            ),
            (
                "besieger_name",
                details.map_or_else(String::new, |details| details.besieger.clone()),
            ),
            ("efficiency_text", efficiency),
        ];
        let selected_row = details.map(|details| details.row);
        let owner_row = owner.map(|owner| owner.id.index());
        let is_player = owner.is_some_and(|owner| owner.is_player);
        let can_tax_down = owner.is_some_and(|owner| owner.down.allowed);
        let can_tax_up = owner.is_some_and(|owner| owner.up.allowed);
        let mut changed = false;
        for (name, value) in texts {
            changed |= self.set_text(name, value);
        }
        if changed {
            self.revision += 1;
        }
        let state = &mut snapshot.state;
        state.set_fx(
            "text_revision",
            Fx::from_int(i64::try_from(self.revision).unwrap_or(0)),
        );
        state.set_fx(
            "tick",
            Fx::from_int(i64::try_from(frame.published.tick).unwrap_or(0)),
        );
        state.set_flag("has_selection", selected_row.is_some());
        state.set_flag("has_owner", owner_row.is_some());
        state.set_flag("is_player", is_player);
        state.set_flag("can_tax_down", can_tax_down);
        state.set_flag("can_tax_up", can_tax_up);
        state.set_flag("narrow", frame.narrow);

        match selected_row {
            Some(row) => {
                self.scope.set("province", row);
            }
            None => {
                self.scope.clear("province");
            }
        }
        match owner_row {
            Some(row) => {
                self.scope.set("country", row);
            }
            None => {
                self.scope.clear("country");
            }
        }

        let events = match self.pipeline.resolver() {
            Some(inner) => {
                let resolver = ClientResolver {
                    inner,
                    texts: &self.texts,
                };
                ui.update_definition(&parva_ui::UiContext {
                    snapshot: &snapshot,
                    resolver: &resolver,
                    l10n: &self.l10n,
                    scope: &self.scope,
                });
                ui.drain_def_events()
            }
            None => Vec::new(),
        };
        self.snapshot = Some(snapshot);
        self.decorate(ui, frame.mode);
        events
    }

    /// What a definition cannot express: the pressed look of the chosen map mode, the
    /// explanation of a refused tax button and the nested one of the tax efficiency.
    fn decorate(&mut self, ui: &mut Ui, mode: ModeKind) {
        for (id, button) in MODE_BUTTONS {
            if let Some(node) = ui.node_by_id(id) {
                show_chosen(ui, node, button == mode);
            }
        }
        let efficiency = self
            .details
            .as_ref()
            .and_then(|details| details.owner.as_ref())
            .and_then(|owner| owner.efficiency.as_ref())
            .map(|efficiency| &*efficiency.tooltip);
        let tooltips = [
            ("tax_down", self.refusals[0].as_ref()),
            ("tax_up", self.refusals[1].as_ref()),
            ("efficiency", efficiency),
        ];
        for (id, tooltip) in tooltips {
            if let Some(node) = ui.node_by_id(id) {
                set_tooltip(ui, node, tooltip);
            }
        }
        if self.labels_language != Some(self.l10n.version()) {
            self.labels_language = Some(self.l10n.version());
            ui.set_tooltip_labels(TooltipLabels {
                unlocked: text(&self.l10n, "tooltip-unlocked"),
                locked: text(&self.l10n, "tooltip-locked"),
            });
        }
    }

    /// The details of the selected province as of the last update.
    pub fn details(&self) -> Option<&ProvinceDetails> {
        self.details.as_ref()
    }

    /// How often what the province panel shows changed: another selection, another language or a
    /// value of the province or its owner that reads differently.
    pub fn rebuilds(&self) -> u64 {
        self.rebuilds
    }

    /// The row of the country table of the capital to show for a row of it.
    pub fn capital_of_row(&self, row: usize) -> Option<u32> {
        self.snapshot
            .as_ref()?
            .countries
            .row(row)
            .map(|country| country.capital)
    }

    /// The events the event window holds.
    pub fn pending_events(&self) -> &[EventView] {
        self.snapshot
            .as_ref()
            .map_or(&[], |snapshot| snapshot.events.events())
    }

    /// The notifications shown, oldest first.
    pub fn notifications(&self) -> Vec<String> {
        self.snapshot.as_ref().map_or_else(Vec::new, |snapshot| {
            snapshot
                .notices
                .notices()
                .iter()
                .map(|notice| notice.text.clone())
                .collect()
        })
    }
}

/// The id of the country table's widget, when the definition has one.
pub fn country_table(ui: &Ui) -> Option<TableId> {
    let node = ui.node_by_id("countries")?;
    ui.table_ids()
        .find(|id| ui.table(*id).is_some_and(|table| table.node() == node))
}

/// The visible node below the definition node `id` whose text is exactly `text`.
pub fn find_text(ui: &Ui, id: &str, text: &str) -> Option<NodeId> {
    fn walk(ui: &Ui, node: NodeId, text: &str) -> Option<NodeId> {
        let rect = ui.rect(node);
        if rect.w <= 0.0 || rect.h <= 0.0 {
            return None;
        }
        if ui.tree().text(node) == Some(text) {
            return Some(node);
        }
        (0..ui.tree().child_count(node))
            .filter_map(|index| ui.tree().child_at(node, index))
            .find_map(|child| walk(ui, child, text))
    }
    walk(ui, ui.node_by_id(id)?, text)
}

/// The visible texts of the definition node `id` and everything below it, in order.
pub fn texts_under(ui: &Ui, id: &str) -> String {
    fn walk(ui: &Ui, node: NodeId, out: &mut Vec<String>) {
        let rect = ui.rect(node);
        if rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        if let Some(text) = ui.tree().text(node) {
            out.push(text.to_owned());
        }
        for index in 0..ui.tree().child_count(node) {
            if let Some(child) = ui.tree().child_at(node, index) {
                walk(ui, child, out);
            }
        }
    }
    let mut out = Vec::new();
    if let Some(node) = ui.node_by_id(id) {
        walk(ui, node, &mut out);
    }
    out.join("\n")
}

fn set_tooltip(ui: &mut Ui, node: NodeId, tooltip: Option<&TooltipContent>) {
    let current = ui
        .tree()
        .data(node)
        .and_then(|data| data.interact.tooltip.as_deref());
    if current == tooltip {
        return;
    }
    let tooltip = tooltip.map(|content| Arc::new(content.clone()));
    ui.tree_mut().modify(node, |data| {
        data.interact.hoverable |= tooltip.is_some();
        data.interact.tooltip = tooltip;
    });
}

/// Paints a button as the chosen one of its group, as the engine paints a selected button.
fn show_chosen(ui: &mut Ui, node: NodeId, chosen: bool) {
    let (bg, hover, pressed, label) = if chosen {
        (pal::ACCENT, pal::ACCENT, pal::ACCENT, pal::BG)
    } else {
        (pal::HEADER, pal::HOVER, pal::BORDER, pal::TEXT)
    };
    if ui
        .tree()
        .data(node)
        .is_some_and(|data| data.visual.bg != Some(bg))
    {
        ui.tree_mut().modify(node, |data| {
            data.visual.bg = Some(bg);
            data.visual.hover_bg = Some(hover);
            data.visual.pressed_bg = Some(pressed);
        });
    }
    if let Some(text) = ui.tree().child_at(node, 0) {
        ui.tree_mut().set_text_color(text, label);
    }
}
