use parva_sim::Table;

#[derive(Table)]
#[table(name = "country")]
struct Country {
    treasury: u32,
}

#[derive(Table)]
#[table(name = "city")]
struct City {
    size: u32,
}

#[derive(Table)]
#[table(name = "route", kind = Pair, key = (from, to), symmetric)]
struct Route {
    #[relation]
    from: CountryId,
    #[relation]
    to: CityId,
}

fn main() {}
