use parva_sim::{Fx, LedgerExternalId, LedgerExternalTable, LedgerKey};

fn main() {
    let mut external = LedgerExternalTable::new();
    // The books of the ledger have no setter, and only it makes their key.
    external.set_amount(LedgerExternalId::NONE, Fx::ONE);
    external.write_sealed_amount(&LedgerKey(()), 0, Fx::ONE);
}
