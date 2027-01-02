//! `explain --why` and `explain --postings`: a game with a derivation hook and a
//! ledger, driven through the command line in-process.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use parva_cli::{
    BoxError, ContentLayer, Game, Io, OutputCommand, SimStart, exit, output_schema, run_game,
};
use parva_content::{ContentCompiler, ContentDb, DiskSource, KindRegistry, Vfs};
use parva_rules::{ExplainKind, ExplainNode, Schema, Value as RuleValue};
use parva_save::{
    Replay, ReplayStart, SaveIdentity, SaveOptions, TableRegistry, write_replay_file,
};
use parva_sim::ledger::{self, post, post_batch};
use parva_sim::{
    Access, ApplyCtx, Batch, ByteReader, CanonWriter, Command, ContentSwap, DecodeError, Denial,
    Fx, Issuer, Ledger, LedgerExternalTable, LedgerLineTable, Party, Reason, Resource, Schedule,
    Sim, SimBuilder, Snapshot, SystemError, SystemSpec, Table, UniformCalendar, Unit, World,
};
use serde_json::Value;

use common::{RegionDef, TestGame, fixtures};

const TAX: Reason = Reason::new("tax");
const UPKEEP: Reason = Reason::new("upkeep");
const GRANT: Reason = Reason::new("grant");
const TIP: Reason = Reason::new("tip");
const WINDFALL: Reason = Reason::new("windfall");
/// Entries of one tick, more than `--postings` lists for a month.
const FLOOD: i64 = 10_003;
/// More than `--postings` lists as the other sides of one entry.
const FARMS: u32 = 20;
/// Days in a month of the test calendar.
const MONTH: u64 = 4;
/// Three whole months and two days of the fourth.
const TICKS: u64 = 14;

#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Static)]
struct Country {
    #[balance(unit = "coin", overdraft, lines)]
    treasury: Fx,
}

#[derive(Table)]
#[table(name = "farm", id = FarmId, kind = Static)]
struct Farm {
    #[balance(unit = "coin", lines)]
    cash: Fx,
}

#[derive(Table)]
#[table(name = "market", id = MarketId, kind = Static)]
struct Market {
    demand: Fx,
    supply: Fx,
    price: Fx,
    open: bool,
}

/// The part of every price that comes from the content.
struct BasePrice {
    amount: Fx,
    content: [u8; 32],
}

impl Resource for BasePrice {
    const NAME: &'static str = "books.base_price";

    fn fingerprint(&self) -> [u8; 32] {
        self.content
    }
}

impl BasePrice {
    /// The sum of the incomes of the content: 10 for `content`, 11 for
    /// `content_alt`.
    fn of(content: &ContentDb) -> BasePrice {
        let amount = content
            .kind("region")
            .map(|kind| {
                kind.iter()
                    .filter_map(|definition| definition.parse::<RegionDef>().ok())
                    .map(|def| def.income)
                    .sum()
            })
            .unwrap_or(0);
        BasePrice {
            amount: Fx::from_int(amount),
            content: *content.fingerprint().as_bytes(),
        }
    }
}

/// Every day: each farm pays 1 of tax in one batch, the country pays 5 of upkeep
/// to the outside world and grants 2 to the first farm, and the prices are set.
fn books(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    let country = CountryTable::treasury_cell(CountryId::new(0, 0));
    let farm = |slot| FarmTable::cash_cell(FarmId::new(slot, 0));
    let mut taxes = Batch::new();
    for slot in 0..FARMS {
        taxes.take(farm(slot), Fx::from_int(1), TAX);
    }
    taxes.give(country, Fx::from_int(i64::from(FARMS)), TAX);
    post_batch(ctx, &taxes)?;
    post(
        ctx,
        Party::Cell(country),
        Party::External,
        Fx::from_int(5),
        UPKEEP,
    )?;
    post(
        ctx,
        Party::Cell(country),
        Party::Cell(farm(0)),
        Fx::from_int(2),
        GRANT,
    )?;

    let base = ctx.resource::<BasePrice>()?.amount;
    let day = Fx::from_int(i64::try_from(ctx.tick()).unwrap_or(0));
    let markets = ctx.table_mut::<MarketTable>()?;
    let ids: Vec<MarketId> = markets.ids().collect();
    for id in ids {
        let demand = day + Fx::from_int(10);
        let supply = Fx::from_int(i64::from(id.index()) + 4);
        markets.set_demand(id, demand);
        markets.set_supply(id, supply);
        markets.set_price(id, base + demand - supply);
    }
    Ok(())
}

