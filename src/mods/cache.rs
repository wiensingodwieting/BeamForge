//! Optional display-only cache. Never used for archive validation or deployment.
//! Raw RGBA thumbnails are length-checked; the selected source image is compared
//! byte-for-byte, so a hash collision can only cause a miss/eviction.
#[cfg(target_os = "linux")]
mod linux {
    use crate::platform::files;
    use image::{DynamicImage, RgbaImage};
    use std::{
        collections::hash_map::DefaultHasher,
        fs::{self, OpenOptions},
        hash::{Hash, Hasher},
        io::{self, Read, Write},
        os::unix::fs::{MetadataExt, OpenOptionsExt},
        path::{Component, Path, PathBuf},
    };

    const MAGIC: &[u8; 8] = b"BFPRV001";
    const HEADER: usize = 20;
    const SLOTS: u64 = 256;
    const MAX_SOURCE: usize = 512 * 1024;
    const MAX_WIDTH: u32 = 640;
    const MAX_HEIGHT: u32 = 360;
    const MAX_ENTRY: usize = HEADER + MAX_SOURCE + (MAX_WIDTH * MAX_HEIGHT * 4) as usize;
    const VIEW_FILE: &str = "library-view-v1";

    #[derive(Clone)]
    pub(crate) struct PreviewCache {
        root: PathBuf,
        owner: u32,
    }

