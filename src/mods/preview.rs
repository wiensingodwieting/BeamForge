use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

fn decode_zip_preview(
    zip_path: &Path,
    cache: Option<&super::PreviewCache>,
) -> Option<(image::DynamicImage, bool)> {
    let mut archive = super::archive::open(zip_path).ok()?;

    let mut best_index = None;
    let mut best_priority = 0i32;

    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index_data(i) {
            if let Ok(entry_name) = entry.name() {
                let name = entry_name.to_lowercase();
                if name.starts_with("__macosx") || name.ends_with('/') {
                    continue;
                }
                if !(name.ends_with(".png") || name.ends_with(".jpg") || name.ends_with(".jpeg")) {
                    continue;
                }
                if entry.size() > super::archive::MAX_PREVIEW_BYTES as u64 {
                    continue;
                }

                // Skip texture/material files — these are NOT preview images
                let basename = name.rsplit('/').next().unwrap_or(&name);
                if basename.contains("_d.")
                    || basename.contains("_n.")
                    || basename.contains("_s.")
                    || basename.contains("_nm.")
                    || basename.contains("_spec.")
                    || basename.contains("_diff.")
                    || basename.contains("_norm.")
                    || basename.contains("_ao.")
                    || basename.contains("_rough.")
                    || basename.contains("_metal.")
                    || basename.contains("_emissive.")
                    || basename.contains("_alpha.")
                    || basename.contains("_mask.")
                    || basename.contains("_env.")
                    || basename.contains("_gloss.")
                    || basename.contains("_c.")
                    || basename.contains("_b.")
                    || basename.contains("uv_")
                    || basename.contains("_uv.")
                    || basename.contains("uvs")
                    || basename.contains("skin")
                    || basename.contains("livery")
                    || basename.contains("glass")
                    || basename.contains("gauge")
                    || basename.contains("cubemap")
                    || basename.contains("reflection")
                    || basename.contains("suspension")
                    || basename.contains("brake")
                {
                    continue;
                }
                // Skip files deep in skins/ or textures/ subdirectories
                if name.contains("/skins/")
                    || name.contains("/textures/")
                    || name.contains("/materials/")
                    || name.contains("/liveries/")
                {
                    continue;
                }

                // Priority: higher = better match for a vehicle/map preview
                let parts: Vec<&str> = name.split('/').collect();
                let depth = parts.len();

                let is_vehicle = name.starts_with("vehicles/");
                let is_level = name.starts_with("levels/");

                // Check if image filename contains model folder name (e.g. vehicles/jzx100/jzx100.png)
                let matches_model_name = if is_vehicle && depth >= 3 {
                    let model_folder = parts[1];
                    !model_folder.is_empty() && basename.contains(model_folder)
                } else {
                    false
                };

                let priority =
                    if is_vehicle && (basename == "default.jpg" || basename == "default.png") {
                        // Canonical official vehicle preview config
                        100
                    } else if is_level && basename.contains("preview") {
                        // Level preview screenshot
                        95
                    } else if is_level && basename.contains("quickrace") {
                        // Quickrace map thumbnail
                        90
                    } else if is_vehicle && basename.contains("preview") {
                        85
                    } else if basename == "icon.png" || basename == "icon.jpg" {
                        80
                    } else if basename.contains("thumbnail") {
                        75
                    } else if matches_model_name {
                        // Filename contains the vehicle name (e.g. jzx100.png in jzx100 folder)
                        70
                    } else if is_vehicle && (3..=5).contains(&depth) {
                        // Any clean non-texture image in vehicle folder
                        55
                    } else if is_level && (3..=5).contains(&depth) {
                        // Any clean non-texture image in level folder
                        50
                    } else if depth <= 2 || basename.contains("default") {
                        // Root-level or default image
                        35
                    } else {
                        -1
                    };

                if priority > best_priority {
                    best_index = Some(i);
                    best_priority = priority;
                }
            }
        }
    }

    let entry = archive.by_index(best_index?).ok()?;
    let buf = super::archive::read_limited(entry, super::archive::MAX_PREVIEW_BYTES).ok()?;
    let (thumbnail, hit) = if let Some(image) = cache.and_then(|cache| cache.lookup(&buf)) {
        (image, true)
    } else {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(&buf))
            .with_guessed_format()
            .ok()?;
        if !matches!(
            reader.format(),
            Some(image::ImageFormat::Png | image::ImageFormat::Jpeg)
        ) {
            return None;
        }
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(96 * 1024 * 1024);
        reader.limits(limits);
        let thumbnail = reader.decode().ok()?.thumbnail(640, 360);
        // Use the same RGBA representation on cache hits and misses.
        let thumbnail = image::DynamicImage::ImageRgba8(thumbnail.to_rgba8());
        if let Some(cache) = cache {
            cache.store(&buf, &thumbnail);
        }
        (thumbnail, false)
    };
    Some((thumbnail, hit))
}