/// In tick `1`: the country gets [`FLOOD`] coins from outside, one a leg.
fn flood(ctx: &mut ApplyCtx<'_>) -> Result<(), SystemError> {
    if ctx.tick() != 1 {
        return Ok(());
    }
    let country = CountryTable::treasury_cell(CountryId::new(0, 0));
    let mut batch = Batch::new();
    batch.take_external(Unit::named("coin"), Fx::from_int(FLOOD), WINDFALL);
    for _ in 0..FLOOD {
        batch.give(country, Fx::from_int(1), WINDFALL);
    }
    post_batch(ctx, &batch)?;
    Ok(())
}

/// A command that pays a farm from outside.
struct Tip {
    farm: u32,
}

impl Command for Tip {
    const KIND: &'static str = "books.tip";

    fn encode(&self, out: &mut CanonWriter<Vec<u8>>) {
        out.write_u32(self.farm);
    }

    fn decode(input: &mut ByteReader<'_>) -> Result<Self, DecodeError> {
        Ok(Tip {
            farm: input.read_u32()?,
        })
    }

    fn validate(&self, _view: &Snapshot, _issuer: Issuer) -> Result<(), Denial> {
        Ok(())
    }

    fn apply(&self, ctx: &mut ApplyCtx<'_>) -> Result<(), Denial> {
        let farm = FarmTable::cash_cell(FarmId::new(self.farm, 0));
        post(
            ctx,
            Party::External,
            Party::Cell(farm),
            Fx::from_int(3),
            TIP,
        )
        .map_err(|_| Denial::new("tip.refused"))
    }
}

fn ledger_of_books() -> Ledger {
    Ledger::new().table::<CountryTable>().table::<FarmTable>()
}

fn world() -> Result<World, BoxError> {
    let mut countries = CountryTable::new();
    // Only the first country takes part in the books: nothing moves the balance
    // of the second.
    for _ in 0..2 {
        countries
            .insert(Country { treasury: Fx::ZERO })
            .ok_or("the country table is full")?;
    }
    let mut farms = FarmTable::new();
    for _ in 0..FARMS {
        farms
            .insert(Farm {
                cash: Fx::from_int(1_000),
            })
            .ok_or("the farm table is full")?;
    }
    let mut markets = MarketTable::new();
    for _ in 0..2 {
        markets
            .insert(Market {
                demand: Fx::ZERO,
                supply: Fx::ZERO,
                price: Fx::ZERO,
                open: true,
            })
            .ok_or("the market table is full")?;
    }
    let mut world = World::new();
    world.insert(countries)?;
    world.insert(farms)?;
    world.insert(markets)?;
    ledger::add_tables(&mut world)?;
    ledger_of_books().open(&mut world)?;
    Ok(world)
}

#[derive(Default)]
struct Books {
    /// The saves carry the ids of the content, so they can follow them to
    /// other content.
    tracked: bool,
    /// The country is flooded with entries in tick `1`.
    flood: bool,
}

const BOOKS: Books = Books {
    tracked: false,
    flood: false,
};

impl Game for Books {
    fn id(&self) -> &str {
        "books-game"
    }

    fn version(&self) -> &str {
        "0.1.0"
    }

    fn content_compiler(&self) -> Result<ContentCompiler, BoxError> {
        let kinds = KindRegistry::new().register::<RegionDef>("region")?;
        Ok(ContentCompiler::new(kinds, Schema::new(&[])?)?)
    }

    fn default_content_layers(&self) -> Vec<ContentLayer> {
        vec![ContentLayer {
            name: "base".to_owned(),
            path: fixtures().join("content"),
        }]
    }

    fn table_registry(&self) -> Result<TableRegistry, BoxError> {
        let mut registry = TableRegistry::new();
        registry
            .register::<CountryTable>()?
            .register::<FarmTable>()?
            .register::<MarketTable>()?
            .register::<LedgerExternalTable>()?
            .register::<LedgerLineTable>()?;
        registry.declare_row_refs(&ledger::row_ref_columns())?;
        if self.tracked {
            registry.declare_content_kind("region")?;
        }
        Ok(registry)
    }

