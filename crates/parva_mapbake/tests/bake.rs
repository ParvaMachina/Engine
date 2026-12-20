//! Baker behaviour on the hand-written `tiny` source and on deliberately broken variants.

use std::path::{Path, PathBuf};

use parva_det::Fx;
use parva_map::{
    BakedMap, EdgeFlags, FeatureKind, FeatureMember, MapPos, Mobility, ProvinceId, RegionId,
    TerrainId, shortest_path,
};
use parva_mapbake::borders::{extract, pair_edge_counts};
use parva_mapbake::source::{
    LinkDef, LinkKind, MapSource, ProvinceDef, RasterMode, SourceRaster, decode_png,
    parse_geography,
};
use parva_mapbake::{BakeError, BakeReport, DiagCode, Severity, bake, bake_dir, validate};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tiny")
}

fn tiny() -> MapSource {
    MapSource::load_dir(&fixture_dir()).expect("the fixture loads")
}

fn baked(source: &MapSource) -> BakedMap {
    let output = bake(source).expect("the source bakes");
    BakedMap::decode(&output.artifact).expect("the artifact decodes")
}

fn rejection(source: &MapSource) -> BakeReport {
    match bake(source) {
        Err(BakeError::Rejected(report)) => {
            assert!(report.stats.is_none(), "a rejected bake has no statistics");
            assert!(report.error_count() > 0);
            report
        }
        other => panic!("expected a rejection, got {:?}", other.map(|o| o.report)),
    }
}

fn neighbours(map: &BakedMap, id: u16) -> Vec<u16> {
    map.graph()
        .edges_of(ProvinceId(id))
        .iter()
        .map(|edge| edge.to.0)
        .collect()
}

#[test]
fn tiny_bakes_with_the_expected_topology() {
    let output = bake(&tiny()).unwrap();
    let stats = output.report.stats.clone().unwrap();
    // Derived by hand from the raster in tests/fixtures/tiny/README.md.
    assert_eq!((stats.width, stats.height), (12, 6));
    assert_eq!(stats.provinces, 8);
    assert_eq!((stats.land, stats.water, stats.impassable), (5, 2, 1));
    assert_eq!(stats.border_links, 16);
    assert_eq!(stats.override_links, 2);
    assert_eq!(stats.links, 17); // 16 borders + the beta-gamma strait
    assert_eq!(stats.polylines, 16);
    assert_eq!(stats.unit_edges, 48);
    assert_eq!(output.report.error_count(), 0);
    assert_eq!(output.report.warning_count(), 0);

    let map = BakedMap::decode(&output.artifact).unwrap();
    assert_eq!(map.graph().link_count(), 17);
    assert_eq!(map.borders().polylines().len(), 16);
    assert_eq!(map.borders().segment_count(), 48);
    assert_eq!(map.source_hash(), stats.source_hash);

    assert_eq!(neighbours(&map, 1), vec![2, 4, 5, 6, 7]);
    assert_eq!(neighbours(&map, 2), vec![1, 3, 5, 7, 8]);
    assert_eq!(neighbours(&map, 3), vec![2, 4, 5, 7, 8]);
    assert_eq!(neighbours(&map, 6), vec![1]);
    assert_eq!(neighbours(&map, 8), vec![2, 3, 5, 7]);

    // The islet's border with alpha is one closed loop.
    let loop_index = map
        .borders()
        .polylines()
        .iter()
        .position(|p| (p.a, p.b) == (ProvinceId(1), ProvinceId(6)))
        .unwrap();
    let points = map.borders().points_of(loop_index).unwrap();
    assert_eq!(points.len(), 5);
    assert_eq!(points[0], points[4]);
}

#[test]
fn land_sea_split_and_link_flags() {
    let map = baked(&tiny());
    let graph = map.graph();
    let flags = |a: u16, b: u16| graph.edge(ProvinceId(a), ProvinceId(b)).unwrap().flags;

    let coastal: Vec<u16> = graph
        .provinces()
        .iter()
        .filter(|p| graph.is_coastal(p.id))
        .map(|p| p.id.0)
        .collect();
    assert_eq!(coastal, vec![1, 2, 3, 4]);

    assert!(flags(1, 4).contains(EdgeFlags::LAND.union(EdgeFlags::BORDER)));
    assert!(flags(1, 5).contains(EdgeFlags::COAST));
    assert!(flags(5, 8).contains(EdgeFlags::SEA));
    assert!(!flags(1, 7).contains(EdgeFlags::LAND));

    // The strait is a link without a shared border, with its override distance.
    let strait = graph.edge(ProvinceId(2), ProvinceId(3)).unwrap();
    assert!(
        strait
            .flags
            .contains(EdgeFlags::STRAIT.union(EdgeFlags::LAND))
    );
    assert!(!strait.flags.contains(EdgeFlags::BORDER));
    assert_eq!(strait.border_length, 0);
    assert_eq!(strait.distance, Fx::from_int(7));

    // The blocked override sits on a real border.
    assert!(flags(1, 2).contains(EdgeFlags::BLOCKED.union(EdgeFlags::BORDER)));
    assert!(!flags(1, 4).contains(EdgeFlags::BLOCKED));
}

