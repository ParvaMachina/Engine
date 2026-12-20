use parva_sim::Table;

#[derive(Table)]
#[table(name = "unit")]
struct Unit {
    strength: u32,
}

fn main() {
    let mut units = UnitTable::new();
    // Growing a column behind the table's back would desynchronize it from the arena.
    units.strength_column_mut().push(7);
}
