use parva_sim::Table;

#[derive(Table)]
#[table(name = "country")]
struct Country {
    #[derived]
    #[history(len = 12, every = "monthly")]
    income: u32,
}

fn main() {}
