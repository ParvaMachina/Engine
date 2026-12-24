use parva_sim::Table;

#[derive(Table)]
#[table(name = "opinion", kind = Pair)]
struct Opinion {
    value: u32,
}

fn main() {}
