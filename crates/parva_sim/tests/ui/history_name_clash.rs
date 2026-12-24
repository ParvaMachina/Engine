use parva_sim::Table;

#[derive(Table)]
#[table(name = "country")]
struct Country {
    #[history(len = 3, every = "daily")]
    treasury: u32,
    treasury_history: u32,
}

fn main() {}
