//! Strict admission envelope for zip 9.5.1. The upstream library still parses
//! names, extra-field semantics, local headers and compression. Do not use the
//! EOCD's declared entry count as the sole allocation budget.
use std::{
    cell::RefCell,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    rc::Rc,
};

pub(super) const MAX_ENTRIES: usize = 100_000;
pub(super) const MAX_NAME_BYTES: usize = 4096;
pub(super) const MAX_NAMES_TOTAL: usize = 32 * 1024 * 1024;
const MAX_DIRECTORY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_EXTRA_BYTES: usize = 2 * 1024 * 1024;
const MAX_COMMENT_BYTES: usize = 4 * 1024 * 1024;
const EOCD: &[u8] = b"PK\x05\x06";
const ZIP64_END: &[u8] = b"PK\x06\x06";
const ZIP64_LOCATOR: &[u8] = b"PK\x06\x07";
const CENTRAL: &[u8] = b"PK\x01\x02";
const EOCD_BYTES: usize = 22;
const TAIL_BYTES: u64 = 65_535 + 22;
// Coalesce small header reads without fetching KiBs of unrelated asset data per seek.
const HEADER_READ_AHEAD: usize = 256;

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().expect("fixed header"))
}
fn u64_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().expect("fixed header"))
}

fn read_at(reader: &mut (impl Read + Seek), pos: u64, data: &mut [u8]) -> Result<(), String> {
    reader
        .seek(SeekFrom::Start(pos))
        .map_err(|e| e.to_string())?;
    reader.read_exact(data).map_err(|e| e.to_string())
}

struct Window {
    start: u64,
    bytes: Vec<u8>,
    count: usize,
}

