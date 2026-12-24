//! Harness of the expression language (`parva_rules`): parser, type checker, lowering,
//! evaluation and explanation.
//!
//! An input is the source text of one expression. A program that compiles must evaluate to the
//! value its explanation ends in and compile again to the same result; a source that does not
//! must give an error that can be placed in it and rendered.

use std::sync::LazyLock;

use parva_rules::{
    Ctx, Error, MemorySource, Program, Schema, Ty, compile, compile_as, compile_condition,
};
use parva_sim::{Fx, Reflect, Table};

// The row types are never built: the schema reads their metadata.
#[allow(dead_code)]
#[derive(Table)]
#[table(name = "country", id = CountryId, kind = Dynamic)]
struct Country {
    stability: Fx,
    treasury: Fx,
    is_player: bool,
    rank: u32,
    #[relation]
    capital: ProvinceId,
}

#[allow(dead_code)]
#[derive(Table)]
#[table(name = "province", id = ProvinceId, kind = Static)]
struct Province {
    #[relation]
    owner: CountryId,
    population: Fx,
    level: u32,
    coastal: bool,
    #[save(skip)]
    #[derived]
    supply: Fx,
}

static SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
    Schema::new(&[CountryTable::table_meta(), ProvinceTable::table_meta()])
        .unwrap()
        .with_scope("actor", "country")
        .unwrap()
        .with_scope("province", "province")
        .unwrap()
        .with_scope("target", "country")
        .unwrap()
});

/// Two countries and two provinces with values at the ends of what the columns hold.
static DATA: LazyLock<MemorySource> = LazyLock::new(|| {
    let mut data = MemorySource::new();
    data.set_fx("country", "stability", 0, Fx::from_int(60));
    data.set_fx("country", "treasury", 0, Fx::MAX);
    data.set_bool("country", "is_player", 0, true);
    data.set_fx("country", "rank", 0, Fx::from_int(2));
    data.set_row("country", "capital", 0, Some(0));
    data.set_fx("country", "stability", 1, Fx::MIN);
    data.set_fx("country", "treasury", 1, Fx::ZERO);
    data.set_row("country", "capital", 1, None);
    data.set_row("province", "owner", 0, Some(0));
    data.set_fx("province", "population", 0, Fx::from_int(1200));
    data.set_fx("province", "level", 0, Fx::from_int(3));
    data.set_bool("province", "coastal", 0, true);
    data.set_fx("province", "supply", 0, Fx::from_ratio(1, 3));
    data.set_row("province", "owner", 1, Some(1));
    data
});

/// Every scope bound, and none.
const SCOPES: [[Option<u32>; 3]; 2] = [[Some(0), Some(0), Some(1)], [None, None, None]];

fn check(source: &str, result: Result<Program, Error>) -> Option<Program> {
    match result {
        Ok(program) => {
            for scopes in &SCOPES {
                let ctx = Ctx::new(&*DATA, scopes);
                let value = program.eval(&ctx);
                let explained = program.explain(&ctx);
                assert_eq!(explained.value, value, "explain disagrees with eval");
                let _ = explained.render();
            }
            Some(program)
        }
        Err(error) => {
            let _ = error.position(source);
            let _ = error.column(source);
            let _ = error.render(source);
            None
        }
    }
}

/// Compiles `data` as an expression of each kind and evaluates it. Says whether it compiled.
pub fn run(data: &[u8]) -> bool {
    let Ok(source) = std::str::from_utf8(data) else {
        return false;
    };
    let schema = &*SCHEMA;
    let program = check(source, compile(source, schema));
    let condition = check(source, compile_condition(source, schema));
    let number = check(source, compile_as(source, schema, Ty::Fx));
    if let Some(program) = &program {
        let again = compile(program.source(), schema).expect("a compiled source compiles again");
        assert_eq!(
            again.ty(),
            program.ty(),
            "a second compile has another type"
        );
        let ctx = Ctx::new(&*DATA, &SCOPES[0]);
        assert_eq!(
            again.eval(&ctx),
            program.eval(&ctx),
            "a second compile evaluates differently"
        );
        assert_eq!(condition.is_some(), program.ty() == Ty::Bool);
        assert_eq!(number.is_some(), program.ty() == Ty::Fx);
    } else {
        assert!(
            condition.is_none() && number.is_none(),
            "compiled only with an expected type"
        );
    }
    program.is_some()
}

/// Valid inputs: arithmetic, relation paths, functions and temporal conditions.
pub fn seeds() -> Vec<(&'static str, Vec<u8>)> {
    [
        ("seed-arithmetic", "(actor.treasury + 1.5) * -2 / (actor.stability - 60) - 7"),
        (
            "seed-logic",
            "actor.is_player and not (province.coastal or target.stability <= 0) and actor != target",
        ),
        (
            "seed-relations",
            "province.owner.capital.owner.stability + actor.capital.population + actor.rank",
        ),
        (
            "seed-functions",
            "if(province.level > 2, min(sqrt(province.population), 10), max(abs(floor(1.5)), ceil(round(province.supply))))",
        ),
        (
            "seed-temporal",
            "clamp(tick() + year() + month() + day(), 0, 100) > 3 or had_event(\"drought\", 30)",
        ),
    ]
    .into_iter()
    .map(|(name, source)| (name, source.as_bytes().to_vec()))
    .collect()
}
