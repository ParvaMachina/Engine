//! Terrain, typed edges, features and the georeference: baked, read back, and refused when inconsistent.

mod common;

use common::{forge, map_parts, plain_map};
use parva_map::{
    BakedMap, EdgeKind, EdgeKindId, EdgeKindLink, Feature, FeatureId, FeatureKind, FeatureMember,
    FormatError, GeographyData, Georef, MapPos, ProvinceId, Terrain, TerrainId, Traversal,
};

fn attrs(pairs: &[(&str, i64)]) -> Vec<(String, i64)> {
    pairs.iter().map(|&(k, v)| (k.to_owned(), v)).collect()
}

fn data() -> GeographyData {
    let mut data = plain_map().geography().data().clone();
    data.terrains = vec![
        Terrain {
            id: TerrainId(1),
            key: "plains".to_owned(),
            attrs: attrs(&[("defense", 0), ("movement_cost", 1)]),
        },
        Terrain {
            id: TerrainId(2),
            key: "hills".to_owned(),
            attrs: attrs(&[("defense", 2), ("movement_cost", 2)]),
        },
    ];
    data.province_terrains = vec![
        (ProvinceId(1), TerrainId(1)),
        (ProvinceId(2), TerrainId(2)),
        (ProvinceId(4), TerrainId(2)),
    ];
    data.edge_kinds = vec![
        EdgeKind {
            id: EdgeKindId(1),
            key: "river_crossing".to_owned(),
            attrs: attrs(&[("attack_penalty", -20)]),
        },
        EdgeKind {
            id: EdgeKindId(2),
            key: "mountain_pass".to_owned(),
            attrs: attrs(&[("max_army", 3)]),
        },
    ];
    data.edge_kind_links = vec![
        EdgeKindLink {
            a: ProvinceId(1),
            b: ProvinceId(2),
            kind: EdgeKindId(2),
        },
        EdgeKindLink {
            a: ProvinceId(2),
            b: ProvinceId(3),
            kind: EdgeKindId(1),
        },
    ];
    data.features = vec![Feature {
        id: FeatureId(1),
        key: "great_river".to_owned(),
        kind: FeatureKind::River,
        members: vec![
            FeatureMember::Province(ProvinceId(2)),
            FeatureMember::Edge(ProvinceId(2), ProvinceId(3)),
        ],
    }];
    data.georef = Some(
        Georef::new(
            [-10_000_000, 50_000_000],
            [1_000_000, -1_000_000],
            "equirectangular",
        )
        .unwrap(),
    );
    data
}

fn map_with(data: GeographyData) -> Result<BakedMap, FormatError> {
    let (graph, borders, raster) = map_parts();
    BakedMap::with_geography(1, graph, borders, raster, data)
}

fn invalid(data: GeographyData) -> String {
    match map_with(data) {
        Err(FormatError::Invalid(message)) => message,
        other => panic!("expected an invalid map, got {other:?}"),
    }
}

#[test]
fn terrain_edge_kinds_and_features_round_trip_unchanged() {
    let map = map_with(data()).unwrap();
    let bytes = map.encode().unwrap();
    assert_eq!(bytes, map_with(data()).unwrap().encode().unwrap());
    let back = BakedMap::decode(&bytes).unwrap();
    assert_eq!(back, map);
    assert_eq!(back.geography().data(), &data());

    let geography = back.geography();
    let hills = geography.terrain_of(ProvinceId(2)).unwrap();
    assert_eq!(
        (hills.key.as_str(), hills.attr("movement_cost")),
        ("hills", Some(2))
    );
    assert_eq!(hills.attr("unknown"), None);
    assert!(
        geography.terrain_of(ProvinceId(3)).is_none(),
        "water has no terrain here"
    );
    assert_eq!(geography.terrain(TerrainId(1)).unwrap().key, "plains");

    // The kind of a link reads the same from either end; an untyped link has none.
    let pass = geography
        .edge_kind_between(ProvinceId(2), ProvinceId(1))
        .unwrap();
    assert_eq!(
        (pass.key.as_str(), pass.attr("max_army")),
        ("mountain_pass", Some(3))
    );
    assert_eq!(
        geography
            .edge_kind_between(ProvinceId(2), ProvinceId(3))
            .unwrap()
            .attr("attack_penalty"),
        Some(-20)
    );
    assert!(
        geography
            .edge_kind_between(ProvinceId(3), ProvinceId(4))
            .is_none()
    );
    assert!(
        geography
            .edge_kind_between(ProvinceId(1), ProvinceId(4))
            .is_none()
    );

    let river = geography.feature(FeatureId(1)).unwrap();
    assert_eq!(river.kind, FeatureKind::River);
    assert_eq!(river.members.len(), 2);

    // Typed edges leave the structural flags and the graph alone.
    assert_eq!(back.graph(), plain_map().graph());
}