#[test]
fn distances_and_centres_are_integers_and_wrap_aware() {
    let map = baked(&tiny());
    let graph = map.graph();
    let centre = |id: u16| graph.province(ProvinceId(id)).unwrap().center;
    assert_eq!(centre(1), [1, 2]);
    assert_eq!(centre(4), [11, 3]);

    // alpha (1, 2) and delta (11, 3) are neighbours across the seam: dx = -2, dy = 1.
    let across = graph.edge(ProvinceId(1), ProvinceId(4)).unwrap();
    assert_eq!(across.border_length, 4);
    assert_eq!(across.distance, Fx::from_raw(22_360)); // floor(sqrt(5) * 10^4)

    // Provinces that straddle nothing keep a plain bounding box.
    let alpha = graph.province(ProvinceId(1)).unwrap();
    assert_eq!(alpha.aabb, [0, 1, 2, 4]);
    assert_eq!(alpha.pixel_count, 11);
}

#[test]
fn routes_over_the_baked_graph_cross_the_seam_and_the_strait() {
    let map = baked(&tiny());
    let graph = map.graph();
    let route = |from: u16, to: u16, mobility| {
        shortest_path(graph, ProvinceId(from), ProvinceId(to), mobility)
            .map(|path| path.provinces.iter().map(|id| id.0).collect::<Vec<_>>())
    };
    // alpha-beta is blocked, so alpha reaches gamma only the long way: through delta across the seam.
    assert_eq!(route(1, 3, Mobility::Land), Some(vec![1, 4, 3]));
    // beta reaches gamma over the strait.
    assert_eq!(route(2, 3, Mobility::Land), Some(vec![2, 3]));
    assert_eq!(route(5, 8, Mobility::Sea), Some(vec![5, 8]));
    // The islet only touches alpha, and ice is never entered.
    assert_eq!(route(6, 3, Mobility::Land), Some(vec![6, 1, 4, 3]));
    assert_eq!(route(1, 7, Mobility::Any), None);

    // CPU picking, with the seam.
    assert_eq!(map.pick(MapPos::from_pixels(1, 3)), Some(ProvinceId(6)));
    assert_eq!(map.pick(MapPos::from_pixels(-1, 2)), Some(ProvinceId(4)));
    assert_eq!(map.pick(MapPos::from_pixels(0, 0)), Some(ProvinceId(5)));
}

#[test]
fn identical_input_gives_bit_equal_artifacts() {
    let first = bake(&tiny()).unwrap();
    let second = bake(&tiny()).unwrap();
    assert_eq!(first.artifact, second.artifact);

    // Reordering definitions and overrides changes nothing.
    let mut shuffled = tiny();
    shuffled.definitions.provinces.reverse();
    shuffled.overrides.links.reverse();
    assert_eq!(bake(&shuffled).unwrap().artifact, first.artifact);

    // The same source read through the directory entry point.
    assert_eq!(bake_dir(&fixture_dir()).unwrap().artifact, first.artifact);

    // Any change in the source changes the artifact.
    let mut changed = tiny();
    changed.overrides.links[0].distance = Some(8);
    assert_ne!(bake(&changed).unwrap().artifact, first.artifact);
}

fn def(id: u32, key: &str) -> ProvinceDef {
    ProvinceDef {
        id,
        key: key.to_owned(),
        kind: parva_mapbake::source::KindDef::Land,
        color: None,
        center: None,
    }
}

#[test]
fn undefined_id_is_rejected_with_its_position() {
    let mut source = tiny();
    source.raster.values[2 * 12 + 5] = 9; // (5, 2)
    let report = rejection(&source);
    assert!(report.has_code(DiagCode::UndefinedId));
    let message = &report.diagnostics[0].message;
    assert!(
        message.contains("id 9") && message.contains("(5, 2)"),
        "{message}"
    );
}

#[test]
fn orphan_province_is_rejected() {
    let mut source = tiny();
    source.definitions.provinces.push(def(9, "ghost"));
    let report = rejection(&source);
    assert!(report.has_code(DiagCode::OrphanProvince));
    assert!(report.to_string().contains("ghost"));
}

