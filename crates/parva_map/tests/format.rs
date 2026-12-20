//! Artifact reader: round trip, determinism and hostile input.

use parva_det::Fx;
use parva_map::{
    BakedMap, BorderPolyline, Borders, EdgeFlags, FormatError, IdRaster, Link, MapGraph, MapPos,
    MapSize, Province, ProvinceId, ProvinceKind,
};

fn sample() -> BakedMap {
    let size = MapSize::new(6, 2).unwrap();
    let raster = IdRaster::new(size, vec![1, 1, 1, 2, 2, 2, 1, 1, 1, 2, 2, 2]).unwrap();
    let province = |id: u16, key: &str, aabb: [i32; 4]| Province {
        id: ProvinceId(id),
        key: key.to_owned(),
        kind: ProvinceKind::Land,
        center: [aabb[0], 0],
        aabb,
        pixel_count: 6,
    };
    let provinces = vec![
        province(1, "west", [0, 0, 2, 1]),
        province(2, "east", [3, 0, 5, 1]),
    ];
    let link = Link {
        a: ProvinceId(1),
        b: ProvinceId(2),
        distance: Fx::from_int(3),
        flags: EdgeFlags::BORDER.union(EdgeFlags::LAND),
        border_length: 4,
    };
    let graph = MapGraph::from_links(provinces, &[link]).unwrap();
    let polyline = |start| BorderPolyline {
        a: ProvinceId(1),
        b: ProvinceId(2),
        start,
        len: 3,
    };
    let borders = Borders::new(
        vec![polyline(0), polyline(3)],
        vec![[3, 0], [3, 1], [3, 2], [0, 0], [0, 1], [0, 2]],
    )
    .unwrap();
    BakedMap::new(0xFEED, graph, borders, raster).unwrap()
}

fn refresh_crc(bytes: &mut [u8]) {
    let end = bytes.len() - 4;
    let crc = crc32fast::hash(&bytes[..end]);
    bytes[end..].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn round_trips_and_encodes_deterministically() {
    let map = sample();
    let bytes = map.encode().unwrap();
    assert_eq!(bytes, sample().encode().unwrap());
    let back = BakedMap::decode(&bytes).unwrap();
    assert_eq!(back, map);
    assert_eq!(back.source_hash(), 0xFEED);
    assert_eq!(back.graph().link_count(), 1);
    assert_eq!(back.pick(MapPos::from_pixels(4, 1)), Some(ProvinceId(2)));
    assert_eq!(back.pick(MapPos::from_pixels(-1, 0)), Some(ProvinceId(2)));
}

#[test]
fn every_truncation_is_an_error() {
    let bytes = sample().encode().unwrap();
    for length in 0..bytes.len() {
        assert!(
            BakedMap::decode(&bytes[..length]).is_err(),
            "prefix of {length} bytes decoded"
        );
    }
}

#[test]
fn every_single_byte_corruption_is_an_error() {
    let bytes = sample().encode().unwrap();
    for position in 0..bytes.len() {
        let mut broken = bytes.clone();
        broken[position] ^= 0xA5;
        assert!(
            BakedMap::decode(&broken).is_err(),
            "corrupting byte {position} went unnoticed"
        );
    }
}

#[test]
fn header_problems_have_specific_errors() {
    let bytes = sample().encode().unwrap();

    let mut magic = bytes.clone();
    magic[0] = b'X';
    assert_eq!(BakedMap::decode(&magic), Err(FormatError::BadMagic));

    let mut version = bytes.clone();
    version[4] = 9;
    assert!(matches!(
        BakedMap::decode(&version),
        Err(FormatError::UnsupportedVersion { found: 9, .. })
    ));

    let mut trailing = bytes.clone();
    trailing.extend_from_slice(&[0, 1]);
    assert_eq!(
        BakedMap::decode(&trailing),
        Err(FormatError::TrailingBytes(2))
    );

    let mut huge = bytes.clone();
    huge[14..18].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(BakedMap::decode(&huge), Err(FormatError::Truncated));

    assert_eq!(BakedMap::decode(&[]), Err(FormatError::Truncated));
    assert_eq!(BakedMap::decode(b"PMAP"), Err(FormatError::Truncated));
}

#[test]
fn a_valid_checksum_does_not_make_a_bad_body_acceptable() {
    // Corrupt each body byte but keep the checksum correct: the reader must reject or accept
    // cleanly, and must never panic or build a map that fails its own invariants.
    let bytes = sample().encode().unwrap();
    for position in 18..bytes.len() - 4 {
        for mask in [0x01u8, 0x80, 0xFF] {
            let mut broken = bytes.clone();
            broken[position] ^= mask;
            refresh_crc(&mut broken);
            if let Ok(map) = BakedMap::decode(&broken) {
                assert_eq!(map.encode().unwrap().len(), broken.len());
            }
        }
    }
}

#[test]
fn inconsistent_parts_are_rejected() {
    let map = sample();
    let size = map.size();

    // A province whose recorded pixel count disagrees with the raster.
    let mut provinces = map.graph().provinces().to_vec();
    provinces[0].pixel_count = 5;
    let graph = MapGraph::from_parts(
        provinces,
        map.graph().offsets().to_vec(),
        map.graph().edges().to_vec(),
    )
    .unwrap();
    assert!(matches!(
        BakedMap::new(0, graph, map.borders().clone(), map.raster().clone()),
        Err(FormatError::Invalid(_))
    ));

    // A raster pixel with an id that is not a province.
    let mut ids = map.raster().ids().to_vec();
    ids[0] = 9;
    let raster = IdRaster::new(size, ids).unwrap();
    assert!(matches!(
        BakedMap::new(0, map.graph().clone(), map.borders().clone(), raster),
        Err(FormatError::Invalid(_))
    ));

    // A polyline that names an unknown province.
    let stray = BorderPolyline {
        a: ProvinceId(1),
        b: ProvinceId(7),
        start: 0,
        len: 2,
    };
    let borders = Borders::new(vec![stray], vec![[0, 0], [0, 1]]).unwrap();
    assert!(matches!(
        BakedMap::new(0, map.graph().clone(), borders, map.raster().clone()),
        Err(FormatError::Invalid(_))
    ));
}