#[test]
fn the_georeference_maps_pixels_to_microdegrees() {
    let map = map_with(data()).unwrap();
    let georef = map.geography().georef().unwrap();
    assert_eq!(georef.projection, "equirectangular");
    assert_eq!(
        georef.to_microdeg(MapPos::from_pixels(0, 0)),
        [-10_000_000, 50_000_000]
    );
    assert_eq!(
        georef.to_microdeg(MapPos::from_pixels(4, 1)),
        [-6_000_000, 49_000_000]
    );
    assert_eq!(
        georef.from_microdeg([-6_000_000, 49_000_000]),
        Some(MapPos::from_pixels(4, 1))
    );
}

#[test]
fn land_and_sea_transitions_follow_the_province_kinds() {
    let map = plain_map();
    let graph = map.graph();
    assert_eq!(
        graph.traversal(ProvinceId(1), ProvinceId(2)),
        Some(Traversal::Land)
    );
    assert_eq!(
        graph.traversal(ProvinceId(2), ProvinceId(3)),
        Some(Traversal::Embark)
    );
    assert_eq!(
        graph.traversal(ProvinceId(3), ProvinceId(4)),
        Some(Traversal::Disembark)
    );
    assert_eq!(graph.traversal(ProvinceId(1), ProvinceId(4)), None);
}

#[test]
fn inconsistent_terrain_is_rejected() {
    let mut bad = data();
    bad.province_terrains[1].1 = TerrainId(9);
    assert!(invalid(bad).contains("unknown terrain 9"));

    let mut bad = data();
    bad.province_terrains.push((ProvinceId(8), TerrainId(1)));
    assert!(invalid(bad).contains("unknown province 8"));

    let mut bad = data();
    bad.terrains[1].key = "plains".to_owned();
    assert!(invalid(bad).contains("invalid or duplicate key"));

    let mut bad = data();
    bad.terrains[0].attrs = attrs(&[("movement_cost", 1), ("defense", 0)]);
    assert!(invalid(bad).contains("invalid attributes"));

    let mut bad = data();
    bad.terrains[0].id = TerrainId(0);
    assert!(invalid(bad).contains("non-zero and strictly ascending"));
}

#[test]
fn inconsistent_edge_kinds_are_rejected() {
    // 1-3 is not a link of the graph.
    let mut bad = data();
    bad.edge_kind_links[0].b = ProvinceId(3);
    assert!(invalid(bad).contains("not a link of the graph"));

    let mut bad = data();
    bad.edge_kind_links[0].kind = EdgeKindId(7);
    assert!(invalid(bad).contains("unknown edge kind 7"));

    // a must be below b.
    let mut bad = data();
    bad.edge_kind_links[0] = EdgeKindLink {
        a: ProvinceId(2),
        b: ProvinceId(1),
        kind: EdgeKindId(1),
    };
    assert!(invalid(bad).contains("a < b"));

    let mut bad = data();
    bad.edge_kind_links.reverse();
    assert!(invalid(bad).contains("a < b"));
}

#[test]
fn inconsistent_features_and_georeferences_are_rejected() {
    let mut bad = data();
    bad.features[0].members.clear();
    assert!(invalid(bad).contains("no members"));

    let mut bad = data();
    bad.features[0].members = vec![FeatureMember::Edge(ProvinceId(1), ProvinceId(4))];
    assert!(invalid(bad).contains("does not exist"));

    let mut bad = data();
    bad.features[0].members = vec![FeatureMember::Province(ProvinceId(9))];
    assert!(invalid(bad).contains("does not exist"));

    let mut bad = data();
    bad.georef.as_mut().unwrap().microdeg_per_px[0] = 0;
    assert!(invalid(bad).contains("georeference"));

    let mut bad = data();
    bad.georef.as_mut().unwrap().projection = "Not A Label".to_owned();
    assert!(invalid(bad).contains("georeference"));
}

#[test]
fn the_reader_refuses_a_forged_inconsistent_block() {
    let mut bad = data();
    bad.province_terrains[0].1 = TerrainId(9);
    let bytes = forge(&plain_map(), Some(&bad));
    assert!(matches!(
        BakedMap::decode(&bytes),
        Err(FormatError::Invalid(_))
    ));

    // The same forger with consistent data produces an artifact the reader accepts.
    let good = forge(&plain_map(), Some(&data()));
    let decoded = BakedMap::decode(&good).unwrap();
    assert_eq!(decoded.geography().data(), &data());
    assert_eq!(decoded.source_hash(), 0xABCD);
}