#[test]
fn broken_definitions_are_rejected() {
    type Mutation = Box<dyn Fn(&mut MapSource)>;
    let cases: Vec<(DiagCode, Mutation)> = vec![
        (
            DiagCode::DuplicateId,
            Box::new(|s| s.definitions.provinces.push(def(1, "again"))),
        ),
        (
            DiagCode::DuplicateKey,
            Box::new(|s| s.definitions.provinces.push(def(10, "alpha"))),
        ),
        (
            DiagCode::InvalidId,
            Box::new(|s| s.definitions.provinces.push(def(0, "zero"))),
        ),
        (
            DiagCode::InvalidId,
            Box::new(|s| s.definitions.provinces.push(def(70_000, "huge"))),
        ),
        (
            DiagCode::CenterOutOfRange,
            Box::new(|s| s.definitions.provinces[0].center = Some([99, 0])),
        ),
        (
            DiagCode::RasterSize,
            Box::new(|s| {
                s.raster = SourceRaster {
                    width: 2,
                    height: 1,
                    mode: RasterMode::Gray,
                    values: vec![1, 2],
                };
            }),
        ),
        (
            DiagCode::MissingColor,
            Box::new(|s| s.raster.mode = RasterMode::Rgb),
        ),
    ];
    for (code, mutate) in cases {
        let mut source = tiny();
        mutate(&mut source);
        let report = rejection(&source);
        assert!(report.has_code(code), "expected {code:?} in\n{report}");
    }
}

#[test]
fn broken_overrides_are_rejected() {
    let link = |a: &str, b: &str, kind, distance| LinkDef {
        a: a.to_owned(),
        b: b.to_owned(),
        kind,
        distance,
    };
    let cases = vec![
        (
            DiagCode::UnknownLinkProvince,
            link("alpha", "nowhere", LinkKind::Strait, None),
        ),
        (
            DiagCode::SelfLink,
            link("alpha", "alpha", LinkKind::Canal, None),
        ),
        (
            DiagCode::DuplicateLink,
            link("gamma", "beta", LinkKind::Strait, None),
        ),
        (
            DiagCode::InvalidLinkDistance,
            link("alpha", "gamma", LinkKind::Canal, Some(0)),
        ),
        // alpha and gamma share no border, so there is nothing to block.
        (
            DiagCode::BlockedNotAdjacent,
            link("alpha", "gamma", LinkKind::Blocked, None),
        ),
    ];
    for (code, link) in cases {
        let mut source = tiny();
        source.overrides.links.push(link);
        let report = rejection(&source);
        assert!(report.has_code(code), "expected {code:?} in\n{report}");
    }
}

#[test]
fn a_rejected_directory_produces_no_artifact() {
    let dir = std::env::temp_dir().join(format!("parva_mapbake_reject_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["provinces.jsonc", "adjacency_overrides.jsonc"] {
        std::fs::copy(fixture_dir().join(name), dir.join(name)).unwrap();
    }
    // An all-9 raster: every pixel is an undefined id.
    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, 12, 6);
        encoder.set_color(png::ColorType::Grayscale);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[9u8; 72])
            .unwrap();
    }
    std::fs::write(dir.join("provinces.png"), &png_bytes).unwrap();

    let result = bake_dir(&dir);
    std::fs::remove_dir_all(&dir).ok();
    match result {
        Err(BakeError::Rejected(report)) => {
            assert!(report.has_code(DiagCode::UndefinedId));
            assert!(report.has_code(DiagCode::OrphanProvince));
        }
        other => panic!("expected a rejection, got {:?}", other.map(|o| o.report)),
    }
}

#[test]
fn split_provinces_and_stray_centres_only_warn() {
    let mut source = tiny();
    // A second, detached region of gamma (id 3) on the ice row.
    source.raster.values[5 * 12] = 3;
    source.definitions.provinces[0].center = Some([0, 0]); // alpha's centre on the sea
    let output = bake(&source).unwrap();
    let warnings: Vec<_> = output
        .report
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Warning)
        .map(|d| d.code)
        .collect();
    assert_eq!(
        warnings,
        vec![DiagCode::CenterOutsideProvince, DiagCode::MultiComponent]
    );
    assert_eq!(output.report.error_count(), 0);
}

