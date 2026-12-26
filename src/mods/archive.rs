//! Shared limits for ZIP inspection; never extracts archive paths to disk.
use super::zip_budget::{self, MAX_NAMES_TOTAL, MAX_NAME_BYTES};
use crate::platform::files;
use std::{fs, io::Read, path::Path};

pub(crate) const MAX_METADATA_BYTES: usize = 64 * 1024;
pub(crate) const MAX_PREVIEW_BYTES: usize = 16 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024 * 1024;
pub(crate) type Archive = zip::ZipArchive<zip_budget::ArchiveReader>;

fn safe_entry_name(name: &str) -> bool {
    let name = name.strip_suffix('/').unwrap_or(name);
    !name.is_empty()
        && name.len() <= MAX_NAME_BYTES
        && !name.contains(['\\', '\0', ':'])
        && name
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

pub(crate) fn open(path: &Path) -> Result<Archive, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !files::is_plain_file(&meta) || meta.len() > MAX_ARCHIVE_BYTES {
        return Err("Archive is not a regular file or exceeds 16 GiB".into());
    }
    #[cfg(not(target_os = "windows"))]
    let before = files::FileStamp::from_metadata(&meta).map_err(|e| e.to_string())?;
    #[cfg(target_os = "windows")]
    let before = files::FileStamp::at(path).map_err(|e| e.to_string())?;
    let file = files::open_plain_file(path).map_err(|e| e.to_string())?;
    let opened = file.metadata().map_err(|e| e.to_string())?;
    #[cfg(not(target_os = "windows"))]
    let stamp = files::FileStamp::from_metadata(&opened).map_err(|e| e.to_string())?;
    #[cfg(target_os = "windows")]
    let stamp = files::FileStamp::from_file(&file).map_err(|e| e.to_string())?;
    if opened.len() > MAX_ARCHIVE_BYTES {
        return Err("Archive exceeds 16 GiB".into());
    }
    if before != stamp {
        return Err("Archive changed while opening; refresh the library".into());
    }
    let mut archive = zip_budget::open(file, opened.len())?;
    let mut total = 0usize;
    for i in 0..archive.len() {
        let entry = archive.by_index_data(i).map_err(|e| e.to_string())?;
        let name = entry.name().map_err(|e| e.to_string())?;
        if entry.is_symlink() || entry.encrypted() {
            return Err("ZIP symlink or encrypted entry is unsupported".into());
        }
        if !safe_entry_name(&name) {
            return Err("Unsafe or oversized ZIP entry name".into());
        }
        total = total.saturating_add(name.len());
        if total > MAX_NAMES_TOTAL {
            return Err("Archive entry names exceed budget".into());
        }
    }
    if archive
        .has_overlapping_entries()
        .map_err(|e| e.to_string())?
    {
        return Err("ZIP entries overlap or extend into the central directory".into());
    }
    // Validate listed local headers; this does not search gaps for unlisted entries.
    for i in 0..archive.len() {
        let options = zip::ZipReadOptions::new().enforce_header_consistency(true);
        archive
            .by_index_with_options(i, options)
            .map_err(|e| format!("Entry {i}: {e}"))?;
    }
    if files::FileStamp::at(path).map_err(|e| e.to_string())? != stamp {
        return Err("Archive changed during inspection; refresh the library".into());
    }
    Ok(archive)
}

pub(crate) fn read_limited(reader: impl Read, max: usize) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    reader
        .take(max as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() > max {
        return Err("ZIP entry exceeds read budget".into());
    }
    Ok(buf)
}