fn snapshot(reader: &mut (impl Read + Seek), len: u64) -> Result<Window, String> {
    let tail_len = len.min(TAIL_BYTES) as usize;
    let tail_start = len - tail_len as u64;
    let mut tail = vec![0; tail_len];
    read_at(reader, tail_start, &mut tail)?;
    let mut candidates = tail.windows(4).enumerate().filter_map(|(i, signature)| {
        if signature == EOCD
            && tail.len() - i >= EOCD_BYTES
            && i + EOCD_BYTES + usize::from(u16_at(&tail, i + 20)) == tail.len()
        {
            Some(i)
        } else {
            None
        }
    });
    let end_idx = candidates.next().ok_or("Missing terminal ZIP end record")?;
    if candidates.next().is_some() {
        return Err("Ambiguous terminal ZIP end records".into());
    }
    let end = tail_start + end_idx as u64;
    let e = &tail[end_idx..];
    let disk = u16_at(e, 4);
    let dir_disk = u16_at(e, 6);
    let disk_count = u16_at(e, 8);
    let count32 = u16_at(e, 10);
    let size32 = u32_at(e, 12);
    let start32 = u32_at(e, 16);
    if disk != 0 || dir_disk != 0 || disk_count != count32 {
        return Err("Multi-disk ZIP is unsupported".into());
    }
    let mut locator = [0; 20];
    let locator_pos = end.checked_sub(20);
    if let Some(pos) = locator_pos {
        read_at(reader, pos, &mut locator)?;
    }
    let (count, size, start, directory_end) = if locator.starts_with(ZIP64_LOCATOR) {
        let loc = locator_pos.ok_or("Missing ZIP64 locator")?;
        if u32_at(&locator, 4) != 0 || u32_at(&locator, 16) != 1 {
            return Err("Multi-disk ZIP64 is unsupported".into());
        }
        // Only the standard 56-byte ZIP64 end record is supported. Reject
        // extensible sectors before the library can allocate their declared size.
        let record_pos = loc.checked_sub(56).ok_or("Truncated ZIP64 end record")?;
        if u64_at(&locator, 8) != record_pos {
            return Err("ZIP64 prefix or extensible end record is unsupported".into());
        }
        let mut z = [0; 56];
        read_at(reader, record_pos, &mut z)?;
        if !z.starts_with(ZIP64_END)
            || u64_at(&z, 4) != 44
            || u32_at(&z, 16) != 0
            || u32_at(&z, 20) != 0
            || u64_at(&z, 24) != u64_at(&z, 32)
        {
            return Err("Invalid ZIP64 end record".into());
        }
        let n = u64_at(&z, 32);
        let s = u64_at(&z, 40);
        let o = u64_at(&z, 48);
        // The pinned library only looks for ZIP64 with a saturated ZIP32 field.
        if !(count32 == u16::MAX || size32 == u32::MAX || start32 == u32::MAX)
            || (count32 != u16::MAX && u64::from(count32) != n)
            || (size32 != u32::MAX && u64::from(size32) != s)
            || (start32 != u32::MAX && u64::from(start32) != o)
        {
            return Err("Conflicting ZIP32 and ZIP64 end records".into());
        }
        (n, s, o, record_pos)
    } else {
        if size32 == u32::MAX || start32 == u32::MAX {
            return Err("Missing ZIP64 locator".into());
        }
        (
            u64::from(count32),
            u64::from(size32),
            u64::from(start32),
            end,
        )
    };
    if count > MAX_ENTRIES as u64
        || size > MAX_DIRECTORY_BYTES
        || count * 46 > size
        || start.checked_add(size) != Some(directory_end)
    {
        return Err("ZIP central directory exceeds budget or has inconsistent bounds".into());
    }
    // Strict, contiguous central directory. No prepended archive offsets,
    // appended garbage or digital signature records in this admission policy.
    let snapshot_len = len
        .checked_sub(start)
        .ok_or("Invalid ZIP directory offset")?;
    if snapshot_len > MAX_DIRECTORY_BYTES + TAIL_BYTES + 76 {
        return Err("ZIP metadata snapshot exceeds budget".into());
    }
    let mut bytes = vec![0; snapshot_len as usize];
    read_at(reader, start, &mut bytes)?;
    // Use the exact bytes originally checked for end records. A racing write
    // cannot substitute a different footer between admission and construction.
    let eocd = (end - start) as usize;
    if bytes.get(eocd..) != Some(e) {
        return Err("ZIP end record changed during admission".into());
    }
    let dir_len = size as usize;
    if directory_end != end {
        // Revalidate the entire ZIP64 footer from the immutable snapshot.
        let z = &bytes[dir_len..dir_len + 56];
        let l = &bytes[dir_len + 56..eocd];
        if !z.starts_with(ZIP64_END)
            || u64_at(z, 4) != 44
            || u32_at(z, 16) != 0
            || u32_at(z, 20) != 0
            || u64_at(z, 24) != count
            || u64_at(z, 32) != count
            || u64_at(z, 40) != size
            || u64_at(z, 48) != start
            || l != locator.as_slice()
        {
            return Err("ZIP64 footer changed during admission".into());
        }
    } else if dir_len >= 20 && bytes[dir_len - 20..dir_len].starts_with(ZIP64_LOCATOR) {
        return Err("ZIP locator changed during admission".into());
    }
    // Prevent upstream fallback to any other EOCD signature. Bytes before
    // `start` are masked during construction, so they cannot supply candidates.
    // Include the upstream search's extra byte(s) conservatively.
    let search_start = len.saturating_sub(TAIL_BYTES + 256).saturating_sub(start) as usize;
    if bytes[search_start..]
        .windows(4)
        .enumerate()
        .any(|(i, sig)| sig == EOCD && search_start + i != eocd)
    {
        return Err("Ambiguous ZIP end signature in metadata".into());
    }
    let mut pos = 0usize;
    let mut names = 0usize;
    let mut extras = 0usize;
    let mut comments = 0usize;
    for _ in 0..count {
        let header = bytes
            .get(pos..pos + 46)
            .filter(|h| pos + 46 <= dir_len && h.starts_with(CENTRAL))
            .ok_or("Truncated or invalid central ZIP header")?;
        let name = usize::from(u16_at(header, 28));
        let extra = usize::from(u16_at(header, 30));
        let comment = usize::from(u16_at(header, 32));
        if name == 0 || name > MAX_NAME_BYTES || u16_at(header, 34) != 0 {
            return Err("Invalid ZIP name or disk number".into());
        }
        names += name;
        extras += extra;
        comments += comment;
        if names > MAX_NAMES_TOTAL || extras > MAX_EXTRA_BYTES || comments > MAX_COMMENT_BYTES {
            return Err("ZIP central directory fields exceed budget".into());
        }
        pos += 46 + name + extra + comment;
        if pos > dir_len {
            return Err("ZIP central entry exceeds directory boundary".into());
        }
    }
    if pos != dir_len {
        return Err("ZIP raw record count does not match directory length".into());
    }
    Ok(Window {
        start,
        bytes,
        count: count as usize,
    })
}

