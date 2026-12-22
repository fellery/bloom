//! The list of media files next to the open one, for stepping through a folder.
//!
//! The folder is read once when a file opens and not watched afterward, so a
//! file added later does not appear until the next open. A file Bloom moves to
//! the Recycle Bin is dropped from the list, and the one after it takes its
//! place, or the one before when it was last. Entries are sorted the
//! way a file manager lists them: case-insensitively, with runs of digits
//! compared as numbers, so img2 comes before img10 and a.jpg before B.jpg.
//! Names equal under that order fall back to plain comparison, which keeps the
//! order total, and therefore stable across runs and searchable.
//!
//! A symlink is followed before the file check, so a link to an image is
//! included and a link to a directory is not.

use std::{
    cmp::Ordering,
    fmt,
    fs::read_dir,
    path::{Path, PathBuf},
};

fn natural_cmp(a: &Path, b: &Path) -> Ordering {
    let key = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    };
    natural_str_cmp(&key(a), &key(b)).then_with(|| a.cmp(b))
}

fn natural_str_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a, b);
    loop {
        let (Some(ca), Some(cb)) = (a.chars().next(), b.chars().next()) else {
            return a.len().cmp(&b.len());
        };
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let run = |s: &str| s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
            let (da, db) = (&a[..run(a)], &b[..run(b)]);
            let (ta, tb) = (da.trim_start_matches('0'), db.trim_start_matches('0'));
            let ord = ta
                .len()
                .cmp(&tb.len())
                .then_with(|| ta.cmp(tb))
                .then_with(|| da.len().cmp(&db.len()));
            if ord != Ordering::Equal {
                return ord;
            }
            a = &a[da.len()..];
            b = &b[db.len()..];
        } else {
            let ord = ca.cmp(&cb);
            if ord != Ordering::Equal {
                return ord;
            }
            a = &a[ca.len_utf8()..];
            b = &b[cb.len_utf8()..];
        }
    }
}

pub const SUPPORTED: &[&str] = &[
    "jpg",
    "jpeg",
    "png",
    "gif",
    "tif",
    "tiff",
    "webp",
    "bmp",
    "ico",
    "qoi",
    "pbm",
    "pgm",
    "ppm",
    "tga",
    "dds",
    "ff",
    "hdr",
    "exr",
    "jxl",
    "psd",
    "psb",
    "icns",
    "kra",
    "xcf",
    "svg",
    "svgz",
    "apng",
    "jp2",
    "j2k",
    "j2c",
    "jpx",
    "dcm",
    "dicom",
    "ktx2",
    #[cfg(feature = "heif")]
    "heic",
    #[cfg(feature = "heif")]
    "heif",
    #[cfg(feature = "av")]
    "mp4",
    #[cfg(feature = "av")]
    "m4v",
    #[cfg(feature = "av")]
    "mov",
    #[cfg(feature = "av")]
    "mkv",
    #[cfg(feature = "av")]
    "webm",
    #[cfg(feature = "av")]
    "avi",
    #[cfg(feature = "av")]
    "mpg",
    #[cfg(feature = "av")]
    "mpeg",
    #[cfg(feature = "av")]
    "ts",
    #[cfg(feature = "av")]
    "m2ts",
    #[cfg(feature = "av")]
    "wmv",
    #[cfg(feature = "av")]
    "flv",
    "ari",
    "arw",
    "cr2",
    "cr3",
    "crm",
    "crw",
    "dcr",
    "dcs",
    "dng",
    "erf",
    "fff",
    "iiq",
    "kdc",
    "mef",
    "mos",
    "mrw",
    "nef",
    "nrw",
    "orf",
    "ori",
    "pef",
    "qtk",
    "raf",
    "raw",
    "rw2",
    "rwl",
    "srw",
    "x3f",
    "3fr",
    "fits",
    "fit",
    "fts",
    "fz",
    "eps",
    "ps",
    "epsf",
];

#[derive(Default)]
pub struct Gallery {
    paths: Vec<PathBuf>,
    index: usize,
    file_size: Option<u64>,
    detached: bool,
}

