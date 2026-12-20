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
    #[derived]
    to: CountryId,
}

fn main() {}