/// During ZipArchive construction only the checked metadata is visible. After
/// construction the same open descriptor supplies payloads; no unsafe metadata
/// reuse, no reopening by path. The descriptor is not an immutable payload.
pub(crate) struct ArchiveReader {
    file: BufReader<File>,
    window: Rc<RefCell<Option<Window>>>,
    pos: u64,
    len: u64,
    file_pos: Option<u64>,
}

impl Read for ArchiveReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = (out.len() as u64).min(self.len.saturating_sub(self.pos)) as usize;
        if n == 0 {
            return Ok(0);
        }
        let read = if let Some(w) = self.window.borrow().as_ref() {
            if self.pos < w.start {
                let zeros = (n as u64).min(w.start - self.pos) as usize;
                out[..zeros].fill(0);
                zeros
            } else {
                let offset = (self.pos - w.start) as usize;
                out[..n].copy_from_slice(&w.bytes[offset..offset + n]);
                n
            }
        } else {
            let skip = self.file_pos.take().and_then(|p| self.pos.checked_sub(p));
            if let Some(n) = skip.filter(|&n| n <= self.file.buffer().len() as u64) {
                self.file.consume(n as usize);
            } else {
                self.file.seek(SeekFrom::Start(self.pos))?;
            }
            let read = self.file.read(&mut out[..n])?;
            self.file_pos = Some(self.pos + read as u64);
            read
        };
        self.pos += read as u64;
        Ok(read)
    }
}

impl Seek for ArchiveReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.pos = match from {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid ZIP seek"))?;
        Ok(self.pos)
    }
}