/// Optional full payload check: streaming CRC and size validation, never extract.
/// The caller must supply a process-level timeout for a hard wall-clock limit.
pub(crate) fn verify_payloads(path: &Path) -> Result<(usize, u64), String> {
    const MAX_ENTRY: u64 = 8 * 1024 * 1024 * 1024;
    const MAX_TOTAL: u64 = 32 * 1024 * 1024 * 1024;
    let stamp = files::FileStamp::at(path).map_err(|e| e.to_string())?;
    let mut archive = open(path)?;
    let mut declared = 0u64;
    for i in 0..archive.len() {
        let entry = archive.by_index_data(i).map_err(|e| e.to_string())?;
        declared = declared
            .checked_add(entry.size())
            .ok_or("Expanded ZIP size overflow")?;
        if entry.size() > MAX_ENTRY || declared > MAX_TOTAL {
            return Err("Full verification expanded byte budget exceeded".into());
        }
    }
    let mut total = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    for i in 0..archive.len() {
        let options = zip::ZipReadOptions::new().enforce_header_consistency(true);
        let mut entry = archive
            .by_index_with_options(i, options)
            .map_err(|e| format!("Entry {i}: {e}"))?;
        let expected = entry.size();
        let mut bytes = 0u64;
        loop {
            let n = entry
                .read(&mut buffer)
                .map_err(|e| format!("Entry {i}: {e}"))?;
            if n == 0 {
                break;
            } // EOF is essential for the upstream CRC check.
            bytes += n as u64;
            total += n as u64;
            if bytes > expected || bytes > MAX_ENTRY || total > MAX_TOTAL {
                return Err("Full verification actual byte budget exceeded".into());
            }
        }
        if bytes != expected {
            return Err(format!(
                "Entry {i}: decoded size differs from central directory"
            ));
        }
    }
    if files::FileStamp::at(path).map_err(|e| e.to_string())? != stamp {
        return Err("ZIP changed during full verification".into());
    }
    Ok((archive.len(), total))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_path_traversal_and_absolute_names() {
        for name in [
            "../outside",
            "/absolute",
            "C:/file",
            "a/../b",
            "a\\b",
            "a//b",
            "a/./b",
            "",
        ] {
            assert!(!safe_entry_name(name), "{name}");
        }
        assert!(safe_entry_name("vehicles/машина/info.json"));
        assert!(safe_entry_name("levels/akagi/"));
    }
    #[test]
    fn bounded_reader_rejects_instead_of_truncating() {
        assert_eq!(read_limited(&b"abc"[..], 3).unwrap(), b"abc");
        assert!(read_limited(&b"abcd"[..], 3).is_err());
    }
    #[test]
    fn real_zip_entry_with_traversal_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bad.zip");
        fs::write(&path, fixtures::TRAVERSAL).unwrap();
        assert!(open(&path).is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }
    #[test]
    fn payload_check_detects_crc_mismatch_outside_metadata() {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("resource.zip");
        let mut writer = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        writer
            .start_file(
                "ordinary-resource.txt",
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(b"ordinary payload").unwrap();
        drop(writer.finish().unwrap());
        assert_eq!(verify_payloads(&path).unwrap(), (1, 16));
        let mut data = fs::read(&path).unwrap();
        let offset = data
            .windows(16)
            .position(|b| b == b"ordinary payload")
            .unwrap();
        data[offset] ^= 1;
        fs::write(&path, &data).unwrap();
        assert!(open(&path).is_ok());
        assert!(verify_payloads(&path).is_err());
    }
    #[test]
    fn rejects_disagreement_between_local_and_central_names() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("different.zip");
        let mut bytes = fixtures::VALID_PREVIEW.to_vec();
        bytes[30] = b'x';
        fs::write(&path, bytes).unwrap();
        assert!(open(&path).is_err());
    }
    #[test]
    fn invalid_zip_is_rejected() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bad.zip");
        fs::write(&path, b"not a zip").unwrap();
        assert!(open(&path).is_err());
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    pub(crate) const VALID_PREVIEW: &[u8] = &[
        80, 75, 3, 4, 20, 0, 0, 0, 8, 0, 198, 149, 138, 93, 225, 86, 46, 119, 130, 0, 0, 0, 69, 8,
        0, 0, 25, 0, 0, 0, 118, 101, 104, 105, 99, 108, 101, 115, 47, 100, 101, 109, 111, 47, 100,
        101, 102, 97, 117, 108, 116, 46, 112, 110, 103, 235, 12, 240, 115, 231, 229, 146, 226, 98,
        96, 96, 224, 245, 244, 112, 9, 98, 96, 96, 86, 96, 96, 96, 60, 196, 193, 4, 20, 153, 193,
        104, 53, 159, 129, 129, 131, 199, 211, 197, 49, 164, 98, 206, 219, 107, 142, 188, 7, 20,
        24, 14, 56, 56, 112, 204, 10, 104, 250, 255, 220, 199, 68, 49, 242, 157, 200, 151, 155, 59,
        207, 203, 50, 48, 148, 92, 123, 205, 192, 208, 176, 223, 48, 130, 129, 193, 176, 153, 149,
        65, 192, 120, 148, 49, 202, 24, 101, 140, 50, 70, 25, 163, 140, 81, 198, 112, 97, 252, 102,
        184, 247, 143, 37, 129, 115, 159, 119, 33, 176, 121, 192, 224, 233, 234, 231, 178, 206, 41,
        161, 9, 0, 80, 75, 1, 2, 20, 3, 20, 0, 0, 0, 8, 0, 198, 149, 138, 93, 225, 86, 46, 119,
        130, 0, 0, 0, 69, 8, 0, 0, 25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 1, 0, 0, 0, 0, 118,
        101, 104, 105, 99, 108, 101, 115, 47, 100, 101, 109, 111, 47, 100, 101, 102, 97, 117, 108,
        116, 46, 112, 110, 103, 80, 75, 5, 6, 0, 0, 0, 0, 1, 0, 1, 0, 71, 0, 0, 0, 185, 0, 0, 0, 0,
        0,
    ];
    pub(crate) const LARGE_PREVIEW: &[u8] = &[
        80, 75, 3, 4, 20, 0, 0, 0, 8, 0, 198, 149, 138, 93, 139, 108, 113, 41, 61, 0, 0, 0, 66, 0,
        0, 0, 25, 0, 0, 0, 118, 101, 104, 105, 99, 108, 101, 115, 47, 100, 101, 109, 111, 47, 100,
        101, 102, 97, 117, 108, 116, 46, 112, 110, 103, 235, 12, 240, 115, 231, 229, 146, 226, 98,
        96, 96, 224, 245, 244, 112, 9, 98, 96, 56, 28, 0, 194, 28, 76, 64, 145, 35, 103, 87, 205,
        5, 82, 156, 158, 46, 142, 33, 21, 115, 146, 129, 76, 70, 6, 198, 184, 255, 181, 63, 129,
        44, 6, 79, 87, 63, 151, 117, 78, 9, 77, 0, 80, 75, 1, 2, 20, 3, 20, 0, 0, 0, 8, 0, 198,
        149, 138, 93, 139, 108, 113, 41, 61, 0, 0, 0, 66, 0, 0, 0, 25, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 128, 1, 0, 0, 0, 0, 118, 101, 104, 105, 99, 108, 101, 115, 47, 100, 101, 109, 111,
        47, 100, 101, 102, 97, 117, 108, 116, 46, 112, 110, 103, 80, 75, 5, 6, 0, 0, 0, 0, 1, 0, 1,
        0, 71, 0, 0, 0, 116, 0, 0, 0, 0, 0,
    ];
    pub(crate) const TRAVERSAL: &[u8] = &[
        80, 75, 3, 4, 20, 0, 0, 0, 8, 0, 198, 149, 138, 93, 238, 64, 229, 5, 9, 0, 0, 0, 7, 0, 0,
        0, 13, 0, 0, 0, 46, 46, 47, 101, 115, 99, 97, 112, 101, 46, 116, 120, 116, 75, 203, 172,
        40, 41, 45, 74, 5, 0, 80, 75, 1, 2, 20, 3, 20, 0, 0, 0, 8, 0, 198, 149, 138, 93, 238, 64,
        229, 5, 9, 0, 0, 0, 7, 0, 0, 0, 13, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 1, 0, 0, 0, 0,
        46, 46, 47, 101, 115, 99, 97, 112, 101, 46, 116, 120, 116, 80, 75, 5, 6, 0, 0, 0, 0, 1, 0,
        1, 0, 59, 0, 0, 0, 52, 0, 0, 0, 0, 0,
    ];
}
