//! The file extensions Bloom opens, shared by the folder listing, the open
//! dialog, the clipboard and the installer's file type registration.
//!
//! The installer offers Bloom in "Open with" for every entry here, using
//! VIDEO to pick the video type over the image type. A build without the video
//! or HEIF features leaves those extensions out, so it never claims a file it
//! cannot open.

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

#[cfg_attr(not(windows), allow(dead_code))]
pub const VIDEO: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "mpg", "mpeg", "ts", "m2ts", "wmv", "flv",
];

#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_video(ext: &str) -> bool {
    VIDEO.iter().any(|v| v.eq_ignore_ascii_case(ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_extensions_match_case_insensitively() {
        assert!(is_video("MP4"));
        assert!(!is_video("png"));
    }

    #[cfg(feature = "av")]
    #[test]
    fn every_video_extension_is_one_bloom_opens() {
        for ext in VIDEO {
            assert!(SUPPORTED.contains(ext), "{ext}");
        }
    }
}
