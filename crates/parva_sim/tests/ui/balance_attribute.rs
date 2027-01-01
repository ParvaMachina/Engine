use parva_sim::{Fx, Table};

#[derive(Table)]
#[table(name = "no_unit")]
struct NoUnit {
    #[balance(overdraft)]
    held: Fx,
}

#[derive(Table)]
#[table(name = "two_units")]
struct TwoUnits {
    good: u32,
    #[balance(unit = "coin", unit_by = "good")]
    held: Fx,
}

#[derive(Table)]
#[table(name = "unknown_column")]
struct UnknownColumn {
    #[balance(unit_by = "good")]
    held: Fx,
}

#[derive(Table)]
#[table(name = "unit_from_a_balance")]
struct UnitFromABalance {
    #[balance(unit = "coin")]
    held: Fx,
    #[balance(unit_by = "held")]
    other: Fx,
}

#[derive(Table)]
#[table(name = "derived_balance")]
struct DerivedBalance {
    #[derived]
    #[balance(unit = "coin")]
    held: Fx,
}

fn main() {}
