use parva_sim::Table;

#[derive(Table)]
#[table(name = "opinion", key = (from, to))]
struct Opinion {
    from: u32,
    to: u32,
}

fn main() {}
