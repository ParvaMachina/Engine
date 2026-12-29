use parva_sim::Table;

#[derive(Table)]
#[table(name = "country")]
struct Country {
    #[observed]
    recorded: bool,
}

fn main() {}
