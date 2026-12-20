use parva_sim::Table;

#[derive(Table)]
#[table(name = "province")]
struct Province {
    neighbours: [usize; 4],
}

fn main() {}
