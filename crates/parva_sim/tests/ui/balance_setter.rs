use parva_sim::{Fx, Table};

#[derive(Table)]
#[table(name = "country", id = CountryId)]
struct Country {
    #[balance(unit = "coin", overdraft)]
    treasury: Fx,
}

fn main() {
    let mut countries = CountryTable::new();
    // A balance changes only by a posting.
    countries.set_treasury(CountryId::NONE, Fx::ONE);
    countries.treasury_column_mut().set(0, Fx::ONE);
}
