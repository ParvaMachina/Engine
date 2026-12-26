//! Synthetic maps: they bake cleanly, and a seed names one map on every platform.

use parva_det::hash_bytes;
use parva_map::{BakedMap, ProvinceId, ProvinceKind};
use parva_mapbake::{
    BakeOutput, BakeStats, MAX_PROVINCES, SynthError, bake, synth_source, validate,
};

/// Bakes a synthetic map and checks that the baker had nothing to say about it.
fn baked(provinces: u32, seed: u64) -> (BakeOutput, BakeStats) {
    let source = synth_source(provinces, seed).expect("the count is in range");
    let output = bake(&source).expect("a synthetic source bakes");
    assert_eq!(output.report.diagnostics, [], "{provinces}, seed {seed}");
    let stats = output.report.stats.clone().expect("a baked map");
    assert_eq!(stats.provinces, provinces);
    (output, stats)
}

/// The pinned map of `(provinces, seed 1)`: a change here changes every stress world.
fn pinned(provinces: u32, source_hash: u64, artifact_hash: u64) {
    let (output, stats) = baked(provinces, 1);
    let found = (stats.source_hash, hash_bytes(&output.artifact));
    assert_eq!(
        found,
        (source_hash, artifact_hash),
        "{provinces} provinces: found ({:#018x}, {:#018x})",
        found.0,
        found.1
    );
}

#[test]
fn a_thousand_provinces_bake_to_the_pinned_map() {
    pinned(1_000, 0x1085_06d8_fce0_7b4b, 0xb454_217e_9fa0_e330);
}

#[test]
fn thirty_thousand_provinces_bake_to_the_pinned_map() {
    pinned(30_000, 0xda02_45c1_4fc4_d028, 0xe5aa_cbc6_1f99_66e9);
}

#[test]
fn a_seed_names_one_map() {
    let (first, _) = baked(500, 9);
    let (again, _) = baked(500, 9);
    let (other, _) = baked(500, 10);
    assert_eq!(first.artifact, again.artifact);
    assert_ne!(first.artifact, other.artifact);
}

#[test]
fn every_small_count_bakes_without_a_finding() {
    for provinces in 1..=96 {
        for seed in 0..3 {
            baked(provinces, seed);
        }
    }
}

#[test]
fn a_map_has_water_mountains_terrain_and_regions_and_wraps() {
    let (output, stats) = baked(1_000, 3);
    assert_eq!(
        (stats.land, stats.water, stats.impassable),
        (672, 300, 28),
        "the shares are fixed"
    );
    assert_eq!(stats.terrains, 5);
    assert!(stats.regions > 2, "{stats:?}");

    let map = BakedMap::decode(&output.artifact).expect("the artifact decodes");
    let size = map.raster().size();
    let geography = map.geography();
    for province in map.graph().provinces() {
        assert!(geography.region_of(province.id).is_some());
        assert_eq!(
            geography.terrain_of(province.id).is_some(),
            province.kind != ProvinceKind::Water,
            "{}",
            province.key
        );
        assert!(
            !map.graph().edges_of(province.id).is_empty(),
            "{} is cut off",
            province.key
        );
    }
    // The first and last columns of the raster are neighbours.
    let crosses_the_seam = (0..size.height).any(|y| {
        let at = |x| map.raster().id_at(x, y);
        let (west, east) = (at(0), at(size.width - 1));
        west != east
            && west.is_some_and(|west| {
                map.graph()
                    .edges_of(ProvinceId(west))
                    .iter()
                    .any(|edge| Some(edge.to.0) == east)
            })
    });
    assert!(crosses_the_seam);
}

#[test]
fn every_province_is_one_region_of_the_raster() {
    let source = synth_source(5_000, 4).expect("in range");
    let ids: Vec<u16> = source
        .raster
        .values
        .iter()
        .map(|&id| u16::try_from(id).expect("a province id"))
        .collect();
    let split = validate::split_provinces(&ids, source.raster.width, source.raster.height);
    assert_eq!(split, []);
}

#[test]
fn the_province_count_is_bounded() {
    for provinces in [0, MAX_PROVINCES + 1, u32::MAX] {
        assert_eq!(
            synth_source(provinces, 1),
            Err(SynthError::ProvinceCount(provinces))
        );
    }
    let largest = synth_source(MAX_PROVINCES, 1).expect("the largest map");
    assert_eq!(largest.definitions.provinces.len(), MAX_PROVINCES as usize);
}