    fn map_fingerprint(&self) -> [u8; 32] {
        [7; 32]
    }

    fn bind_content(&self, content: &ContentDb) -> Result<ContentSwap, BoxError> {
        Ok(ContentSwap::new(*content.fingerprint().as_bytes())
            .with_resource(Arc::new(BasePrice::of(content))))
    }

    fn derivation(
        &self,
        snapshot: &Snapshot,
        table: &str,
        column: &str,
        row: u32,
    ) -> Option<ExplainNode> {
        if (table, column) != ("market", "price") {
            return None;
        }
        let markets = snapshot.table::<MarketTable>()?;
        let id = MarketId::new(row, 0);
        let base = snapshot.resource::<BasePrice>()?.amount;
        let (demand, supply) = (markets.get_demand(id)?, markets.get_supply(id)?);
        // Nothing was worked out before the first tick.
        if demand == Fx::ZERO {
            return None;
        }
        let node = |kind, text: &str, value, children| ExplainNode {
            kind,
            text: text.to_owned(),
            value: RuleValue::Fx(value),
            children,
            conjunction: false,
        };
        Some(node(
            ExplainKind::Total,
            "price",
            base + demand - supply,
            vec![
                node(ExplainKind::Base, "base price of the content", base, vec![]),
                node(ExplainKind::Fact, "demand", demand, vec![]),
                node(ExplainKind::Fact, "supply taken off", -supply, vec![]),
            ],
        ))
    }

    fn build_sim(
        &self,
        content: &ContentDb,
        seed: u64,
        start: SimStart<'_>,
    ) -> Result<Sim, BoxError> {
        let world = match start {
            SimStart::New { .. } => world()?,
            SimStart::Loaded { world } => world,
        };
        let calendar = UniformCalendar::new(12, u8::try_from(MONTH)?).ok_or("no calendar")?;
        let mut builder = SimBuilder::new(Arc::new(calendar)).seed(seed);
        builder.resource(Arc::new(BasePrice::of(content)))?;
        builder.add_system(SystemSpec::exclusive(
            "books",
            Schedule::daily(),
            ledger::access(
                Access::new()
                    .write::<CountryTable>()
                    .write::<FarmTable>()
                    .write::<MarketTable>(),
            )
            .resource::<BasePrice>(),
            books,
        ))?;
        if self.flood {
            builder.add_system(SystemSpec::exclusive(
                "flood",
                Schedule::daily(),
                ledger::access(Access::new().write::<CountryTable>()),
                flood,
            ))?;
        }
        builder.register_command::<Tip>()?;
        builder.add_ledger(ledger_of_books());
        Ok(builder.build(world)?)
    }
}

struct Out {
    code: u8,
    stdout: String,
    stderr: String,
}

fn run(game: &dyn Game, args: &[&str]) -> Out {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut argv = vec!["books-game"];
    argv.extend_from_slice(args);
    let code = run_game(
        game,
        argv,
        &mut Io {
            out: &mut stdout,
            err: &mut stderr,
        },
    );
    Out {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    }
}

/// `explain <file> ... --format json`, checked against the published schema.
fn explain(game: &dyn Game, file: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["explain", p(file), "--format", "json"];
    args.extend_from_slice(extra);
    let out = run(game, &args);
    assert_eq!(out.stderr, "", "json mode keeps stderr empty");
    let value: Value = serde_json::from_str(&out.stdout).expect("stdout is JSON");
    assert_eq!(value["ok"], out.code == exit::OK);
    let schema = output_schema(OutputCommand::Explain);
    let validator = jsonschema::validator_for(&schema).expect("the published schema compiles");
    let errors: Vec<String> = validator
        .iter_errors(&value)
        .map(|error| error.to_string())
        .collect();
    assert!(
        errors.is_empty(),
        "output breaks its schema: {errors:#?}\n{value}"
    );
    value
}

/// The `explanation` of a run that succeeds.
fn answer(game: &dyn Game, file: &Path, extra: &[&str]) -> Value {
    let value = explain(game, file, extra);
    assert_eq!(value["ok"], true, "{value}");
    value["result"]["explanation"].clone()
}