#[test]
fn rgb_rasters_resolve_through_the_colour_table() {
    let colours: [[u8; 3]; 3] = [[200, 0, 0], [0, 200, 0], [0, 0, 200]];
    let layout = [0usize, 0, 1, 1, 2, 2, 0, 0, 1, 1, 2, 2];
    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, 6, 2);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let data: Vec<u8> = layout.iter().flat_map(|&i| colours[i]).collect();
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&data)
            .unwrap();
    }
    let raster = decode_png(&png_bytes).unwrap();
    assert_eq!(raster.mode, RasterMode::Rgb);
    let mut source = MapSource {
        raster,
        definitions: parva_mapbake::source::Definitions::default(),
        overrides: parva_mapbake::source::Overrides::default(),
        geography: parva_mapbake::source::GeographyDef::default(),
    };
    for (index, colour) in colours.iter().enumerate() {
        let mut d = def(index as u32 + 1, &format!("p{index}"));
        d.color = Some(*colour);
        source.definitions.provinces.push(d);
    }
    let map = baked(&source);
    assert_eq!(neighbours(&map, 1), vec![2, 3]);
    assert_eq!(map.pick(MapPos::from_pixels(4, 1)), Some(ProvinceId(3)));

    // An unknown colour is reported as a colour.
    source.definitions.provinces.pop();
    let report = rejection(&source);
    assert!(report.to_string().contains("colour (0, 0, 200)"));
}

#[test]
fn unsupported_pngs_are_refused() {
    let mut png_bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png_bytes, 4, 4);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[0u8; 64])
            .unwrap();
    }
    assert!(decode_png(&png_bytes).is_err());
    assert!(decode_png(b"not a png").is_err());
}

#[test]
fn a_province_that_straddles_the_seam_has_continuous_borders() {
    // Province 2 occupies x = 4, 5, 0, 1 in the middle row, so its outline wraps around the seam.
    let (w, h) = (6u32, 3u32);
    let mut ids = vec![1u16; (w * h) as usize];
    for x in [4usize, 5, 0, 1] {
        ids[w as usize + x] = 2;
    }
    let borders = extract(&ids, w, h);
    assert_eq!(borders.polylines.len(), 1);
    assert_eq!(borders.unit_edges, 10);
    let points = &borders.points;
    assert_eq!(
        points.first(),
        points.last(),
        "the outline is one closed loop"
    );
    let (lo, hi) = points.iter().fold((i32::MAX, i32::MIN), |(lo, hi), p| {
        (lo.min(p[0]), hi.max(p[0]))
    });
    assert_eq!(hi - lo, 4, "the loop is four pixels wide");
    assert!(
        hi > w as i32 || lo < 0,
        "unwrapped x leaves 0..width across the seam"
    );
    assert!(validate::borders(&borders, &pair_edge_counts(&ids, w, h), w).is_empty());

    let source = MapSource {
        raster: SourceRaster {
            width: w,
            height: h,
            mode: RasterMode::Gray,
            values: ids.iter().map(|&id| u32::from(id)).collect(),
        },
        definitions: parva_mapbake::source::Definitions {
            provinces: vec![def(1, "ring"), def(2, "belt")],
        },
        overrides: parva_mapbake::source::Overrides::default(),
        geography: parva_mapbake::source::GeographyDef::default(),
    };
    let map = baked(&source);
    // The belt is one region across the seam: no split warning.
    assert_eq!(bake(&source).unwrap().report.warning_count(), 0);
    let belt = map.graph().province(ProvinceId(2)).unwrap();
    assert_eq!(belt.pixel_count, 4);
    assert!(
        belt.aabb[0] < 0 || belt.aabb[2] >= w as i32,
        "{:?}",
        belt.aabb
    );
}

#[test]
fn the_topology_check_catches_inconsistent_borders() {
    let source = tiny();
    let ids: Vec<u16> = source.raster.values.iter().map(|&v| v as u16).collect();
    let good = extract(&ids, 12, 6);
    let counts = pair_edge_counts(&ids, 12, 6);
    assert!(validate::borders(&good, &counts, 12).is_empty());

    // A polyline cut short leaves part of its border uncovered.
    let mut cut = good.clone();
    cut.polylines[0].len -= 1;
    let report = validate::borders(&cut, &counts, 12);
    assert!(!report.is_empty());
    assert!(report.iter().all(|d| d.code == DiagCode::BorderTopology));

    // A boundary chopped in two where nothing branches ends "in the middle of a boundary".
    let mut chopped = good.clone();
    let long = chopped
        .polylines
        .iter()
        .position(|p| p.len >= 4)
        .expect("the fixture has a long border");
    let original = chopped.polylines[long];
    chopped.polylines[long].len = 2;
    let mut tail = original;
    tail.start += 1;
    tail.len -= 1;
    chopped.polylines.push(tail);
    let report = validate::borders(&chopped, &counts, 12);
    assert!(
        report
            .iter()
            .any(|d| d.message.contains("ends in the middle")),
        "{report:?}"
    );

    // A dropped polyline leaves its provinces' border uncovered.
    let mut dropped = good.clone();
    dropped.polylines.pop();
    assert!(!validate::borders(&dropped, &counts, 12).is_empty());

    // A polyline between provinces that do not touch.
    let mut invented = good;
    invented.polylines[0].b = ProvinceId(3);
    invented.polylines[0].a = ProvinceId(1);
    assert!(!validate::borders(&invented, &counts, 12).is_empty());
}

