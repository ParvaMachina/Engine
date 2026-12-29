use parva_sim::Table;

#[derive(Table)]
#[table(name = "country")]
struct Country {
    #[balance(unit = "coin")]
    treasury: u32,
}

fn main() {}