pub(super) fn open(mut file: File, len: u64) -> Result<zip::ZipArchive<ArchiveReader>, String> {
    let window = snapshot(&mut file, len)?;
    let count = window.count;
    let start = window.start;
    let shared = Rc::new(RefCell::new(Some(window)));
    let reader = ArchiveReader {
        file: BufReader::with_capacity(HEADER_READ_AHEAD, file),
        window: shared.clone(),
        pos: 0,
        len,
        file_pos: None,
    };
    let config = zip::read::Config {
        archive_offset: zip::read::ArchiveOffset::Known(0),
    };
    let archive = zip::ZipArchive::with_config(config, reader).map_err(|e| e.to_string())?;
    if archive.has_duplicate_names()
        || archive.len() != count
        || archive.central_directory_start() != start
        || archive.offset() != 0
    {
        return Err("ZIP metadata differs from admission or contains duplicate names".into());
    }
    // Release the snapshot before any payload reads; not a persistent RAM cache.
    drop(shared.borrow_mut().take());
    Ok(archive)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::archive::fixtures::VALID_PREVIEW;
    use std::io::Cursor;

    fn standard() -> Vec<u8> {
        VALID_PREVIEW.to_vec()
    }
    fn put_u16(b: &mut [u8], i: usize, n: u16) {
        b[i..i + 2].copy_from_slice(&n.to_le_bytes());
    }
    fn put_u32(b: &mut [u8], i: usize, n: u32) {
        b[i..i + 4].copy_from_slice(&n.to_le_bytes());
    }
    fn inspect(b: &[u8]) -> Result<Window, String> {
        snapshot(&mut Cursor::new(b), b.len() as u64)
    }

    fn zip64() -> Vec<u8> {
        let mut data = standard();
        let end = data.len() - EOCD_BYTES;
        let mut classic = data.split_off(end);
        let size = u32_at(&classic, 12) as u64;
        let start = u32_at(&classic, 16) as u64;
        let mut record = [0u8; 56];
        record[..4].copy_from_slice(ZIP64_END);
        record[4..12].copy_from_slice(&44u64.to_le_bytes());
        put_u16(&mut record, 12, 45);
        put_u16(&mut record, 14, 45);
        record[24..32].copy_from_slice(&1u64.to_le_bytes());
        record[32..40].copy_from_slice(&1u64.to_le_bytes());
        record[40..48].copy_from_slice(&size.to_le_bytes());
        record[48..56].copy_from_slice(&start.to_le_bytes());
        let mut locator = [0u8; 20];
        locator[..4].copy_from_slice(ZIP64_LOCATOR);
        locator[8..16].copy_from_slice(&(end as u64).to_le_bytes());
        put_u32(&mut locator, 16, 1);
        put_u32(&mut classic, 12, u32::MAX);
        put_u32(&mut classic, 16, u32::MAX);
        data.extend_from_slice(&record);
        data.extend_from_slice(&locator);
        data.extend_from_slice(&classic);
        data
    }

    #[test]
    fn ordinary_zip_and_standard_zip64_pass_actual_library() {
        let dir = tempfile::tempdir().unwrap();
        for (name, data) in [("normal.zip", standard()), ("zip64.zip", zip64())] {
            assert_eq!(inspect(&data).unwrap().count, 1);
            let path = dir.path().join(name);
            std::fs::write(&path, &data).unwrap();
            assert_eq!(crate::mods::archive::open(&path).unwrap().len(), 1);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn zip64_accepts_sparse_archive_with_directory_past_four_gib() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large-offset.zip");
        let data = zip64();
        let end = data.len() - EOCD_BYTES;
        let record = end - 20 - 56;
        let old_start = u64_at(&data, record + 48) as usize;
        let new_start = u64::from(u32::MAX) + 4097;
        let mut metadata = data[old_start..].to_vec();
        let record = record - old_start;
        let record_position = new_start + record as u64;
        metadata[record + 48..record + 56].copy_from_slice(&new_start.to_le_bytes());
        metadata[record + 64..record + 72].copy_from_slice(&record_position.to_le_bytes());
        let mut file = File::create(&path).unwrap();
        file.write_all(&data[..old_start]).unwrap();
        file.seek(SeekFrom::Start(new_start)).unwrap();
        file.write_all(&metadata).unwrap();
        drop(file);
        assert!(std::fs::metadata(&path).unwrap().len() > u64::from(u32::MAX));
        assert_eq!(crate::mods::archive::open(&path).unwrap().len(), 1);
    }

    #[test]
    fn rejects_mismatched_raw_count_and_oversized_directory() {
        let mut data = standard();
        let end = data.len() - EOCD_BYTES;
        put_u16(&mut data, end + 8, 0);
        put_u16(&mut data, end + 10, 0);
        assert!(inspect(&data).is_err());
        let mut data = standard();
        put_u32(&mut data, end + 12, MAX_DIRECTORY_BYTES as u32 + 1);
        assert!(inspect(&data).is_err());
    }

    #[test]
    fn rejects_aggregate_extra_field_budget_before_library() {
        let mut data = Vec::new();
        for _ in 0..33 {
            let mut header = [0u8; 46];
            header[..4].copy_from_slice(CENTRAL);
            put_u16(&mut header, 28, 1);
            put_u16(&mut header, 30, u16::MAX);
            data.extend_from_slice(&header);
            data.push(b'a');
            data.resize(data.len() + usize::from(u16::MAX), 0);
        }
        let mut footer = [0u8; EOCD_BYTES];
        footer[..4].copy_from_slice(EOCD);
        put_u16(&mut footer, 8, 33);
        put_u16(&mut footer, 10, 33);
        put_u32(&mut footer, 12, data.len() as u32);
        data.extend_from_slice(&footer);
        assert!(matches!(inspect(&data), Err(error) if error.contains("fields exceed budget")));
    }

    #[test]
    fn rejects_zip64_budget_and_extensible_record_before_library() {
        let mut data = zip64();
        let start = data.len() - EOCD_BYTES - 20 - 56;
        let count = MAX_ENTRIES as u64 + 1;
        data[start + 24..start + 32].copy_from_slice(&count.to_le_bytes());
        data[start + 32..start + 40].copy_from_slice(&count.to_le_bytes());
        let end = data.len() - EOCD_BYTES;
        put_u16(&mut data, end + 8, u16::MAX);
        put_u16(&mut data, end + 10, u16::MAX);
        assert!(inspect(&data).is_err());
        let mut data = zip64();
        data[start + 4..start + 12].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(inspect(&data).is_err());
    }

    #[test]
    fn rejects_duplicate_central_records_even_when_declared_count_matches() {
        let mut data = standard();
        let end = data.len() - EOCD_BYTES;
        let mut footer = data.split_off(end);
        let start = u32_at(&footer, 16) as usize;
        let size = u32_at(&footer, 12);
        let duplicate = data[start..].to_vec();
        data.extend_from_slice(&duplicate);
        put_u16(&mut footer, 8, 2);
        put_u16(&mut footer, 10, 2);
        put_u32(&mut footer, 12, size * 2);
        data.extend_from_slice(&footer);
        assert_eq!(inspect(&data).unwrap().count, 2);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("duplicate.zip");
        std::fs::write(&path, &data).unwrap();
        assert!(crate::mods::archive::open(&path).is_err());
    }

    #[test]
    fn rejects_trailing_garbage_and_alternative_eocd_in_comment() {
        let mut data = standard();
        data.push(0);
        assert!(inspect(&data).is_err());
        let mut data = standard();
        let end = data.len() - EOCD_BYTES;
        put_u16(&mut data, end + 20, 4);
        data.extend_from_slice(EOCD);
        assert!(inspect(&data).is_err());
    }

    #[test]
    fn buffered_payload_reader_matches_cursor_across_seeks_and_eof() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payload");
        let data: Vec<_> = (0..HEADER_READ_AHEAD * 4)
            .map(|i| (i % 251) as u8)
            .collect();
        std::fs::write(&path, &data).unwrap();
        let mut reader = ArchiveReader {
            file: BufReader::with_capacity(HEADER_READ_AHEAD, File::open(path).unwrap()),
            window: Rc::new(RefCell::new(None)),
            pos: 0,
            len: data.len() as u64,
            file_pos: None,
        };
        let mut reference = Cursor::new(&data);
        for (seek, count) in [
            (SeekFrom::Start(3), 16),
            (SeekFrom::Current(12), 40),
            (SeekFrom::Start(HEADER_READ_AHEAD as u64 - 8), 32),
            (SeekFrom::Current(-30), HEADER_READ_AHEAD + 1),
            (SeekFrom::End(-9), 16),
            (SeekFrom::End(7), 1),
            (SeekFrom::Start(0), data.len()),
        ] {
            assert_eq!(reader.seek(seek).unwrap(), reference.seek(seek).unwrap());
            let mut got = Vec::new();
            let mut expected = Vec::new();
            (&mut reader)
                .take(count as u64)
                .read_to_end(&mut got)
                .unwrap();
            (&mut reference)
                .take(count as u64)
                .read_to_end(&mut expected)
                .unwrap();
            assert_eq!(got, expected);
        }
    }

    #[test]
    fn snapshot_is_not_replaced_by_later_file_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snapshot.zip");
        let data = standard();
        std::fs::write(&path, &data).unwrap();
        let mut file = File::open(&path).unwrap();
        let window = snapshot(&mut file, data.len() as u64).unwrap();
        let start = window.start;
        let shared = Rc::new(RefCell::new(Some(window)));
        std::fs::write(&path, vec![0; data.len()]).unwrap();
        let mut reader = ArchiveReader {
            file: BufReader::with_capacity(HEADER_READ_AHEAD, file),
            window: shared.clone(),
            pos: 0,
            len: data.len() as u64,
            file_pos: None,
        };
        let mut bytes = [0u8; 4];
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, [0; 4]);
        reader.seek(SeekFrom::Start(start)).unwrap();
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, CENTRAL);
        drop(shared.borrow_mut().take());
        reader.seek(SeekFrom::Start(start)).unwrap();
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, [0; 4]);
    }
}