/// The error code of a run that fails.
fn refusal(game: &dyn Game, file: &Path, extra: &[&str]) -> String {
    let value = explain(game, file, extra);
    assert_eq!(value["ok"], false, "{value}");
    value["error"]["code"].as_str().unwrap().to_owned()
}

fn p(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("explain_why")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A run of `game`, `extra` saying where it starts and how long it is; returns
/// its replay and its save.
fn record(game: &dyn Game, dir: &Path, name: &str, extra: &[&str]) -> (PathBuf, PathBuf) {
    let replay = dir.join(format!("{name}.prvr"));
    let save = dir.join(format!("{name}.prva"));
    let data = dir.join("data");
    let mut args = vec![
        "run",
        "--data-dir",
        p(&data),
        "--replay-out",
        p(&replay),
        "--save-out",
        p(&save),
    ];
    args.extend_from_slice(extra);
    let out = run(game, &args);
    assert_eq!(out.code, exit::OK, "{}{}", out.stdout, out.stderr);
    (replay, save)
}

fn recorded(dir: &Path) -> (PathBuf, PathBuf) {
    record(&BOOKS, dir, "run", &["--ticks", &TICKS.to_string()])
}

/// A whole amount printed as a fixed-point number.
fn amount(value: &Value) -> i64 {
    value.as_str().unwrap().parse().unwrap()
}

fn alt_content() -> PathBuf {
    fixtures().join("content_alt")
}

#[test]
fn why_gives_the_value_of_the_cell_on_a_replay_and_a_save() {
    let dir = scratch("why");
    let (replay, save) = recorded(&dir);
    let tick = |tick: u64| tick.to_string();
    for row in ["market:0:price", "market:1:price"] {
        for at in [1, 6, TICKS] {
            let why = answer(&BOOKS, &replay, &["--why", row, "--tick", &tick(at)]);
            let cell = answer(&BOOKS, &replay, &["--cell", row, "--tick", &tick(at)]);
            assert_eq!(why["target"], "why");
            assert_eq!(why["value"], cell["value"], "{row} at {at}");
            assert_eq!(why["tree"]["value"], why["value"]["value"], "{row} at {at}");
        }
        let why = answer(&BOOKS, &save, &["--why", row]);
        assert_eq!(why["tree"]["value"], why["value"]["value"]);
        assert_eq!(why, answer(&BOOKS, &replay, &["--why", row]));
    }
    // 10 from the content, demand 10 + 13, supply 4.
    let why = answer(&BOOKS, &save, &["--why", "market:0:price"]);
    assert_eq!(why["value"]["value"], "29");
    let items: Vec<(&str, &str)> = why["tree"]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["kind"].as_str().unwrap(),
                item["value"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(items, [("base", "10"), ("fact", "23"), ("fact", "-4")]);

    let text = run(&BOOKS, &["explain", p(&save), "--why", "market:0:price"]);
    assert_eq!(text.code, exit::OK, "{}", text.stderr);
    assert!(
        text.stdout
            .starts_with("market[0].price = 29 at tick 14\nprice = 29\n"),
        "{}",
        text.stdout
    );
    assert!(!text.stdout.contains("note:"), "{}", text.stdout);
}

#[test]
fn why_of_a_save_under_other_content_has_to_be_asked_for() {
    let dir = scratch("why_content");
    let (_, save) = recorded(&dir);
    let alt = alt_content();
    let args = ["--why", "market:0:price", "--content", p(&alt)];
    assert_eq!(refusal(&BOOKS, &save, &args), "save.identity_mismatch");

    let mut forced = args.to_vec();
    forced.push("--ignore-identity");
    let why = answer(&BOOKS, &save, &forced);
    // The stored price is of the old content, the derivation of the new one.
    assert_eq!(why["value"]["value"], "29");
    assert_eq!(why["tree"]["value"], "30");
    let mut text = vec!["explain", p(&save)];
    text.extend_from_slice(&forced);
    let text = run(&BOOKS, &text);
    assert!(
        text.stdout.contains("note: the derivation gives 30"),
        "{}",
        text.stdout
    );
}

#[test]
fn why_of_a_save_that_can_follow_its_content_is_refused_the_same() {
    let dir = scratch("why_tracked");
    let tracked = Books {
        tracked: true,
        ..BOOKS
    };
    let (_, save) = record(&tracked, &dir, "run", &["--ticks", "6"]);
    let alt = alt_content();
    let args = ["--why", "market:0:price", "--content", p(&alt)];
    assert_eq!(refusal(&tracked, &save, &args), "save.identity_mismatch");
    let mut forced = args.to_vec();
    forced.push("--ignore-identity");
    let why = answer(&tracked, &save, &forced);
    assert_eq!(why["value"]["value"], "21");
    assert_eq!(why["tree"]["value"], "22");
}

#[test]
fn why_refuses_what_it_cannot_explain() {
    let dir = scratch("why_refused");
    let (replay, save) = recorded(&dir);
    for file in [&replay, &save] {
        for cell in ["nothing:0:price", "market:0:nothing", "market:99:price"] {
            assert_eq!(refusal(&BOOKS, file, &["--why", cell]), "query.rejected");
        }
        // A column the game's hook does not explain.
        let value = explain(&BOOKS, file, &["--why", "market:0:demand"]);
        assert_eq!(value["error"]["code"], "query.no_derivation");
        assert_eq!(value["error"]["details"]["column"], "demand");
        assert_eq!(
            refusal(&BOOKS, file, &["--why", "market:0"]),
            "usage.invalid_arguments"
        );
    }
    assert_eq!(
        refusal(
            &BOOKS,
            &replay,
            &["--why", "market:0:price", "--cell", "market:0:price"]
        ),
        "usage.invalid_arguments"
    );
    assert_eq!(
        refusal(
            &BOOKS,
            &replay,
            &["--why", "market:0:price", "--scope", "market=0"]
        ),
        "usage.invalid_arguments"
    );

    // A game without a hook explains no cell.
    let plain = TestGame::default();
    let (replay, _) = record(&plain, &dir, "plain", &["--ticks", "3"]);
    assert_eq!(
        refusal(&plain, &replay, &["--why", "region:0:wealth"]),
        "query.no_derivation"
    );
}

#[test]
fn postings_list_the_month_with_the_other_side_and_the_reason() {
    let dir = scratch("postings");
    let (replay, _) = recorded(&dir);
    let cell = "country:0:treasury";
    let value = explain(&BOOKS, &replay, &["--postings", cell]);
    let checked = explain(&BOOKS, &replay, &["--cell", cell]);
    // The log the entries come from changes nothing.
    assert_eq!(
        value["result"]["state"]["hash"],
        checked["result"]["state"]["hash"]
    );
    let out = &value["result"]["explanation"];
    assert_eq!(out["target"], "postings");
    assert_eq!(out["unit"], Unit::named("coin").to_string());
    assert_eq!(
        (&out["since"], &out["through"], &out["complete"]),
        (&12.into(), &13.into(), &true.into())
    );
    assert_eq!((&out["omitted"], &out["dropped"]), (&0.into(), &0.into()));
    assert_eq!(amount(&out["received"]), 40);
    assert_eq!(amount(&out["paid"]), 14);
    // What the month began with, and its entries, make the balance.
    let opened = answer(&BOOKS, &replay, &["--cell", cell, "--tick", "12"]);
    assert_eq!(
        amount(&out["value"]["value"]),
        amount(&opened["value"]["value"]) + 40 - 14
    );

    let entries = out["entries"].as_array().unwrap();
    let listed: Vec<(u64, &str, i64)> = entries
        .iter()
        .map(|entry| {
            (
                entry["by"]["tick"].as_u64().unwrap(),
                entry["reason"].as_str().unwrap(),
                amount(&entry["delta"]),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            (12, "tax", 20),
            (12, "upkeep", -5),
            (12, "grant", -2),
            (13, "tax", 20),
            (13, "upkeep", -5),
            (13, "grant", -2),
        ]
    );
    let tax = &entries[0];
    assert_eq!(tax["by"]["kind"], "exclusive");
    assert_eq!(tax["by"]["system"], "books");
    assert!(tax["date"].is_string());
    assert_eq!(tax["counterparties"].as_array().unwrap().len(), 16);
    assert_eq!(tax["counterparties_omitted"], 4);
    assert_eq!(
        tax["counterparties"][0],
        serde_json::json!({
            "account": { "table": "farm", "row": 0, "generation": 0, "column": "cash" },
            "delta": "-1",
            "reason": "tax",
        })
    );
    assert_eq!(
        entries[1]["counterparties"],
        serde_json::json!([{ "account": null, "delta": "5", "reason": "upkeep" }])
    );

    // The other end of the same postings.
    let farm = answer(&BOOKS, &replay, &["--postings", "farm:0:cash"]);
    assert_eq!((amount(&farm["received"]), amount(&farm["paid"])), (4, 2));
    let first = &farm["entries"][0];
    assert_eq!(first["counterparties"][0]["account"]["table"], "country");
    assert_eq!(first["counterparties"][0]["delta"], "20");
    assert_eq!(first["counterparties_omitted"], 0);

    // An earlier month, ending on its last day.
    let earlier = answer(&BOOKS, &replay, &["--postings", cell, "--tick", "8"]);
    assert_eq!(
        (&earlier["since"], &earlier["through"]),
        (&4.into(), &7.into())
    );
    assert_eq!(earlier["entries"].as_array().unwrap().len(), 3 * 4);

    let text = run(&BOOKS, &["explain", p(&replay), "--postings", cell]);
    assert_eq!(text.code, exit::OK, "{}", text.stderr);
    for line in [
        "6 entry(ies) in ticks 12..=13: received 40, paid 14 (coin)",
        "tick 12: +20 tax from farm[0].cash, farm[1].cash",
        "4 more (exclusive `books`)",
        "tick 13: -5 upkeep to outside (exclusive `books`)",
        "tick 13: -2 grant to farm[0].cash (exclusive `books`)",
    ] {
        assert!(text.stdout.contains(line), "{line}: {}", text.stdout);
    }
}

#[test]
fn postings_of_a_replay_that_starts_within_the_month_say_so() {
    let dir = scratch("postings_partial");
    let (_, save) = record(&BOOKS, &dir, "first", &["--ticks", "6"]);
    let (replay, _) = record(
        &BOOKS,
        &dir,
        "second",
        &["--from-save", p(&save), "--ticks", "4"],
    );
    let cell = "country:0:treasury";
    let out = answer(&BOOKS, &replay, &["--postings", cell, "--tick", "8"]);
    assert_eq!(
        (&out["since"], &out["through"], &out["complete"]),
        (&6.into(), &7.into(), &false.into())
    );
    assert_eq!(out["entries"].as_array().unwrap().len(), 3 * 2);
    // The next month is whole again.
    let out = answer(&BOOKS, &replay, &["--postings", cell]);
    assert_eq!((&out["since"], &out["complete"]), (&8.into(), &true.into()));
    // Nothing was played at the start of a replay.
    assert_eq!(
        refusal(&BOOKS, &replay, &["--postings", cell, "--tick", "6"]),
        "state.tick_out_of_range"
    );
}

#[test]
fn postings_refuse_what_has_none() {
    let dir = scratch("postings_refused");
    let (replay, save) = recorded(&dir);
    let cell = "country:0:treasury";
    assert_eq!(
        refusal(&BOOKS, &save, &["--postings", cell]),
        "state.needs_replay"
    );
    for cell in [
        "nothing:0:treasury",
        "country:0:nothing",
        "country:9:treasury",
        // Neither a number nor another value is a balance without `#[balance]`.
        "market:0:price",
        "market:0:open",
    ] {
        assert_eq!(
            refusal(&BOOKS, &replay, &["--postings", cell]),
            "query.rejected",
            "{cell}"
        );
    }
    let value = explain(&BOOKS, &replay, &["--postings", "market:0:price"]);
    assert_eq!(
        value["error"]["message"],
        "column `price` of `market` (a `Fx`) is not a balance of the ledger"
    );
    assert_eq!(
        refusal(&BOOKS, &replay, &["--postings", "country:0"]),
        "usage.invalid_arguments"
    );
    // A balance nothing posts to is answered, with no entry.
    let idle = "country:1:treasury";
    let out = answer(&BOOKS, &replay, &["--postings", idle]);
    assert_eq!(out["entries"], serde_json::json!([]));
    assert_eq!(out["unit"], Value::Null);
    let text = run(&BOOKS, &["explain", p(&replay), "--postings", idle]);
    assert!(
        text.stdout
            .contains("note: nothing moved this balance in these ticks"),
        "{}",
        text.stdout
    );

    let plain = TestGame::default();
    let (replay, _) = record(&plain, &dir, "plain", &["--ticks", "3"]);
    assert_eq!(
        refusal(&plain, &replay, &["--postings", "region:0:wealth"]),
        "query.rejected"
    );
}

#[test]
fn postings_above_the_listed_entries_are_counted_and_summed() {
    let dir = scratch("postings_flood");
    let books = Books {
        flood: true,
        ..BOOKS
    };
    let (replay, _) = record(&books, &dir, "run", &["--ticks", "3"]);
    let cell = "country:0:treasury";
    let out = answer(&books, &replay, &["--postings", cell]);
    let listed = out["entries"].as_array().unwrap().len();
    assert_eq!(listed, 10_000);
    // Three entries a day besides the flood.
    assert_eq!(out["omitted"], FLOOD + 9 - 10_000);
    assert_eq!(amount(&out["received"]), FLOOD + 3 * 20);
    assert_eq!(amount(&out["paid"]), 3 * 7);
    // The legs of one batch share their other side.
    let windfall = &out["entries"][6];
    assert_eq!(windfall["reason"], "windfall");
    assert_eq!(
        windfall["counterparties"],
        serde_json::json!([{
            "account": null,
            "delta": format!("-{FLOOD}"),
            "reason": "windfall",
        }])
    );
    let text = run(&books, &["explain", p(&replay), "--postings", cell]);
    assert!(
        text.stdout.ends_with("12 entry(ies) more not listed\n"),
        "{}",
        &text.stdout[text.stdout.len().saturating_sub(300)..]
    );
}

/// A replay of five ticks with a [`Tip`] in its log, written the way a game
/// would.
fn replay_with_a_tip(dir: &Path) -> PathBuf {
    let mut vfs = Vfs::new();
    vfs.add_layer("base", DiskSource::new(fixtures().join("content")).unwrap())
        .unwrap();
    let db = BOOKS.content_compiler().unwrap().build(&vfs).unwrap().db;
    let mut sim = BOOKS
        .build_sim(
            &db,
            7,
            SimStart::New {
                scenario: "default",
            },
        )
        .unwrap();
    sim.submit_at(2, Issuer(4), 1, Tip { farm: 1 }).unwrap();
    for _ in 0..5 {
        sim.step().unwrap();
    }
    let identity = SaveIdentity {
        game_id: BOOKS.id().to_owned(),
        game_version: BOOKS.version().to_owned(),
        content_fingerprint: *db.fingerprint().as_bytes(),
        map_fingerprint: BOOKS.map_fingerprint(),
    };
    let start = ReplayStart::Scenario {
        id: "default".to_owned(),
    };
    let replay = Replay::record(&sim, identity, start, 0, 1);
    let path = dir.join("tip.prvr");
    write_replay_file(&path, &replay, &SaveOptions::default()).unwrap();
    path
}

#[test]
fn an_entry_of_a_command_names_the_command() {
    let dir = scratch("postings_command");
    let replay = replay_with_a_tip(&dir);
    let out = answer(
        &BOOKS,
        &replay,
        &["--postings", "farm:1:cash", "--tick", "4"],
    );
    let tips: Vec<&Value> = out["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["reason"] == "tip")
        .collect();
    let [tip] = tips.as_slice() else {
        panic!("one tip: {out}");
    };
    assert_eq!(tip["delta"], "3");
    assert_eq!(tip["by"]["kind"], "command");
    assert_eq!(tip["by"]["command"], "books.tip");
    assert_eq!(tip["by"]["issuer"], 4);
    assert_eq!(tip["by"]["tick"], 2);
    assert_eq!(tip["by"]["system"], Value::Null);
    assert_eq!(
        tip["counterparties"],
        serde_json::json!([{ "account": null, "delta": "-3", "reason": "tip" }])
    );
    let text = run(
        &BOOKS,
        &[
            "explain",
            p(&replay),
            "--postings",
            "farm:1:cash",
            "--tick",
            "4",
        ],
    );
    assert!(
        text.stdout
            .contains("+3 tip from outside (command `books.tip`)"),
        "{}",
        text.stdout
    );
}
