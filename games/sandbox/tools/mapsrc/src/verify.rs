//! Checksums of the raw Natural Earth data.
//!
//! The raw data is not committed (ADR-020); it is downloaded from the URL below and must hash to
//! the pinned values before any byte of it is used.

use std::path::Path;

use sha2::{Digest, Sha256};

/// Where the raw data comes from.
pub const SOURCE_URL: &str =
    "https://naciscdn.org/naturalearth/10m/cultural/ne_10m_admin_1_states_provinces.zip";
/// File name of the downloaded archive inside the raw directory.
pub const ZIP_NAME: &str = "ne_10m_admin_1_states_provinces.zip";
/// SHA-256 of the archive.
pub const ZIP_SHA256: &str = "efc59726337323058f9446210adc96673179cd344e053666ee3d28cb58ba2b05";
/// Directory the archive is extracted to, inside the raw directory.
pub const EXTRACTED_DIR: &str = "ne_10m_admin_1_states_provinces";
/// SHA-256 of the extracted `.shp` (taken from the pinned archive).
pub const SHP_SHA256: &str = "c6f5c8b4b1320d9417033762419c6df1eb423989cd880fba78ea0b1e3522cbe4";
/// SHA-256 of the extracted `.dbf` (taken from the pinned archive).
pub const DBF_SHA256: &str = "445a8a9bea889634faf0af18081830df0b05b8471fc6af8dc42aecdd7a71bba1";

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn read_checked(path: &Path, expected: &str) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|error| format!("cannot read {path:?}: {error}"))?;
    let actual = sha256_hex(&bytes);
    if actual != expected {
        return Err(format!(
            "{path:?} does not match the pinned checksum\n  expected {expected}\n  found    {actual}\n  \
             download it again from {SOURCE_URL}"
        ));
    }
    Ok(bytes)
}

/// The verified bytes of the two extracted files the tool reads.
pub struct RawData {
    /// The `.shp` bytes.
    pub shp: Vec<u8>,
    /// The `.dbf` bytes.
    pub dbf: Vec<u8>,
    /// Whether the archive was present and verified too.
    pub archive_verified: bool,
}

/// Verifies and reads the raw data: the archive (when present) and the extracted `.shp`/`.dbf`.
pub fn load_verified(raw: &Path) -> Result<RawData, String> {
    let archive = raw.join(ZIP_NAME);
    let archive_verified = archive.exists();
    if archive_verified {
        read_checked(&archive, ZIP_SHA256)?;
    }
    let extracted = raw.join(EXTRACTED_DIR);
    let shp = read_checked(&extracted.join(format!("{EXTRACTED_DIR}.shp")), SHP_SHA256)?;
    let dbf = read_checked(&extracted.join(format!("{EXTRACTED_DIR}.dbf")), DBF_SHA256)?;
    Ok(RawData {
        shp,
        dbf,
        archive_verified,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_known_input() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn rejects_a_file_with_the_wrong_hash() {
        let dir = std::env::temp_dir().join(format!("mapsrc_verify_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let file = dir.join("data.bin");
        std::fs::write(&file, b"abc").expect("write");
        assert!(read_checked(&file, ZIP_SHA256).is_err());
        assert!(
            read_checked(
                &file,
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            )
            .is_ok()
        );
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }
}
