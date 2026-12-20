//! Minimal readers for the two Natural Earth files the tool needs: the polygon `.shp` and the
//! attribute `.dbf`. Only what the pinned data uses is supported; anything else is an error.

use std::collections::BTreeMap;

/// A polygon feature: rings in lon/lat degrees (outer rings and holes alike).
#[derive(Clone, Debug)]
pub struct Polygon {
    /// Rings of `[lon, lat]` points.
    pub rings: Vec<Vec<[f64; 2]>>,
}

/// Attribute values of one feature, trimmed, by field name.
pub type Attrs = BTreeMap<String, String>;

/// One feature: geometry plus attributes.
#[derive(Clone, Debug)]
pub struct Feature {
    /// The polygon; `None` for a null shape.
    pub polygon: Option<Polygon>,
    /// The wanted attribute fields.
    pub attrs: Attrs,
}

fn be_i32(data: &[u8], at: usize) -> Result<i32, String> {
    let bytes = data
        .get(at..at + 4)
        .ok_or_else(|| format!("shp: truncated at byte {at}"))?;
    Ok(i32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn le_i32(data: &[u8], at: usize) -> Result<i32, String> {
    let bytes = data
        .get(at..at + 4)
        .ok_or_else(|| format!("shp: truncated at byte {at}"))?;
    Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn le_f64(data: &[u8], at: usize) -> Result<f64, String> {
    let bytes = data
        .get(at..at + 8)
        .ok_or_else(|| format!("shp: truncated at byte {at}"))?;
    let mut array = [0u8; 8];
    array.copy_from_slice(bytes);
    Ok(f64::from_le_bytes(array))
}

fn count(value: i32, what: &str) -> Result<usize, String> {
    usize::try_from(value).map_err(|_| format!("shp: negative {what}"))
}

/// Reads the polygons of a `.shp` file, one entry per record (`None` for null shapes).
pub fn read_shp(data: &[u8]) -> Result<Vec<Option<Polygon>>, String> {
    if be_i32(data, 0)? != 9994 {
        return Err("shp: bad file code".to_owned());
    }
    if count(be_i32(data, 24)?, "file length")? * 2 != data.len() {
        return Err("shp: the declared file length does not match the file".to_owned());
    }
    if le_i32(data, 32)? != 5 {
        return Err("shp: the file does not hold polygons (shape type 5)".to_owned());
    }
    let mut out = Vec::new();
    let mut pos = 100usize;
    while pos < data.len() {
        let words = count(be_i32(data, pos + 4)?, "record length")?;
        let start = pos + 8;
        let end = start + words * 2;
        let content = data
            .get(start..end)
            .ok_or_else(|| "shp: a record runs past the end of the file".to_owned())?;
        out.push(read_polygon(content)?);
        pos = end;
    }
    Ok(out)
}

fn read_polygon(content: &[u8]) -> Result<Option<Polygon>, String> {
    match le_i32(content, 0)? {
        0 => return Ok(None),
        5 => {}
        other => return Err(format!("shp: unexpected shape type {other}")),
    }
    let part_count = count(le_i32(content, 36)?, "part count")?;
    let point_count = count(le_i32(content, 40)?, "point count")?;
    let points_at = part_count
        .checked_mul(4)
        .and_then(|parts| parts.checked_add(44))
        .ok_or_else(|| "shp: the part count is out of range".to_owned())?;
    // The counters come from the file: check them against the bytes that are there before
    // anything is allocated for them.
    let needed = point_count
        .checked_mul(16)
        .and_then(|points| points.checked_add(points_at))
        .ok_or_else(|| "shp: the point count is out of range".to_owned())?;
    if needed > content.len() {
        return Err("shp: a record declares more parts or points than it holds".to_owned());
    }
    let mut starts = Vec::with_capacity(part_count);
    for part in 0..part_count {
        starts.push(count(le_i32(content, 44 + part * 4)?, "part index")?);
    }
    let mut rings = Vec::with_capacity(part_count);
    for (part, &start) in starts.iter().enumerate() {
        let end = starts.get(part + 1).copied().unwrap_or(point_count);
        if start > end || end > point_count {
            return Err("shp: part indices are out of order".to_owned());
        }
        let mut ring = Vec::with_capacity(end - start);
        for point in start..end {
            let at = points_at + point * 16;
            ring.push([le_f64(content, at)?, le_f64(content, at + 8)?]);
        }
        rings.push(ring);
    }
    Ok(Some(Polygon { rings }))
}

/// Reads the wanted fields of a `.dbf` file, one entry per record (`None` for deleted records).
pub fn read_dbf(data: &[u8], wanted: &[&str]) -> Result<Vec<Option<Attrs>>, String> {
    let u16_at = |at: usize| -> Result<usize, String> {
        data.get(at..at + 2)
            .map(|b| usize::from(u16::from_le_bytes([b[0], b[1]])))
            .ok_or_else(|| "dbf: truncated header".to_owned())
    };
    let records = data
        .get(4..8)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
        .ok_or_else(|| "dbf: truncated header".to_owned())?;
    let header_len = u16_at(8)?;
    let record_len = u16_at(10)?;

    // Field descriptors: 32 bytes each from byte 32 up to the 0x0D terminator.
    let mut fields: Vec<(String, usize, usize)> = Vec::new();
    let mut at = 32usize;
    let mut offset = 1usize; // the deletion flag comes first
    while data.get(at).copied() != Some(0x0D) {
        let descriptor = data
            .get(at..at + 32)
            .ok_or_else(|| "dbf: truncated field descriptors".to_owned())?;
        let name = String::from_utf8_lossy(&descriptor[..11])
            .trim_end_matches('\0')
            .to_owned();
        let length = usize::from(descriptor[16]);
        fields.push((name, offset, length));
        offset += length;
        at += 32;
    }
    if offset != record_len {
        return Err("dbf: field lengths do not add up to the record length".to_owned());
    }
    for name in wanted {
        if !fields.iter().any(|(field, _, _)| field == name) {
            return Err(format!("dbf: the field `{name}` is missing"));
        }
    }

    // The record count comes from the file: check it against the bytes that are there before
    // anything is allocated for it.
    let table_end = records
        .checked_mul(record_len)
        .and_then(|bytes| bytes.checked_add(header_len))
        .ok_or_else(|| "dbf: the record count is out of range".to_owned())?;
    if table_end > data.len() {
        return Err("dbf: the header declares more records than the file holds".to_owned());
    }
    let mut out = Vec::with_capacity(records);
    for index in 0..records {
        let start = header_len + index * record_len;
        let record = data
            .get(start..start + record_len)
            .ok_or_else(|| "dbf: a record runs past the end of the file".to_owned())?;
        if record[0] == b'*' {
            out.push(None);
            continue;
        }
        let mut attrs = Attrs::new();
        for (name, offset, length) in &fields {
            if wanted.contains(&name.as_str()) {
                let text = String::from_utf8_lossy(&record[*offset..*offset + *length]);
                attrs.insert(
                    name.clone(),
                    text.trim_matches(|c: char| c == '\0' || c.is_whitespace())
                        .to_owned(),
                );
            }
        }
        out.push(Some(attrs));
    }
    Ok(out)
}

/// Joins shapes and attributes (the two files list the same features in the same order).
pub fn join(
    shapes: Vec<Option<Polygon>>,
    attrs: Vec<Option<Attrs>>,
) -> Result<Vec<Feature>, String> {
    if shapes.len() != attrs.len() {
        return Err(format!(
            "the shapefile has {} shapes but the table has {} rows",
            shapes.len(),
            attrs.len()
        ));
    }
    Ok(shapes
        .into_iter()
        .zip(attrs)
        .filter_map(|(polygon, attrs)| attrs.map(|attrs| Feature { polygon, attrs }))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn polygon_record(rings: &[&[[f64; 2]]]) -> Vec<u8> {
        let mut content = Vec::new();
        content.extend(5i32.to_le_bytes());
        for _ in 0..4 {
            content.extend(0f64.to_le_bytes());
        }
        let points: usize = rings.iter().map(|ring| ring.len()).sum();
        content.extend((rings.len() as i32).to_le_bytes());
        content.extend((points as i32).to_le_bytes());
        let mut start = 0i32;
        for ring in rings {
            content.extend(start.to_le_bytes());
            start += ring.len() as i32;
        }
        for ring in rings {
            for point in *ring {
                content.extend(point[0].to_le_bytes());
                content.extend(point[1].to_le_bytes());
            }
        }
        let mut record = Vec::new();
        record.extend(1i32.to_be_bytes());
        record.extend(((content.len() / 2) as i32).to_be_bytes());
        record.extend(content);
        record
    }

    fn shp(records: &[Vec<u8>]) -> Vec<u8> {
        let mut file = vec![0u8; 100];
        file[..4].copy_from_slice(&9994i32.to_be_bytes());
        file[32..36].copy_from_slice(&5i32.to_le_bytes());
        for record in records {
            file.extend(record);
        }
        let words = (file.len() / 2) as i32;
        file[24..28].copy_from_slice(&words.to_be_bytes());
        file
    }

    #[test]
    fn reads_a_two_ring_polygon() {
        let outer: &[[f64; 2]] = &[[0.0, 0.0], [0.0, 4.0], [4.0, 4.0], [4.0, 0.0], [0.0, 0.0]];
        let hole: &[[f64; 2]] = &[[1.0, 1.0], [2.0, 1.0], [2.0, 2.0], [1.0, 1.0]];
        let data = shp(&[polygon_record(&[outer, hole])]);
        let shapes = read_shp(&data).expect("valid file");
        let polygon = shapes[0].as_ref().expect("a polygon");
        assert_eq!(polygon.rings.len(), 2);
        assert_eq!(polygon.rings[0].len(), 5);
        assert_eq!(polygon.rings[1][2], [2.0, 2.0]);
    }

    #[test]
    fn huge_counters_are_an_error_not_an_allocation() {
        let outer: &[[f64; 2]] = &[[0.0, 0.0], [0.0, 4.0], [4.0, 4.0], [0.0, 0.0]];
        let mut data = shp(&[polygon_record(&[outer])]);
        // Record content starts at 108; part count is at +36, point count at +40.
        data[108 + 36..108 + 40].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(read_shp(&data).is_err());
        let mut data = shp(&[polygon_record(&[outer])]);
        data[108 + 40..108 + 44].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(read_shp(&data).is_err());

        let mut table = vec![0u8; 32];
        table[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        table[8..10].copy_from_slice(&65u16.to_le_bytes());
        table[10..12].copy_from_slice(&7u16.to_le_bytes());
        let mut descriptor = [0u8; 32];
        descriptor[..4].copy_from_slice(b"name");
        descriptor[16] = 6;
        table.extend(descriptor);
        table.push(0x0D);
        assert!(read_dbf(&table, &["name"]).is_err());
    }

    #[test]
    fn rejects_a_truncated_file() {
        let outer: &[[f64; 2]] = &[[0.0, 0.0], [0.0, 4.0], [4.0, 4.0], [0.0, 0.0]];
        let mut data = shp(&[polygon_record(&[outer])]);
        data.truncate(data.len() - 8);
        assert!(read_shp(&data).is_err());
    }

    #[test]
    fn reads_dbf_fields_and_skips_deleted_rows() {
        // One field `name` (length 6), two records, the second deleted.
        let mut data = vec![0u8; 32];
        data[4..8].copy_from_slice(&2u32.to_le_bytes());
        let header_len = 32 + 32 + 1;
        data[8..10].copy_from_slice(&(header_len as u16).to_le_bytes());
        data[10..12].copy_from_slice(&7u16.to_le_bytes());
        let mut descriptor = [0u8; 32];
        descriptor[..4].copy_from_slice(b"name");
        descriptor[11] = b'C';
        descriptor[16] = 6;
        data.extend(descriptor);
        data.push(0x0D);
        data.extend(b" Aa\0\0\0\0");
        data.extend(b"*Bb    ");
        let rows = read_dbf(&data, &["name"]).expect("valid table");
        assert_eq!(rows[0].as_ref().expect("row")["name"], "Aa");
        assert!(rows[1].is_none());
        assert!(read_dbf(&data, &["other"]).is_err());
    }
}
