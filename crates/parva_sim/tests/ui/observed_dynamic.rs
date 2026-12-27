use parva_sim::Table;

#[derive(Table)]
#[table(name = "army", kind = Dynamic)]
struct Army {
    #[observed]
    strength: u32,
}

fn main() {}