#[test]
fn a_definitions_file_that_is_not_utf8_is_refused() {
    let dir = std::env::temp_dir().join(format!("parva_mapbake_latin_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(
        fixture_dir().join("provinces.png"),
        dir.join("provinces.png"),
    )
    .unwrap();
    // "İzmir" saved as Windows-1254: the first byte (0xDD) is not valid UTF-8.
    let mut definitions = br#"{ "provinces": [ { "id": 1, "key": ""#.to_vec();
    definitions.extend_from_slice(&[0xDD, b'z', b'm', b'i', b'r']);
    definitions.extend_from_slice(br#"", "kind": "land" } ] }"#);
    std::fs::write(dir.join("provinces.jsonc"), &definitions).unwrap();

    let result = bake_dir(&dir);
    std::fs::remove_dir_all(&dir).ok();
    match result {
        Err(BakeError::Source(error)) => {
            let message = error.to_string();
            assert!(
                message.contains("provinces.jsonc") && message.contains("UTF-8"),
                "{message}"
            );
        }
        other => panic!("expected a source error, got {:?}", other.map(|o| o.report)),
    }
}

#[test]
fn warnings_are_summarised_like_errors() {
    // 30 provinces, each split into two regions by a separator row: 30 split warnings.
    let count = 30u32;
    let (w, h) = (count + 1, 3u32);
    let mut values = Vec::new();
    for row in 0..h {
        for x in 0..w {
            values.push(if row == 1 || x == count {
                count + 1
            } else {
                x + 1
            });
        }
    }
    let source = MapSource {
        raster: SourceRaster {
            width: w,
            height: h,
            mode: RasterMode::Gray,
            values,
        },
        definitions: parva_mapbake::source::Definitions {
            provinces: (1..=count + 1)
                .map(|id| def(id, &format!("p{id}")))
                .collect(),
        },
        overrides: parva_mapbake::source::Overrides::default(),
        geography: parva_mapbake::source::GeographyDef::default(),
    };
    let output = bake(&source).unwrap();
    let split = output
        .report
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::MultiComponent)
        .count();
    assert_eq!(
        split,
        validate::LIST_LIMIT + 1,
        "20 listed plus one summary line"
    );
    assert!(
        output
            .report
            .diagnostics
            .last()
            .unwrap()
            .message
            .contains("10 more")
    );
}

// --- geography: regions, terrain, typed edges, features, georeference ------------------

/// Four regions over `tiny`: `continent` holds `west` and `east`; `waters` is a root of its own.
const GEOGRAPHY: &str = r#"{
  "regions": [
    { "key": "waters" },
    { "key": "east", "parent": "continent" },
    { "key": "continent" },
    { "key": "west", "parent": "continent" },
  ],
  "provinces": [
    { "province": "alpha", "region": "west", "terrain": "plains" },
    { "province": "delta", "region": "west", "terrain": "plains" },
    { "province": "islet", "region": "west" },
    { "province": "beta", "region": "east", "terrain": "hills" },
    { "province": "gamma", "region": "east", "terrain": "hills" },
    { "province": "ice", "region": "east" },
    { "province": "north_sea", "region": "waters" },
    { "province": "channel", "region": "waters" },
  ],
  "terrains": [
    { "key": "plains", "attrs": { "movement_cost": 1, "defense": 0 } },
    { "key": "hills", "attrs": { "movement_cost": 2, "defense": 2 } },
  ],
  "edge_kinds": [ { "key": "river_crossing", "attrs": { "attack_penalty": -20 } } ],
  "edges": [ { "a": "delta", "b": "alpha", "kind": "river_crossing" } ],
  "features": [
    { "key": "great_river", "kind": "river", "provinces": ["alpha"], "edges": [["delta", "alpha"]] },
    { "key": "channel_strait", "kind": "strait", "edges": [["beta", "gamma"]] },
  ],
  "georef": { "origin_microdeg": [-10000000, 50000000], "microdeg_per_px": [1000, -1000],
              "projection": "equirectangular" },
}"#;

