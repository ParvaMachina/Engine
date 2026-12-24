use parva_sim::Table;

#[derive(Table)]
#[table(name = "country")]
struct Country {
    treasury: u32,
}

#[derive(Table)]
#[table(name = "opinion", kind = Pair, key = (from, to))]
struct Opinion {
    #[relation]
    from: CountryId,
    #[relation]
    to: CountryId,
}

fn main() {
    let mut opinions = OpinionTable::new();
    // Nothing adds a pair row without the pair index, not even from this module.
    let _ = opinions.__insert(Opinion {
        from: CountryId::NONE,
        to: CountryId::NONE,
    });
}