#[cfg(test)]
pub(crate) fn extract_zip_preview(
    zip_path: &Path,
    out_base: &Path,
    cache: Option<&super::PreviewCache>,
) -> Option<(PathBuf, bool)> {
    let (thumbnail, hit) = decode_zip_preview(zip_path, cache)?;
    Some((write_png(&thumbnail, out_base)?, hit))
}

fn write_png(thumbnail: &image::DynamicImage, out_base: &Path) -> Option<PathBuf> {
    let target = out_base.with_extension("png");
    let mut out = crate::platform::files::create_private_file(&target).ok()?;
    let result = thumbnail.write_to(&mut out, image::ImageFormat::Png);
    drop(out);
    if result.is_err() {
        let _ = fs::remove_file(&target);
        return None;
    }
    Some(target)
}

const RAW_MAGIC: &[u8; 8] = b"BFRGBA01";
const RAW_HEADER_LEN: usize = 16;
pub(crate) const SESSION_PREVIEW_BUDGET: u64 = 256 * 1024 * 1024;

pub(crate) fn prefer_raw_previews(job_count: usize) -> bool {
    let max_size = (RAW_HEADER_LEN + 640 * 360 * 4) as u64;
    job_count as u64 <= SESSION_PREVIEW_BUDGET / max_size
}

fn raw_len(width: u32, height: u32) -> Option<usize> {
    if width == 0 || height == 0 || width > 640 || height > 360 {
        return None;
    }
    Some(width as usize * height as usize * 4)
}

// Session files avoid another PNG encode/decode cycle, even on a cache hit.
pub(crate) fn extract_session_preview(
    zip_path: &Path,
    out_base: &Path,
    cache: Option<&super::PreviewCache>,
    prefer_raw: bool,
) -> Option<(PathBuf, bool, u64)> {
    let (thumbnail, hit) = decode_zip_preview(zip_path, cache)?;
    if !prefer_raw {
        let path = write_png(&thumbnail, out_base)?;
        let size = fs::metadata(&path).ok()?.len();
        return Some((path, hit, size));
    }
    let rgba = thumbnail.into_rgba8();
    let (width, height) = rgba.dimensions();
    let len = raw_len(width, height)?;
    let target = out_base.with_extension("rgba");
    let mut out = crate::platform::files::create_private_file(&target).ok()?;
    let result = out
        .write_all(RAW_MAGIC)
        .and_then(|_| out.write_all(&width.to_le_bytes()))
        .and_then(|_| out.write_all(&height.to_le_bytes()))
        .and_then(|_| out.write_all(rgba.as_raw()));
    drop(out);
    if result.is_err() {
        let _ = fs::remove_file(&target);
        return None;
    }
    Some((target, hit, (RAW_HEADER_LEN + len) as u64))
}

