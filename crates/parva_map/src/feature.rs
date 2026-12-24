//! Typed adjacency edges and geographic features.
//!
//! [`EdgeFlags`](crate::graph::EdgeFlags) keep the structural facts about a link (border,
//! land, coast, sea, blocked, ...). On top of that a game can name *kinds* of link in its
//! map source (`river_crossing`, `mountain_pass`, `strait`, ...), each with named integer
//! attributes, and attach one kind to any link of the graph. The engine gives no kind or
//! attribute a meaning (ADR-024); a game decides what a river crossing costs.
//!
//! A [`Feature`] is a lightweight record for naming and grouping: which provinces and links
//! make up a river, a strait or a pass. It carries no geometry (line geometry arrives with
//! the relief work in M6) and does not take part in movement; the simulation reads edge kinds.

use serde::{Deserialize, Serialize};

use crate::graph::ProvinceId;
use crate::terrain::{Attr, attr_of};

/// An edge kind id. `0` is reserved for "none".
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EdgeKindId(pub u16);

/// A game-defined kind of link.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeKind {
    /// Id, unique and non-zero.
    pub id: EdgeKindId,
    /// Stable string key from the map source, unique among edge kinds.
    pub key: String,
    /// Integer attributes, strictly ascending by name.
    pub attrs: Vec<Attr>,
}

impl EdgeKind {
    /// The value of attribute `name`, `None` when the kind does not define it.
    pub fn attr(&self, name: &str) -> Option<i64> {
        attr_of(&self.attrs, name)
    }
}

/// The kind of one undirected link, written once with `a < b`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EdgeKindLink {
    /// The lower province id of the link.
    pub a: ProvinceId,
    /// The higher province id of the link.
    pub b: ProvinceId,
    /// The kind of the link.
    pub kind: EdgeKindId,
}

/// What a [`Feature`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FeatureKind {
    /// A river.
    River,
    /// A strait.
    Strait,
    /// A mountain pass or similar gap.
    Pass,
}

/// A feature id. `0` is reserved for "none".
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FeatureId(pub u16);

/// One part of a feature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FeatureMember {
    /// A whole province.
    Province(ProvinceId),
    /// A link of the graph, written with the lower id first.
    Edge(ProvinceId, ProvinceId),
}

/// A named geographic feature.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Feature {
    /// Id, unique and non-zero.
    pub id: FeatureId,
    /// Stable string key from the map source, unique among features.
    pub key: String,
    /// What the feature is.
    pub kind: FeatureKind,
    /// The provinces and links that make it up: not empty, strictly ascending.
    pub members: Vec<FeatureMember>,
}
