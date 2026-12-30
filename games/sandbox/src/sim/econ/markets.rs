//! The markets as the map lays them out: which provinces each holds, which
//! border which, and the network goods move over. A pure function of the map.

use std::collections::{BTreeMap, BTreeSet};

use parva_det::Fx;
use parva_map::{FlowEdge, FlowError, FlowNetwork, ProvinceKind};
use parva_sim::Resource;

use crate::sim::map::{MapError, RIDGE_KIND, baked_map, map_fingerprint};

/// The entry of [`MarketMap::market_of`] for a province of no market.
pub const NO_MARKET: u32 = u32::MAX;
/// Units one link between two markets carries in a month.
pub const LINK_CAPACITY: Fx = Fx::from_int(200);

/// The markets of the map: one for every leaf region with land, by region id,
/// which is the order of the rows of the `market` table.
#[derive(Debug)]
pub struct MarketMap {
    /// The region of each market.
    pub regions: Vec<u16>,
    /// The land province rows of each market, ascending.
    pub provinces: Vec<Vec<u32>>,
    /// The market of each province row, [`NO_MARKET`] for none.
    pub market_of: Vec<u32>,
    /// The markets next to each market, ascending.
    pub neighbours: Vec<Vec<u32>>,
    /// The pairs of bordering provinces between two markets, the first of the
    /// pair in the first market: the passages between them. A ridge is none.
    pub crossings: BTreeMap<(u32, u32), Vec<(u32, u32)>>,
    /// The markets as a network: a link each way between neighbours, with the
    /// capacity of one turn.
    pub network: FlowNetwork,
}

/// The map could not be laid out in markets.
#[derive(Debug, thiserror::Error)]
pub enum MarketMapError {
    /// The baked map does not decode.
    #[error(transparent)]
    Map(#[from] MapError),
    /// The network of the markets does not build (a bug).
    #[error("the network of the markets: {0}")]
    Network(#[from] FlowError),
}

impl Resource for MarketMap {
    const NAME: &'static str = "sandbox.markets";

    fn fingerprint(&self) -> [u8; 32] {
        map_fingerprint()
    }
}

/// The land province rows of every leaf region with land, by region id: the
/// provinces of the markets, in the order of the markets.
pub(super) fn regions() -> Result<BTreeMap<u16, Vec<u32>>, MapError> {
    let baked = baked_map()?;
    let geography = baked.geography();
    let mut regions: BTreeMap<u16, Vec<u32>> = BTreeMap::new();
    for (row, info) in (0u32..).zip(baked.graph().provinces()) {
        if info.kind == ProvinceKind::Land
            && let Some(region) = geography.region_of(info.id)
        {
            regions.entry(region.0).or_default().push(row);
        }
    }
    Ok(regions)
}

/// How many markets the map has.
///
/// # Errors
///
/// [`MapError`] when the map does not decode.
pub fn count() -> Result<usize, MapError> {
    regions().map(|regions| regions.len())
}

impl MarketMap {
    /// The markets of the baked map.
    ///
    /// # Errors
    ///
    /// [`MarketMapError`].
    pub fn new() -> Result<MarketMap, MarketMapError> {
        let (regions, provinces): (Vec<u16>, Vec<Vec<u32>>) = regions()?.into_iter().unzip();
        let baked = baked_map()?;
        let (graph, geography) = (baked.graph(), baked.geography());
        let mut market_of = vec![NO_MARKET; graph.province_count()];
        for (market, rows) in (0u32..).zip(&provinces) {
            for &row in rows {
                market_of[row as usize] = market;
            }
        }
        let mut crossings: BTreeMap<(u32, u32), Vec<(u32, u32)>> = BTreeMap::new();
        for (row, info) in (0u32..).zip(graph.provinces()) {
            let from = market_of[row as usize];
            if from == NO_MARKET {
                continue;
            }
            for edge in graph.edges_of(info.id) {
                let ridge = geography
                    .edge_kind_between(info.id, edge.to)
                    .is_some_and(|kind| kind.key == RIDGE_KIND);
                let Some(next) = graph
                    .index_of(edge.to)
                    .and_then(|next| u32::try_from(next).ok())
                else {
                    continue;
                };
                let to = market_of.get(next as usize).copied().unwrap_or(NO_MARKET);
                if !ridge && to != NO_MARKET && to != from {
                    crossings.entry((from, to)).or_default().push((row, next));
                }
            }
        }
        // A passage is one both ways round.
        let pairs: BTreeSet<(u32, u32)> = crossings
            .keys()
            .flat_map(|&(from, to)| [(from, to), (to, from)])
            .collect();
        let mut neighbours = vec![Vec::new(); provinces.len()];
        for &(from, to) in &pairs {
            neighbours[from as usize].push(to);
        }
        let network = FlowNetwork::new(
            u32::try_from(provinces.len()).unwrap_or(NO_MARKET),
            pairs
                .iter()
                .map(|&(from, to)| FlowEdge {
                    from,
                    to,
                    capacity: super::over_cycle(LINK_CAPACITY),
                    cost: 1,
                })
                .collect(),
        )?;
        Ok(MarketMap {
            regions,
            provinces,
            market_of,
            neighbours,
            crossings,
            network,
        })
    }
}
