//! Directory listing: sub folders and playable audio files.

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// File extensions we can decode (rodio/symphonia, plus libopus for Opus).
const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "ogg", "oga", "opus", "wav", "m4a", "mp4", "aif", "aiff",
];

/// Image formats we can show as a folder's cover.
const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];

/// Typical cover file names (without extension), preferred over other images.
pub const COVER_NAMES: &[&str] = &["cover", "folder", "front", "album", "albumart"];

/// Larger images are not loaded as covers.
const MAX_COVER_SIDE: u32 = 16_384;

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Debug, Default, Clone)]
pub struct Listing {
    pub dirs: Vec<Entry>,
    pub tracks: Vec<Entry>,
}

pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| AUDIO_EXTENSIONS.iter().any(|a| a.eq_ignore_ascii_case(e)))
}

/// Lists a directory. Hidden entries are skipped; both groups are sorted naturally
/// ("2 - Foo" before "10 - Bar").
pub fn list_dir(dir: &Path) -> std::io::Result<Listing> {
    let mut listing = Listing::default();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        // `metadata` follows symlinks, so linked folders/files work too.
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            listing.dirs.push(Entry { name, path });
        } else if meta.is_file() && is_audio_file(&path) {
            listing.tracks.push(Entry { name, path });
        }
    }
    listing.dirs.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    listing.tracks.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    Ok(listing)
}

/// Image files directly inside `dir`, best cover first: typical cover names in the
/// order of `COVER_NAMES`, then all others in natural order.
fn cover_candidates(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(usize, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            let ext = path.extension()?.to_str()?.to_ascii_lowercase();
            if name.starts_with('.') || !IMAGE_EXTENSIONS.contains(&ext.as_str()) || !path.is_file()
            {
                return None;
            }
            let stem = display_stem(&path).to_ascii_lowercase();
            let rank = COVER_NAMES
                .iter()
                .position(|n| *n == stem)
                .unwrap_or(COVER_NAMES.len());
            Some((rank, name, path))
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| natural_cmp(&a.1, &b.1)));
    found.into_iter().map(|(_, _, path)| path).collect()
}

/// Loads the folder's cover as a square thumbnail (cropped around the center).
/// Unreadable images are skipped; `None` if there is no usable one.
pub fn load_cover(dir: &Path, size: u32) -> Option<image::RgbaImage> {
    cover_candidates(dir).iter().find_map(|path| {
        // Trust the content rather than the extension.
        let mut reader = image::ImageReader::open(path)
            .ok()?
            .with_guessed_format()
            .ok()?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_COVER_SIDE);
        limits.max_image_height = Some(MAX_COVER_SIDE);
        reader.limits(limits);
        let img = reader.decode().ok()?;
        // Crop before scaling: `resize_to_fill` would first scale the whole image,
        // which needs gigabytes for extremely narrow ones.
        let side = img.width().min(img.height());
        let (x, y) = ((img.width() - side) / 2, (img.height() - side) / 2);
        Some(
            img.crop_imm(x, y, side, side)
                .resize_exact(size, size, image::imageops::FilterType::Triangle)
                .into_rgba8(),
        )
    })
}

/// Reads a track's length from its headers (no decoding, tags skipped).
pub fn read_duration(path: &Path) -> Option<Duration> {
    use lofty::config::ParseOptions;
    use lofty::prelude::*;
    use lofty::probe::Probe;

    let tagged = Probe::open(path)
        .ok()?
        .guess_file_type()
        .ok()?
        .options(ParseOptions::new().read_tags(false).read_cover_art(false))
        .read()
        .ok()?;
    Some(tagged.properties().duration()).filter(|d| !d.is_zero())
}

/// File name without extension, used as fallback title.
pub fn display_stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// Case-insensitive comparison that orders embedded numbers by value.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut a = a.chars().peekable();
    let mut b = b.chars().peekable();
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                let na = take_number(&mut a);
                let nb = take_number(&mut b);
                // Compare by length of the digit string without leading zeros, then lexically.
                let ta = na.trim_start_matches('0');
                let tb = nb.trim_start_matches('0');
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(ca), Some(cb)) => {
                let ord = ca.to_lowercase().cmp(cb.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                a.next();
                b.next();
            }
        }
    }
}

fn take_number(it: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut s = String::new();
    while let Some(c) = it.peek().copied().filter(|c| c.is_ascii_digit()) {
        s.push(c);
        it.next();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order() {
        let mut v = vec![
            "10 - b", "2 - a", "1 - c", "Abc", "abd", "track 02", "track 1",
        ];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            v,
            [
                "1 - c", "2 - a", "10 - b", "Abc", "abd", "track 1", "track 02"
            ]
        );
    }

    #[test]
    fn folder_cover() {
        let dir = std::env::temp_dir().join(format!("smp-test-cover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub.png")).unwrap();
        std::fs::write(dir.join("a.mp3"), b"").unwrap();
        std::fs::write(dir.join(".hidden.png"), b"").unwrap();
        assert!(cover_candidates(&dir).is_empty());
        assert!(load_cover(&dir, 8).is_none());

        let red = image::Rgba([255, 0, 0, 255]);
        image::RgbaImage::from_pixel(40, 20, red)
            .save(dir.join("scan 2.png"))
            .unwrap();
        std::fs::write(dir.join("scan 10.jpg"), b"broken").unwrap();
        std::fs::write(dir.join("Cover.JPG"), b"broken").unwrap();
        let names: Vec<_> = cover_candidates(&dir)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["Cover.JPG", "scan 2.png", "scan 10.jpg"]);

        // The broken cover is skipped, the next image is cropped to a square.
        let thumb = load_cover(&dir, 8).unwrap();
        assert_eq!(thumb.dimensions(), (8, 8));
        assert_eq!(*thumb.get_pixel(4, 4), red);

        // Extremely narrow images: cheap to scale, or rejected if beyond the limit.
        let narrow = dir.join("cover.png");
        image::RgbaImage::from_pixel(1, MAX_COVER_SIDE, red)
            .save(&narrow)
            .unwrap();
        assert_eq!(load_cover(&dir, 96).unwrap().dimensions(), (96, 96));
        std::fs::remove_file(dir.join("scan 2.png")).unwrap();
        image::RgbaImage::from_pixel(1, 1_000_000, red)
            .save(&narrow)
            .unwrap();
        assert!(load_cover(&dir, 96).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn audio_extensions() {
        assert!(is_audio_file(Path::new("/x/a.MP3")));
        assert!(is_audio_file(Path::new("a.flac")));
        assert!(!is_audio_file(Path::new("cover.jpg")));
        assert!(!is_audio_file(Path::new("noext")));
    }
}
