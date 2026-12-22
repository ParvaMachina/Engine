//! What the developer tools need to know about the sandbox: which tables exist, and which edit is
//! a command.

use std::sync::Arc;

use parva_devtools::{CellEdit, EditHandler, TableSource};
use parva_host::{HostView, Published};
use parva_sim::{AnyTable, Snapshot};

use super::commands::{Attempt, CommandPort, submit_tax};
use super::names::parse_fx;
use crate::sim::tables::{ArmyTable, CountryId, CountryTable, OpinionTable, ProvinceTable};

/// The tables of the sandbox world the inspector shows.
#[derive(Clone, Copy, Debug, Default)]
pub struct SandboxTables;

impl TableSource for SandboxTables {
    fn tables<'a>(&self, snapshot: &'a Snapshot) -> Vec<&'a dyn AnyTable> {
        let mut tables: Vec<&'a dyn AnyTable> = Vec::new();
        if let Some(table) = snapshot.table::<CountryTable>() {
            tables.push(table);
        }
        if let Some(table) = snapshot.table::<ProvinceTable>() {
            tables.push(table);
        }
        if let Some(table) = snapshot.table::<ArmyTable>() {
            tables.push(table);
        }
        if let Some(table) = snapshot.table::<OpinionTable>() {
            tables.push(table);
        }
        tables
    }
}

/// Edits that are commands: only a country's tax rate has one.
pub struct SandboxEdits {
    port: Arc<CommandPort>,
}

impl SandboxEdits {
    /// Edits that share `port`'s sequence numbers with the rest of the client.
    pub fn new(port: Arc<CommandPort>) -> SandboxEdits {
        SandboxEdits { port }
    }
}

impl EditHandler for SandboxEdits {
    fn edit(
        &mut self,
        host: &HostView,
        published: &Published,
        edit: &CellEdit<'_>,
    ) -> Result<String, String> {
        if (edit.table, edit.column) != ("country", "tax_rate") {
            return Err(format!(
                "no command edits {}.{}; only country.tax_rate can be changed from here",
                edit.table, edit.column
            ));
        }
        let rate = parse_fx(edit.text)
            .ok_or_else(|| format!("`{}` is not a number (try 0.25 or 25%)", edit.text))?;
        let country = CountryId::new(edit.row, 0);
        let countries = published
            .snapshot
            .table::<CountryTable>()
            .ok_or("the world has no country table")?;
        if !countries.contains(country) {
            return Err(format!("row {} is not a country", edit.row));
        }
        // The command is the country's own: the edit asks the country to change its rate.
        match submit_tax(
            host,
            &self.port,
            country,
            country,
            rate,
            &format!("row {}", edit.row),
        ) {
            Attempt::Queued(done) => Ok(done),
            Attempt::Refused(why) => Err(why),
        }
    }
}