impl Gallery {
    pub fn new(file_path: &Path) -> Self {
        let absolute = std::path::absolute(file_path).unwrap_or_else(|_| file_path.to_path_buf());
        let file_path = absolute.as_path();
        let parent: &Path = match file_path.parent() {
            Some(p) => p,
            None => return Self::default(),
        };

        let mut paths: Vec<PathBuf> = read_dir(parent)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                let name = entry.file_name();
                let ext = Path::new(&name).extension()?.to_str()?;
                if !SUPPORTED.iter().any(|&s| s.eq_ignore_ascii_case(ext)) {
                    return None;
                }
                let file_type = entry.file_type().ok()?;
                let is_file = if file_type.is_symlink() {
                    entry.path().is_file()
                } else {
                    file_type.is_file()
                };
                is_file.then(|| entry.path())
            })
            .collect();

        paths.sort_unstable_by(|a, b| natural_cmp(a, b));

        let index = match paths.binary_search_by(|p| natural_cmp(p, file_path)) {
            Ok(index) => index,
            Err(index) => {
                paths.insert(index, file_path.to_path_buf());
                index
            }
        };

        let file_size = std::fs::metadata(file_path).ok().map(|m| m.len());
        Self {
            paths,
            index,
            file_size,
            detached: false,
        }
    }

    pub fn filename(path: &Path) -> String {
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn refresh_file_size(&mut self) {
        self.file_size = self
            .current()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len());
    }

    pub fn set(&mut self, file_path: PathBuf) -> Option<&PathBuf> {
        let file_path = std::path::absolute(&file_path).unwrap_or(file_path);
        if let Some(index) = self.paths.iter().position(|p| p == &file_path) {
            self.index = index;
            self.detached = false;
        } else {
            *self = Gallery::new(&file_path);
            return self.current();
        }
        self.refresh_file_size();
        self.current()
    }

    pub fn detach(&mut self) {
        self.detached = true;
        self.file_size = None;
    }

    pub fn next(&mut self) -> Option<&PathBuf> {
        self.detached = false;
        if !self.paths.is_empty() {
            self.index = (self.index + 1) % self.paths.len();
            self.refresh_file_size();
        }
        self.current()
    }

    pub fn previous(&mut self) -> Option<&PathBuf> {
        self.detached = false;
        if !self.paths.is_empty() {
            self.index = (self.index + self.paths.len() - 1) % self.paths.len();
            self.refresh_file_size();
        }
        self.current()
    }

    pub fn first(&mut self) -> Option<&PathBuf> {
        self.go_to(0)
    }

    pub fn last(&mut self) -> Option<&PathBuf> {
        self.go_to(self.paths.len().checked_sub(1)?)
    }

    fn go_to(&mut self, index: usize) -> Option<&PathBuf> {
        if index >= self.paths.len() || (index == self.index && !self.detached) {
            return None;
        }
        self.detached = false;
        self.index = index;
        self.refresh_file_size();
        self.current()
    }

    /// Drops a file that is gone from disk. When it was the one on show, the
    /// file that took its place is returned: the next one, or the previous one
    /// if it was last.
    pub fn remove(&mut self, path: &Path) -> Option<&PathBuf> {
        let was_current = self.current().is_some_and(|p| p == path);
        let pos = self.paths.iter().position(|p| p == path)?;
        self.paths.remove(pos);
        if pos < self.index || self.index >= self.paths.len() {
            self.index = self.index.saturating_sub(1);
        }
        if !was_current {
            return None;
        }
        self.refresh_file_size();
        self.current()
    }

    pub fn file_size(&self) -> Option<u64> {
        self.file_size
    }

    pub fn current(&self) -> Option<&PathBuf> {
        if self.detached {
            return None;
        }
        self.paths.get(self.index)
    }

    pub fn position(&self) -> usize {
        self.index
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }
}

