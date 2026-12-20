use parva_sim::Table;

#[derive(Table)]
#[table(name = "country")]
struct Country {
    treasury: u32,
}

#[derive(Table)]
#[table(name = "province")]
struct Province {
    #[relation]
    #[derived]
    owner: CountryId,
}

fn main() {}
