use parva_sim::Table;

#[derive(Table)]
#[table(name = "country")]
struct Country {
    #[history(len = 0, every = "daily")]
    treasury: u32,
}

fn main() {}