    fn cache_base() -> Option<PathBuf> {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
                    .map(|path| path.join(".cache"))
            })
    }

    // Refuse symlinked/reparse ancestors and directories writable by another
    // account. A root-owned sticky directory (e.g. /tmp) is allowed. Do not
    // chmod existing directories or replace unexpected entries.
    fn safe_tree(path: &Path, owner: u32) -> io::Result<()> {
        if !path.is_absolute()
            || path
                .components()
                .any(|component| !matches!(component, Component::RootDir | Component::Normal(_)))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid absolute cache path",
            ));
        }
        let mut current = PathBuf::new();
        for component in path.components() {
            match component {
                Component::RootDir | Component::Normal(_) => current.push(component.as_os_str()),
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid cache path",
                    ))
                }
            }
            match fs::symlink_metadata(&current) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if let Err(e) = files::create_private_dir(&current) {
                        if e.kind() != io::ErrorKind::AlreadyExists {
                            return Err(e);
                        }
                    }
                }
                Err(e) => return Err(e),
                Ok(_) => (),
            }
            let meta = fs::symlink_metadata(&current)?;
            let trusted_owner = meta.uid() == 0 || meta.uid() == owner;
            let trusted_mode =
                meta.mode() & 0o022 == 0 || (meta.uid() == 0 && meta.mode() & 0o1000 != 0);
            if !files::is_plain_dir(&meta) || !trusted_owner || !trusted_mode {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "unsafe cache directory",
                ));
            }
        }
        let meta = fs::symlink_metadata(path)?;
        if meta.uid() != owner || meta.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cache directory is not private",
            ));
        }
        Ok(())
    }

    fn pixel_len(width: u32, height: u32) -> Option<usize> {
        if width == 0 || height == 0 || width > MAX_WIDTH || height > MAX_HEIGHT {
            return None;
        }
        Some((width * height * 4) as usize)
    }

    fn parse_entry(data: &[u8]) -> Option<(&[u8], u32, u32, &[u8])> {
        if data.len() < HEADER || data.len() > MAX_ENTRY || &data[..8] != MAGIC {
            return None;
        }
        let source_len = u32::from_le_bytes(data[8..12].try_into().ok()?) as usize;
        let width = u32::from_le_bytes(data[12..16].try_into().ok()?);
        let height = u32::from_le_bytes(data[16..20].try_into().ok()?);
        if source_len == 0 || source_len > MAX_SOURCE {
            return None;
        }
        let end = HEADER.checked_add(source_len)?;
        if data.len() != end.checked_add(pixel_len(width, height)?)? {
            return None;
        }
        Some((&data[HEADER..end], width, height, &data[end..]))
    }

    fn slots(source: &[u8]) -> [String; 2] {
        let mut hash = DefaultHasher::new();
        source.hash(&mut hash);
        let first = hash.finish() % SLOTS;
        let second = (first + SLOTS / 2) % SLOTS;
        [
            format!("slot-{first:03}.bin"),
            format!("slot-{second:03}.bin"),
        ]
    }

    #[cfg(test)]
    fn slot(source: &[u8]) -> String {
        let [first, _] = slots(source);
        first
    }

    impl PreviewCache {
        // session_dir is the private TempDir already created for this process.
        pub(crate) fn open(session_dir: &Path) -> Option<Self> {
            let owner = fs::symlink_metadata(session_dir).ok()?.uid();
            let root = cache_base()?.join("beamforge").join("previews-v1");
            Self::at(root, owner).ok()
        }

        fn at(root: PathBuf, owner: u32) -> io::Result<Self> {
            safe_tree(&root, owner)?;
            Ok(Self { root, owner })
        }

        fn read(&self, name: &str, limit: usize) -> io::Result<Option<Vec<u8>>> {
            // No paths from archive metadata are ever used here. Recheck the
            // directory tree before each open, without following leaf links.
            safe_tree(&self.root, self.owner)?;
            let path = self.root.join(name);
            let mut file = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)
            {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e),
            };
            let meta = file.metadata()?;
            if !files::is_plain_file(&meta)
                || meta.uid() != self.owner
                || meta.nlink() != 1
                || meta.mode() & 0o077 != 0
                || meta.len() > limit as u64
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unsafe cache entry",
                ));
            }
            let mut data = Vec::new();
            (&mut file).take(limit as u64 + 1).read_to_end(&mut data)?;
            if data.len() > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "oversized cache entry",
                ));
            }
            Ok(Some(data))
        }

        // A fixed staging name bounds abandoned cache files after a crash. If
        // another instance or a crashed writer owns the slot, skip it. Never
        // delete someone else's staging file or overwrite an unrecognized file.
        fn replace(
            &self,
            name: &str,
            data: &[u8],
            limit: usize,
            recognized: impl Fn(&[u8]) -> bool,
        ) -> io::Result<()> {
            if data.len() > limit || !recognized(data) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid cache entry",
                ));
            }
            safe_tree(&self.root, self.owner)?;
            let target = self.root.join(name);
            let stage = self.root.join(format!("{name}.pending"));
            let mut file = files::create_private_file(&stage)?;
            let result = (|| {
                if let Some(previous) = self.read(name, limit)? {
                    if !recognized(&previous) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "unrecognized cache entry",
                        ));
                    }
                }
                file.write_all(data)?;
                drop(file);
                // Cache is disposable; a power loss can cause a miss, not loss
                // of configuration or user mods. Readers see a complete file.
                fs::rename(&stage, &target)
            })();
            if result.is_err() {
                let _ = fs::remove_file(&stage);
            }
            result
        }

        pub(crate) fn lookup(&self, source: &[u8]) -> Option<DynamicImage> {
            if source.is_empty() || source.len() > MAX_SOURCE {
                return None;
            }
            for name in slots(source) {
                let Some(data) = self.read(&name, MAX_ENTRY).ok()? else {
                    continue;
                };
                let (stored_source, width, height, rgba) = parse_entry(&data)?;
                if stored_source == source {
                    // Raw bytes, not a compressed untrusted image decoder input.
                    return Some(DynamicImage::ImageRgba8(RgbaImage::from_raw(
                        width,
                        height,
                        rgba.to_vec(),
                    )?));
                }
            }
            None
        }

        pub(crate) fn store(&self, source: &[u8], image: &DynamicImage) {
            if source.is_empty()
                || source.len() > MAX_SOURCE
                || pixel_len(image.width(), image.height()).is_none()
            {
                return;
            }
            let rgba = image.to_rgba8();
            let mut data = Vec::with_capacity(HEADER + source.len() + rgba.as_raw().len());
            data.extend_from_slice(MAGIC);
            data.extend_from_slice(&(source.len() as u32).to_le_bytes());
            data.extend_from_slice(&image.width().to_le_bytes());
            data.extend_from_slice(&image.height().to_le_bytes());
            data.extend_from_slice(source);
            data.extend_from_slice(rgba.as_raw());
            // Prefer an existing exact entry, then an empty slot. If both hold
            // other valid sources, replace the primary. Never replace unsafe or
            // unrecognized entries; a cache failure is a display-only miss.
            let names = slots(source);
            let mut empty = None;
            let mut exact = None;
            for name in &names {
                match self.read(name, MAX_ENTRY) {
                    Ok(None) => {
                        if empty.is_none() {
                            empty = Some(name);
                        }
                    }
                    Ok(Some(previous)) => {
                        let Some((old_source, _, _, _)) = parse_entry(&previous) else {
                            return;
                        };
                        if old_source == source {
                            exact = Some(name);
                            break;
                        }
                    }
                    Err(_) => return,
                }
            }
            let name = exact.or(empty).unwrap_or(&names[0]);
            let _ = self.replace(name, &data, MAX_ENTRY, |bytes| parse_entry(bytes).is_some());
        }

        pub(crate) fn grid_view(&self) -> Option<bool> {
            match self.read(VIEW_FILE, 4).ok()??.as_slice() {
                b"grid" => Some(true),
                b"list" => Some(false),
                _ => None,
            }
        }

        pub(crate) fn save_grid_view(&self, grid: bool) {
            let _ = self.replace(
                VIEW_FILE,
                if grid { b"grid" } else { b"list" },
                4,
                |bytes| bytes == b"grid" || bytes == b"list",
            );
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::symlink;

        fn fixture() -> (tempfile::TempDir, PreviewCache) {
            let session = files::preview_tempdir().unwrap();
            let owner = fs::metadata(session.path()).unwrap().uid();
            let cache = PreviewCache::at(session.path().join("cache"), owner).unwrap();
            (session, cache)
        }

        #[test]
        fn exact_content_hit_and_persistence() {
            let (_dir, cache) = fixture();
            let image =
                DynamicImage::ImageRgba8(RgbaImage::from_pixel(2, 2, image::Rgba([7, 8, 9, 255])));
            cache.store(b"source A", &image);
            let reopened = PreviewCache::at(cache.root.clone(), cache.owner).unwrap();
            assert_eq!(
                reopened.lookup(b"source A").unwrap().to_rgba8(),
                image.to_rgba8()
            );
            assert!(reopened.lookup(b"source B").is_none());
            // Even in the same hash slot an unrelated source is a miss.
            let stored = cache.read(&slot(b"source A"), MAX_ENTRY).unwrap().unwrap();
            assert!(parse_entry(&stored).is_some());
            let path = cache.root.join(slot(b"source B"));
            if !path.exists() {
                files::create_private_file(&path)
                    .unwrap()
                    .write_all(&stored)
                    .unwrap();
            }
            assert!(reopened.lookup(b"source B").is_none());
        }

        #[test]
        fn two_colliding_sources_can_coexist_and_persist() {
            let (_dir, cache) = fixture();
            let mut seen = std::collections::HashMap::new();
            // 257 distinct sources and 256 slots guarantee a collision.
            let (first, other) = (0..=SLOTS)
                .find_map(|n| {
                    let source = format!("collision candidate {n}");
                    seen.insert(slot(source.as_bytes()), source.clone())
                        .map(|previous| (previous, source))
                })
                .expect("collision fixture");
            let image_a =
                DynamicImage::ImageRgba8(RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255])));
            let image_b =
                DynamicImage::ImageRgba8(RgbaImage::from_pixel(2, 2, image::Rgba([4, 5, 6, 255])));
            cache.store(first.as_bytes(), &image_a);
            cache.store(other.as_bytes(), &image_b);
            let reopened = PreviewCache::at(cache.root.clone(), cache.owner).unwrap();
            assert_eq!(
                reopened.lookup(first.as_bytes()).unwrap().to_rgba8(),
                image_a.to_rgba8()
            );
            assert_eq!(
                reopened.lookup(other.as_bytes()).unwrap().to_rgba8(),
                image_b.to_rgba8()
            );
            assert_eq!(fs::read_dir(&cache.root).unwrap().count(), 2);
        }

        #[test]
        fn archive_pipeline_hits_then_rejects_replaced_preview() {
            use crate::mods::{archive::fixtures, extract_zip_preview};
            let (dir, cache) = fixture();
            let zip = dir.path().join("mod.zip");
            fs::write(&zip, fixtures::VALID_PREVIEW).unwrap();
            let (first, hit) =
                extract_zip_preview(&zip, &dir.path().join("first"), Some(&cache)).unwrap();
            assert!(!hit);
            let reopened = PreviewCache::at(cache.root.clone(), cache.owner).unwrap();
            let (second, hit) =
                extract_zip_preview(&zip, &dir.path().join("second"), Some(&reopened)).unwrap();
            assert!(hit);
            assert_eq!(fs::read(first).unwrap(), fs::read(second).unwrap());
            // Same filename must not turn a different, invalid preview into a hit.
            fs::write(&zip, fixtures::LARGE_PREVIEW).unwrap();
            assert!(
                extract_zip_preview(&zip, &dir.path().join("third"), Some(&reopened)).is_none()
            );
        }

        #[test]
        fn malformed_and_oversized_cache_is_a_miss() {
            let (_dir, cache) = fixture();
            let path = cache.root.join(slot(b"source"));
            files::create_private_file(&path)
                .unwrap()
                .write_all(b"unknown")
                .unwrap();
            let image = DynamicImage::new_rgba8(2, 2);
            assert!(cache.lookup(b"source").is_none());
            cache.store(b"source", &image);
            assert_eq!(fs::read(&path).unwrap(), b"unknown");
            fs::remove_file(&path).unwrap();
            files::create_private_file(&path)
                .unwrap()
                .set_len(MAX_ENTRY as u64 + 1)
                .unwrap();
            assert!(cache.lookup(b"source").is_none());
            assert!(parse_entry(&[0; HEADER]).is_none());
            assert!(pixel_len(u32::MAX, 1).is_none());
            assert!(cache.lookup(&vec![0; MAX_SOURCE + 1]).is_none());
        }

        #[test]
        fn cache_never_follows_symlinks_or_hardlinks() {
            let (dir, cache) = fixture();
            let outside = dir.path().join("outside");
            files::create_private_file(&outside)
                .unwrap()
                .write_all(b"keep")
                .unwrap();
            let path = cache.root.join(slot(b"source"));
            symlink(&outside, &path).unwrap();
            assert!(cache.lookup(b"source").is_none());
            cache.store(b"source", &DynamicImage::new_rgba8(2, 2));
            assert!(fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink());
            fs::remove_file(&path).unwrap();
            fs::hard_link(&outside, &path).unwrap();
            cache.store(b"source", &DynamicImage::new_rgba8(2, 2));
            assert!(cache.lookup(b"source").is_none());
            assert_eq!(fs::read(&outside).unwrap(), b"keep");
            let alias = dir.path().join("alias");
            symlink(&cache.root, &alias).unwrap();
            assert!(PreviewCache::at(alias.join("sub"), cache.owner).is_err());
            assert!(!cache.root.join("sub").exists());
        }

        #[test]
        fn pending_slot_and_view_preference_are_safe() {
            let (_dir, cache) = fixture();
            let stage = cache.root.join(format!("{}.pending", slot(b"source")));
            files::create_private_file(&stage)
                .unwrap()
                .write_all(b"other writer")
                .unwrap();
            cache.store(b"source", &DynamicImage::new_rgba8(2, 2));
            assert!(cache.lookup(b"source").is_none());
            assert_eq!(fs::read(stage).unwrap(), b"other writer");
            assert_eq!(cache.grid_view(), None);
            cache.save_grid_view(false);
            assert_eq!(cache.grid_view(), Some(false));
            cache.save_grid_view(true);
            assert_eq!(cache.grid_view(), Some(true));
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use linux::PreviewCache;

// Native Windows ACL/reparse-point protection and tests are a separate task.
// The existing private session previews remain usable without a disk cache.
#[cfg(not(target_os = "linux"))]
#[derive(Clone)]
pub(crate) struct PreviewCache;
#[cfg(not(target_os = "linux"))]
impl PreviewCache {
    pub(crate) fn open(_session_dir: &std::path::Path) -> Option<Self> {
        None
    }
    pub(crate) fn lookup(&self, _source: &[u8]) -> Option<image::DynamicImage> {
        None
    }
    pub(crate) fn store(&self, _source: &[u8], _image: &image::DynamicImage) {}
    pub(crate) fn grid_view(&self) -> Option<bool> {
        None
    }
    pub(crate) fn save_grid_view(&self, _grid: bool) {}
}
