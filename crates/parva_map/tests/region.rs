//! The baked region hierarchy: queries, invariants and the reader's behaviour on bad trees.

mod common;

use common::{forge, map_parts, plain_map};
use parva_map::{
    BakedMap, FormatError, Geography, GeographyData, GeographyError, ProvinceId, Region,
    RegionError, RegionId,
};

fn region(id: u16, key: &str, parent: Option<u16>, level: u8) -> Region {
    Region {
        id: RegionId(id),
        key: key.to_owned(),
        parent: parent.map(RegionId),
        level,
    }
}

/// continent (1) holds the regions north (2) and south (3); provinces 1-2 sit in north, 3-4 in south.
fn tree() -> GeographyData {
    GeographyData {
        regions: vec![
            region(1, "continent", None, 0),
            region(2, "north", Some(1), 1),
            region(3, "south", Some(1), 1),
        ],
        province_regions: vec![
            (ProvinceId(1), RegionId(2)),
            (ProvinceId(2), RegionId(2)),
            (ProvinceId(3), RegionId(3)),
            (ProvinceId(4), RegionId(3)),
        ],
        ..GeographyData::default()
    }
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
fn every_province_has_one_leaf_region_and_the_tree_answers_queries() {
    let map = map_with(tree()).unwrap();
    let geography = map.geography();

    for province in map.graph().provinces() {
        let leaf = geography.region_of(province.id).unwrap();
        assert!(
            geography.is_leaf(leaf),
            "province {} is not in a leaf",
            province.id.0
        );
    }
    assert_eq!(geography.region_of(ProvinceId(3)), Some(RegionId(3)));
    assert_eq!(geography.region_of(ProvinceId(9)), None);

    assert!(!geography.is_leaf(RegionId(1)));
    assert!(geography.is_leaf(RegionId(2)));
    assert!(!geography.is_leaf(RegionId(9)));
    let children: Vec<u16> = geography.children(RegionId(1)).map(|r| r.id.0).collect();
    assert_eq!(children, vec![2, 3]);

    let lineage: Vec<&str> = geography
        .lineage(RegionId(3))
        .map(|r| r.key.as_str())
        .collect();
    assert_eq!(lineage, vec!["south", "continent"]);
    assert_eq!(geography.lineage(RegionId(9)).count(), 0);

    assert_eq!(
        geography.provinces_in(RegionId(1)),
        vec![ProvinceId(1), ProvinceId(2), ProvinceId(3), ProvinceId(4)]
    );
    assert_eq!(
        geography.provinces_in(RegionId(2)),
        vec![ProvinceId(1), ProvinceId(2)]
    );
    assert_eq!(
        geography.region_by_key("south").map(|r| r.id),
        Some(RegionId(3))
    );
}

#[test]
fn the_hierarchy_survives_an_artifact_round_trip() {
    let map = map_with(tree()).unwrap();
    let bytes = map.encode().unwrap();
    assert_eq!(bytes, map_with(tree()).unwrap().encode().unwrap());
    let back = BakedMap::decode(&bytes).unwrap();
    assert_eq!(back, map);
    assert_eq!(back.geography().data(), &tree());
}

#[test]
fn a_province_without_a_region_is_rejected() {
    let mut data = tree();
    data.province_regions.pop();
    assert_eq!(
        Geography::new(data.clone(), plain_map().graph()),
        Err(GeographyError::ProvinceWithoutRegion(4))
    );
    assert!(invalid(data).contains("province 4 belongs to no region"));
}

#[test]
fn a_province_in_a_region_with_children_is_rejected() {
    let mut data = tree();
    data.province_regions[0].1 = RegionId(1);
    assert_eq!(
        Geography::new(data, plain_map().graph()),
        Err(GeographyError::NotLeaf {
            province: 1,
            region: 1
        })
    );
}

#[test]
fn unknown_provinces_and_regions_are_rejected() {
    let mut data = tree();
    data.province_regions[1].1 = RegionId(9);
    assert!(invalid(data).contains("unknown region 9"));

    let mut data = tree();
    data.province_regions.push((ProvinceId(7), RegionId(2)));
    assert!(invalid(data).contains("unknown province 7"));

    let mut data = tree();
    data.province_regions.swap(0, 1);
    assert!(invalid(data).contains("not strictly ascending"));
}

#[test]
fn a_cyclic_tree_is_rejected_when_built_and_when_read() {
    let mut data = tree();
    // continent -> north -> continent.
    data.regions[0].parent = Some(RegionId(2));
    data.regions[0].level = 1;
    assert_eq!(
        Geography::new(data.clone(), plain_map().graph()),
        Err(GeographyError::Region(RegionError::Cycle(1)))
    );
    assert!(invalid(data.clone()).contains("its own ancestor"));

    // A hostile artifact carrying the same tree is refused by the reader.
    let bytes = forge(&plain_map(), Some(&data));
    assert!(matches!(
        BakedMap::decode(&bytes),
        Err(FormatError::Invalid(message)) if message.contains("its own ancestor")
    ));

    // A region that is its own parent.
    let mut data = tree();
    data.regions[1].parent = Some(RegionId(2));
    assert!(invalid(data).contains("its own ancestor"));
}

#[test]
fn levels_are_the_depth_of_the_region() {
    let mut data = tree();
    data.regions[1].level = 5;
    assert_eq!(
        Geography::new(data, plain_map().graph()),
        Err(GeographyError::Region(RegionError::Level {
            region: 2,
            expected: 1,
            found: 5
        }))
    );
}

#[test]
fn malformed_region_lists_are_rejected() {
    let mut data = tree();
    data.regions.clear();
    assert!(invalid(data).contains("no region"));

    let mut data = tree();
    data.regions[2].key = "north".to_owned();
    assert!(invalid(data).contains("invalid or duplicate key"));

    let mut data = tree();
    data.regions[2].parent = Some(RegionId(40));
    assert!(invalid(data).contains("unknown parent 40"));

    let mut data = tree();
    data.regions.swap(1, 2);
    assert!(invalid(data).contains("strictly ascending"));
}

#[test]
fn a_map_without_geography_gets_one_root_region() {
    let map = plain_map();
    let geography = map.geography();
    assert_eq!(geography, &Geography::legacy(map.graph()));
    assert_eq!(geography.regions().len(), 1);
    assert_eq!(geography.regions()[0].parent, None);
    assert!(geography.terrains().is_empty());
    assert!(geography.edge_kinds().is_empty());
    assert!(geography.features().is_empty());
    assert!(geography.georef().is_none());
    for province in map.graph().provinces() {
        assert_eq!(geography.region_of(province.id), Some(RegionId(1)));
    }
}
