use parva_sim::Table;

#[derive(Table)]
#[table(name = "country")]
struct Country {
    #[history(len = 12, every = "weekly")]
    treasury: u32,
}

fn main() {}
