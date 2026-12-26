//! Errors the view path can fail with.
//!
//! A pixel buffer shorter than its own dimensions require would be read past
//! its end during the tile upload, so tiled_source rejects it before building
//! any texture. A GPU that cannot hold the image's tiles reports Gpu instead of
//! panicking the app.

use std::fmt::{self, Display};

#[derive(Debug)]
pub enum ViewError {
    ImageDataMismatch { expected: usize, actual: usize },
    Gpu(String),
}

impl Display for ViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ImageDataMismatch { expected, actual } => write!(
                f,
                "image data mismatch: expected {expected} bytes, got {actual}"
            ),
            Self::Gpu(e) => write!(f, "GPU error: {e}"),
        }
    }
}

impl std::error::Error for ViewError {}