fn with_geography(text: &str) -> MapSource {
    let mut source = tiny();
    source.geography = parse_geography(text).expect("the geography parses");
    source
}

fn geography_mutated(edit: impl Fn(&str) -> String) -> BakeReport {
    rejection(&with_geography(&edit(GEOGRAPHY)))
}

#[test]
fn geography_bakes_and_reads_back_unchanged() {
    let source = with_geography(GEOGRAPHY);
    let output = bake(&source).expect("the geography bakes");
    assert_eq!(output.report.error_count(), 0);
    let stats = output.report.stats.clone().unwrap();
    assert_eq!(
        (
            stats.regions,
            stats.terrains,
            stats.edge_kinds,
            stats.typed_edges,
            stats.features
        ),
        (4, 2, 1, 1, 2)
    );

    let map = BakedMap::decode(&output.artifact).unwrap();
    let geography = map.geography();
    // The artifact is the same bytes when written again from what was read.
    assert_eq!(map.encode().unwrap(), output.artifact);

    // Regions: ids follow key order; levels are depths.
    let key = |id: u16| geography.region(RegionId(id)).unwrap().key.as_str();
    assert_eq!(
        (key(1), key(2), key(3), key(4)),
        ("continent", "east", "waters", "west")
    );
    assert_eq!(
        geography.region(RegionId(2)).unwrap().parent,
        Some(RegionId(1))
    );
    assert_eq!(geography.region(RegionId(2)).unwrap().level, 1);
    assert_eq!(geography.region(RegionId(3)).unwrap().level, 0);

    // Every province has exactly one leaf region, and the tree answers for its ancestors.
    for province in map.graph().provinces() {
        let leaf = geography
            .region_of(province.id)
            .expect("every province has a region");
        assert!(
            geography.is_leaf(leaf),
            "{} sits in a non-leaf",
            province.key
        );
    }
    let region_of = |id: u16| geography.region_of(ProvinceId(id)).map(|r| r.0);
    assert_eq!(region_of(1), Some(4), "alpha is in west");
    assert_eq!(region_of(2), Some(2), "beta is in east");
    assert_eq!(region_of(5), Some(3), "north_sea is in waters");
    assert_eq!(
        geography
            .provinces_in(RegionId(1))
            .iter()
            .map(|p| p.0)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 6, 7]
    );

    // Terrain.
    let alpha = geography.terrain_of(ProvinceId(1)).unwrap();
    assert_eq!(
        (
            alpha.key.as_str(),
            alpha.attr("movement_cost"),
            alpha.attr("defense")
        ),
        ("plains", Some(1), Some(0))
    );
    assert_eq!(
        geography.terrain_of(ProvinceId(2)).unwrap().id,
        TerrainId(1)
    );
    assert!(geography.terrain_of(ProvinceId(5)).is_none());

    // The typed edge reads the same from both ends; the graph's own flags are untouched.
    let river = geography
        .edge_kind_between(ProvinceId(4), ProvinceId(1))
        .unwrap();
    assert_eq!(
        (river.key.as_str(), river.attr("attack_penalty")),
        ("river_crossing", Some(-20))
    );
    assert!(
        geography
            .edge_kind_between(ProvinceId(1), ProvinceId(2))
            .is_none()
    );
    assert!(
        map.graph()
            .edge(ProvinceId(1), ProvinceId(4))
            .unwrap()
            .flags
            .contains(EdgeFlags::LAND)
    );

    // Features.
    let features: Vec<_> = geography
        .features()
        .iter()
        .map(|f| (f.key.as_str(), f.kind))
        .collect();
    assert_eq!(
        features,
        vec![
            ("channel_strait", FeatureKind::Strait),
            ("great_river", FeatureKind::River)
        ]
    );
    assert_eq!(
        geography.features()[1].members,
        vec![
            FeatureMember::Province(ProvinceId(1)),
            FeatureMember::Edge(ProvinceId(1), ProvinceId(4))
        ]
    );

    // Georeference.
    let georef = geography.georef().unwrap();
    assert_eq!(
        georef.to_microdeg(MapPos::from_pixels(3, 2)),
        [-9_997_000, 49_998_000]
    );

    // Nothing the simulation reads about the graph changed.
    assert_eq!(map.graph(), baked(&tiny()).graph());
}

