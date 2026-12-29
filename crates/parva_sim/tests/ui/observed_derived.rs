use parva_sim::Table;

#[derive(Table)]
#[table(name = "country")]
struct Country {
    #[derived]
    #[observed]
    income: u32,
}

fn main() {}
