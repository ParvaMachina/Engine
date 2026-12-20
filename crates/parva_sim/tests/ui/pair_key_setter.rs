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
    value: u32,
}

fn main() {
    let mut opinions = OpinionTable::new();
    // A key changes only through `upsert` and `remove_pair`, or the index would lie.
    opinions.set_from(OpinionId::NONE, CountryId::NONE);
    // And a pair table has no plain `insert`: it would skip the index.
    let _ = opinions.insert(Opinion {
        from: CountryId::NONE,
        to: CountryId::NONE,
        value: 0,
    });
}