#[test]
fn geography_does_not_depend_on_the_order_of_the_source() {
    let first = bake(&with_geography(GEOGRAPHY)).unwrap().artifact;
    let mut shuffled = with_geography(GEOGRAPHY);
    let g = &mut shuffled.geography;
    g.regions.reverse();
    g.provinces.reverse();
    g.terrains.reverse();
    g.features.reverse();
    g.edges.reverse();
    for feature in &mut g.features {
        feature.edges.reverse();
        feature.provinces.reverse();
    }
    assert_eq!(bake(&shuffled).unwrap().artifact, first);
    // The geography is part of the source hash; a source without it keeps its old one.
    assert_ne!(
        parva_mapbake::source_hash(&with_geography(GEOGRAPHY)),
        parva_mapbake::source_hash(&tiny())
    );
    assert_eq!(parva_mapbake::source_hash(&tiny()), 0xbdae_2432_d489_2fb7);
}

#[test]
fn a_source_without_geography_bakes_one_root_region() {
    let map = baked(&tiny());
    let geography = map.geography();
    assert_eq!(geography.regions().len(), 1);
    assert_eq!(geography.regions()[0].key, "world");
    assert!(geography.terrains().is_empty() && geography.edge_kinds().is_empty());
    assert!(geography.features().is_empty() && geography.georef().is_none());
    for province in map.graph().provinces() {
        assert_eq!(geography.region_of(province.id), Some(RegionId(1)));
    }
    let stats = bake(&tiny()).unwrap().report.stats.unwrap();
    assert_eq!((stats.regions, stats.terrains, stats.features), (1, 0, 0));
}

#[test]
fn terrain_only_geography_keeps_the_default_region() {
    let source = with_geography(
        r#"{ "provinces": [{ "province": "alpha", "terrain": "hills" }],
             "terrains": [{ "key": "hills" }] }"#,
    );
    let map = baked(&source);
    assert_eq!(map.geography().regions().len(), 1);
    assert_eq!(
        map.geography().terrain_of(ProvinceId(1)).unwrap().key,
        "hills"
    );
}