pub(crate) fn read_session_preview(path: &Path) -> Option<slint::Image> {
    let mut file = crate::platform::files::open_plain_file(path).ok()?;
    if path.extension().is_some_and(|ext| ext == "png") {
        if file.metadata().ok()?.len() > 2 * 1024 * 1024 {
            return None;
        }
        let mut reader =
            image::ImageReader::with_format(std::io::BufReader::new(file), image::ImageFormat::Png);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(640);
        limits.max_image_height = Some(360);
        limits.max_alloc = Some(4 * 1024 * 1024);
        reader.limits(limits);
        let rgba = reader.decode().ok()?.into_rgba8();
        let (width, height) = rgba.dimensions();
        let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            rgba.as_raw(),
            width,
            height,
        );
        return Some(slint::Image::from_rgba8(buffer));
    }
    let mut header = [0u8; RAW_HEADER_LEN];
    file.read_exact(&mut header).ok()?;
    if &header[..8] != RAW_MAGIC {
        return None;
    }
    let width = u32::from_le_bytes(header[8..12].try_into().ok()?);
    let height = u32::from_le_bytes(header[12..16].try_into().ok()?);
    let len = raw_len(width, height)?;
    if file.metadata().ok()?.len() != (RAW_HEADER_LEN + len) as u64 {
        return None;
    }
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(width, height);
    file.read_exact(buffer.make_mut_bytes()).ok()?;
    let mut end = [0u8; 1];
    if file.read(&mut end).ok()? != 0 {
        return None;
    }
    Some(slint::Image::from_rgba8(buffer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::archive::fixtures;
    #[test]
    fn valid_original_preview_is_resized_without_overwriting() {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("good.zip");
        fs::write(&archive, fixtures::VALID_PREVIEW).unwrap();
        let base = root.path().join("thumb");
        let path = extract_zip_preview(&archive, &base, None).unwrap().0;
        assert_eq!(image::image_dimensions(&path).unwrap(), (640, 360));
        let before = fs::read(&path).unwrap();
        assert!(extract_zip_preview(&archive, &base, None).is_none());
        assert_eq!(fs::read(path).unwrap(), before);
    }
    #[test]
    fn dimension_limit_applies_to_valid_png_and_jpeg_in_both_axes() {
        use std::io::{Cursor, Write};
        let dir = tempfile::tempdir().unwrap();
        for format in [image::ImageFormat::Png, image::ImageFormat::Jpeg] {
            for (w, h) in [(4096, 1), (1, 4096), (4097, 1), (1, 4097)] {
                let path = dir.path().join("test.zip");
                let mut image = Cursor::new(Vec::new());
                image::DynamicImage::new_rgb8(w, h)
                    .write_to(&mut image, format)
                    .unwrap();
                let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
                let name = if format == image::ImageFormat::Png {
                    "icon.png"
                } else {
                    "icon.jpg"
                };
                zip.start_file(
                    name,
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
                zip.write_all(image.get_ref()).unwrap();
                drop(zip.finish().unwrap());
                let base = dir.path().join(format!("{format:?}-{w}-{h}"));
                let allowed = w.max(h) <= 4096;
                assert_eq!(extract_zip_preview(&path, &base, None).is_some(), allowed);
                assert_eq!(base.with_extension("png").exists(), allowed);
            }
        }
    }

    #[test]
    fn raw_session_preview_matches_png_and_validates_payload() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("good.zip");
        fs::write(&archive, fixtures::VALID_PREVIEW).unwrap();
        let (raw, hit, len) =
            extract_session_preview(&archive, &dir.path().join("raw"), None, true).unwrap();
        assert!(!hit);
        let (png, _) = extract_zip_preview(&archive, &dir.path().join("png"), None).unwrap();
        let pixels = image::open(png).unwrap().into_rgba8();
        let bytes = fs::read(&raw).unwrap();
        assert_eq!(bytes.len() as u64, len);
        assert_eq!(&bytes[RAW_HEADER_LEN..], pixels.as_raw());
        let image = read_session_preview(&raw).unwrap();
        assert_eq!(
            (image.size().width, image.size().height),
            pixels.dimensions()
        );
        let raw2 = dir.path().join("raw2");
        let mut malformed = bytes;
        malformed[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        fs::write(&raw2, &malformed).unwrap();
        assert!(read_session_preview(&raw2).is_none());
        malformed[8..12].copy_from_slice(&pixels.width().to_le_bytes());
        malformed.pop();
        fs::write(&raw2, &malformed).unwrap();
        assert!(read_session_preview(&raw2).is_none());
        assert!(extract_session_preview(&archive, &dir.path().join("raw"), None, true).is_none());
    }

    #[test]
    fn large_catalog_uses_compact_previews_with_same_dimensions() {
        assert!(prefer_raw_previews(188));
        assert!(!prefer_raw_previews(300));
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("good.zip");
        fs::write(&archive, fixtures::VALID_PREVIEW).unwrap();
        let (path, _, len) =
            extract_session_preview(&archive, &dir.path().join("compact"), None, false).unwrap();
        assert_eq!(path.extension().unwrap(), "png");
        assert_eq!(fs::metadata(&path).unwrap().len(), len);
        let size = read_session_preview(&path).unwrap().size();
        assert_eq!((size.width, size.height), (640, 360));
    }

    #[test]
    fn huge_declared_image_is_rejected_without_output() {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("large.zip");
        fs::write(&archive, fixtures::LARGE_PREVIEW).unwrap();
        let base = root.path().join("thumb");
        assert!(extract_zip_preview(&archive, &base, None).is_none());
        assert!(!base.with_extension("png").exists());
    }
}