impl fmt::Debug for Gallery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "Gallery ({} items) — index: {}",
            self.paths.len(),
            self.index
        )?;

        for (i, path) in self.paths.iter().enumerate() {
            if i == self.index {
                writeln!(f, "  -> [{}] {:?}", i, path)?;
            } else {
                writeln!(f, "     [{}] {:?}", i, path)?;
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("bloom-gallery-{}-{label}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(gallery: &Gallery) -> Vec<String> {
        gallery
            .paths
            .iter()
            .map(|p| {
                p.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn first_and_last_jump_to_the_ends_and_skip_a_reload_already_there() {
        let dir = fixture("ends");
        for f in ["a.png", "b.png", "c.png"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let mut gallery = Gallery::new(&dir.join("b.png"));
        assert_eq!(gallery.last(), Some(&dir.join("c.png")));
        assert_eq!(gallery.last(), None);
        assert_eq!(gallery.first(), Some(&dir.join("a.png")));
        assert_eq!(gallery.position(), 0);
        assert_eq!(gallery.first(), None);
        assert_eq!(Gallery::default().last(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_supported_files_are_listed() {
        let dir = fixture("filter");
        std::fs::write(dir.join("a.jpg"), b"x").unwrap();
        std::fs::write(dir.join("b.PNG"), b"x").unwrap();
        std::fs::write(dir.join("c.txt"), b"x").unwrap();
        std::fs::write(dir.join("noext"), b"x").unwrap();
        std::fs::create_dir(dir.join("d.jpg")).unwrap();

        let gallery = Gallery::new(&dir.join("a.jpg"));

        assert_eq!(names(&gallery), vec!["a.jpg", "b.PNG"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_folder_is_listed_the_way_a_file_manager_lists_it() {
        let dir = fixture("natural");
        let files = [
            "img10.jpg",
            "B.jpg",
            "img2.jpg",
            "a.jpg",
            "img02.jpg",
            "img1.jpg",
            "shot 9 final.png",
            "shot 10.png",
        ];
        for f in files {
            std::fs::write(dir.join(f), b"x").unwrap();
        }

        let gallery = Gallery::new(&dir.join("img2.jpg"));

        assert_eq!(
            names(&gallery),
            vec![
                "a.jpg",
                "B.jpg",
                "img1.jpg",
                "img2.jpg",
                "img02.jpg",
                "img10.jpg",
                "shot 9 final.png",
                "shot 10.png",
            ]
        );
        assert_eq!(
            gallery.current().and_then(|p| p.file_name()),
            Some(std::ffi::OsStr::new("img2.jpg")),
            "the opened file was not found in the sorted list"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_compressed_fits_file_is_listed() {
        let dir = fixture("fits-fz");
        std::fs::write(dir.join("a.fits"), b"x").unwrap();
        std::fs::write(dir.join("b.fits.fz"), b"x").unwrap();

        let gallery = Gallery::new(&dir.join("a.fits"));

        assert_eq!(names(&gallery), vec!["a.fits", "b.fits.fz"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_image_is_listed_like_a_real_one() {
        let dir = fixture("symlink");
        std::fs::write(dir.join("real.jpg"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.join("real.jpg"), dir.join("linked.jpg")).unwrap();
        std::os::unix::fs::symlink(dir.join("missing.jpg"), dir.join("dangling.jpg")).unwrap();

        let gallery = Gallery::new(&dir.join("real.jpg"));

        assert_eq!(names(&gallery), vec!["linked.jpg", "real.jpg"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn opening_a_symlink_lands_on_that_symlink() {
        let dir = fixture("position");
        std::fs::write(dir.join("a_real.jpg"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.join("a_real.jpg"), dir.join("z_link.jpg")).unwrap();

        let gallery = Gallery::new(&dir.join("z_link.jpg"));

        assert_eq!(gallery.len(), 2);
        assert_eq!(gallery.position(), 1);
        assert_eq!(
            gallery.current().and_then(|p| p.file_name()).unwrap(),
            "z_link.jpg"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opening_an_unlisted_file_lands_on_it_not_the_first_file() {
        let dir = fixture("unlisted");
        std::fs::write(dir.join("a.jpg"), b"x").unwrap();
        std::fs::write(dir.join("c.jpg"), b"x").unwrap();
        std::fs::write(dir.join("b.unknown"), b"x").unwrap();

        let gallery = Gallery::new(&dir.join("b.unknown"));
        assert_eq!(names(&gallery), vec!["a.jpg", "b.unknown", "c.jpg"]);
        assert_eq!(gallery.current(), Some(&dir.join("b.unknown")));

        let mut gallery = Gallery::new(&dir.join("c.jpg"));
        assert_eq!(
            gallery.set(dir.join("b.unknown")),
            Some(&dir.join("b.unknown"))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_a_file_shows_the_next_one_or_the_previous_at_the_end() {
        let dir = fixture("remove");
        for f in ["a.jpg", "b.jpg", "c.jpg", "d.jpg"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        let mut g = Gallery::new(&dir.join("b.jpg"));
        assert_eq!(g.remove(&dir.join("b.jpg")), Some(&dir.join("c.jpg")));
        assert_eq!(g.remove(&dir.join("a.jpg")), None, "a was not on show");
        assert_eq!(g.current(), Some(&dir.join("c.jpg")));
        assert_eq!(g.remove(&dir.join("d.jpg")), None);
        assert_eq!(g.current(), Some(&dir.join("c.jpg")));

        let mut g = Gallery::new(&dir.join("d.jpg"));
        assert_eq!(g.remove(&dir.join("d.jpg")), Some(&dir.join("c.jpg")));
        assert_eq!(g.remove(&dir.join("c.jpg")), Some(&dir.join("b.jpg")));
        assert_eq!(names(&g), vec!["a.jpg", "b.jpg"]);

        let mut g = Gallery::new(&dir.join("a.jpg"));
        for f in ["a.jpg", "b.jpg", "c.jpg"] {
            assert!(g.remove(&dir.join(f)).is_some());
        }
        assert_eq!(g.remove(&dir.join("d.jpg")), None);
        assert_eq!(g.current(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bare_file_name_is_resolved_against_the_working_directory() {
        let gallery = Gallery::new(Path::new("Cargo.toml"));
        let current = gallery.current().expect("the opened file is listed");
        assert!(current.is_absolute(), "{current:?}");
        assert_eq!(current.file_name().unwrap(), "Cargo.toml");
    }
}