#[test]
fn a_province_without_a_region_is_an_error() {
    let report =
        geography_mutated(|text| text.replace(r#"{ "province": "ice", "region": "east" },"#, ""));
    assert!(report.has_code(DiagCode::ProvinceWithoutRegion));
    assert!(report.to_string().contains("`ice` belongs to no region"));
    assert_eq!(report.error_count(), 1, "{report}");
}

#[test]
fn a_province_in_a_region_with_children_is_an_error() {
    let report = geography_mutated(|text| {
        text.replace(
            r#""province": "ice", "region": "east""#,
            r#""province": "ice", "region": "continent""#,
        )
    });
    assert!(report.has_code(DiagCode::RegionNotLeaf), "{report}");
}

#[test]
fn a_region_cycle_is_an_error() {
    let report = geography_mutated(|text| {
        text.replace(
            r#"{ "key": "continent" },"#,
            r#"{ "key": "continent", "parent": "west" },"#,
        )
    });
    assert!(report.has_code(DiagCode::RegionCycle), "{report}");
    let cycles = report
        .diagnostics
        .iter()
        .filter(|d| d.code == DiagCode::RegionCycle)
        .count();
    assert_eq!(cycles, 1, "one report per cycle:\n{report}");

    // A region that is its own parent.
    let report = geography_mutated(|text| {
        text.replace(
            r#"{ "key": "waters" },"#,
            r#"{ "key": "waters", "parent": "waters" },"#,
        )
    });
    assert!(report.has_code(DiagCode::RegionCycle), "{report}");
}

#[test]
fn a_region_nested_too_deep_is_an_error() {
    let mut source = with_geography(GEOGRAPHY);
    for index in 0..256 {
        let parent = if index == 0 {
            "west".to_owned()
        } else {
            format!("deep{}", index - 1)
        };
        source
            .geography
            .regions
            .push(parva_mapbake::source::RegionDef {
                key: format!("deep{index}"),
                parent: Some(parent),
            });
    }
    let report = rejection(&source);
    assert!(report.has_code(DiagCode::RegionTooDeep), "{report}");
}

#[test]
fn bad_references_are_errors() {
    type Case = (DiagCode, &'static str, &'static str);
    let cases: [Case; 9] = [
        (
            DiagCode::UnknownRegionParent,
            r#""parent": "continent""#,
            r#""parent": "atlantis""#,
        ),
        (
            DiagCode::UnknownGeographyRef,
            r#""region": "waters" }"#,
            r#""region": "mars" }"#,
        ),
        (
            DiagCode::UnknownGeographyRef,
            r#""terrain": "hills" },
    { "province": "gamma""#,
            r#""terrain": "swamp" },
    { "province": "gamma""#,
        ),
        (
            DiagCode::UnknownGeographyRef,
            r#""province": "channel""#,
            r#""province": "nowhere""#,
        ),
        (
            DiagCode::UnknownGeographyRef,
            r#""kind": "river_crossing" }"#,
            r#""kind": "ford" }"#,
        ),
        (
            DiagCode::DuplicateAssignment,
            r#"{ "province": "islet", "region": "west" },"#,
            r#"{ "province": "islet", "region": "west" }, { "province": "islet", "region": "west" },"#,
        ),
        (
            DiagCode::EdgeNotLinked,
            r#""edges": [["beta", "gamma"]]"#,
            r#""edges": [["beta", "islet"]]"#,
        ),
        (
            DiagCode::EdgeNotLinked,
            r#""a": "delta", "b": "alpha""#,
            r#""a": "islet", "b": "gamma""#,
        ),
        (
            DiagCode::GeographyKey,
            r#"{ "key": "plains","#,
            r#"{ "key": "hills","#,
        ),
    ];
    for (code, from, to) in cases {
        assert!(GEOGRAPHY.contains(from), "the fixture has no `{from}`");
        let report = geography_mutated(|text| text.replacen(from, to, 1));
        assert!(report.has_code(code), "expected {code:?} in\n{report}");
    }
}

#[test]
fn bad_records_are_errors() {
    // A feature with nothing in it.
    let report =
        geography_mutated(|text| text.replace(r#""edges": [["beta", "gamma"]]"#, r#""edges": []"#));
    assert!(report.has_code(DiagCode::EmptyFeature), "{report}");

    // Too many attributes on one terrain.
    let mut source = with_geography(GEOGRAPHY);
    for index in 0..65 {
        source.geography.terrains[0]
            .attrs
            .insert(format!("a{index:02}"), 1);
    }
    assert!(rejection(&source).has_code(DiagCode::InvalidAttrs));

    // An empty attribute name.
    let mut source = with_geography(GEOGRAPHY);
    source.geography.edge_kinds[0]
        .attrs
        .insert(String::new(), 1);
    assert!(rejection(&source).has_code(DiagCode::InvalidAttrs));

    // An empty region key.
    let mut source = with_geography(GEOGRAPHY);
    source
        .geography
        .regions
        .push(parva_mapbake::source::RegionDef {
            key: String::new(),
            parent: None,
        });
    assert!(rejection(&source).has_code(DiagCode::GeographyKey));

    // A zero pixel size and a bad projection label.
    let report = geography_mutated(|text| text.replace("[1000, -1000]", "[0, -1000]"));
    assert!(report.has_code(DiagCode::InvalidGeoref), "{report}");
    let report = geography_mutated(|text| text.replace("equirectangular", "Mercator!"));
    assert!(report.has_code(DiagCode::InvalidGeoref), "{report}");
}

#[test]
fn a_geography_file_in_the_source_directory_is_read() {
    let dir = std::env::temp_dir().join(format!("parva_mapbake_geography_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in [
        "provinces.png",
        "provinces.jsonc",
        "adjacency_overrides.jsonc",
    ] {
        std::fs::copy(fixture_dir().join(name), dir.join(name)).unwrap();
    }
    std::fs::write(dir.join("geography.jsonc"), GEOGRAPHY).unwrap();
    let from_dir = bake_dir(&dir);
    std::fs::write(
        dir.join("geography.jsonc"),
        r#"{ "regions": [ { "key": "x" } ] }"#,
    )
    .unwrap();
    let missing_regions = bake_dir(&dir);
    std::fs::remove_dir_all(&dir).ok();

    assert_eq!(
        from_dir.unwrap().artifact,
        bake(&with_geography(GEOGRAPHY)).unwrap().artifact
    );
    match missing_regions {
        Err(BakeError::Rejected(report)) => {
            // Eight provinces, none of them in the one declared region.
            assert_eq!(report.error_count(), 8);
            assert!(report.has_code(DiagCode::ProvinceWithoutRegion));
            assert!(report.stats.is_none(), "a rejected bake has no statistics");
        }
        other => panic!("expected a rejection, got {:?}", other.map(|o| o.report)),
    }
}

#[test]
fn more_records_than_ids_is_a_diagnostic_not_a_format_error() {
    let mut source = with_geography(GEOGRAPHY);
    source.geography.terrains = (0..65_536)
        .map(|index| parva_mapbake::source::RecordDef {
            key: format!("t{index}"),
            attrs: Default::default(),
        })
        .collect();
    source
        .geography
        .provinces
        .iter_mut()
        .for_each(|p| p.terrain = None);
    let report = rejection(&source);
    assert!(report.has_code(DiagCode::GeographyKey), "{report}");
    assert!(report.to_string().contains("at most 65535"), "{report}");
}
