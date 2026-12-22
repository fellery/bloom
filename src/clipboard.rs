//! Reading images and file paths off the system clipboard, and writing back.
//!
//! Pixels are tried first. A file copied in a file manager arrives as text
//! instead, so text that names an existing file with a supported extension is
//! returned as a path to load rather than pasted as a string. Windows "Copy as
//! path" wraps the path in double quotes, which are stripped first. Text that
//! opens like copied Bloom edits comes back as edits, to paste onto the image.

use std::path::PathBuf;

use crate::{gallery::SUPPORTED, wgpu::media::image_data::ImageData};

pub enum ClipboardImage {
    Pixels(Box<ImageData>),
    Path(PathBuf),
    Edits(String),
}

pub fn read() -> Option<ClipboardImage> {
    let mut ctx = arboard::Clipboard::new().ok()?;

    if let Ok(img) = ctx.get_image() {
        let pixels = img.bytes.into_owned();
        return Some(ClipboardImage::Pixels(Box::new(ImageData::new(
            pixels,
            img.width as u32,
            img.height as u32,
        ))));
    }

    from_text(ctx.get_text().ok()?)
}

fn from_text(text: String) -> Option<ClipboardImage> {
    if crate::modifiers::stack_text::is_stack_text(&text) {
        return Some(ClipboardImage::Edits(text));
    }
    path_from_text(&text).map(ClipboardImage::Path)
}

fn path_from_text(text: &str) -> Option<PathBuf> {
    let text = text.trim();
    let text = text
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(text);
    let path = PathBuf::from(text);
    if !path.is_file() {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    SUPPORTED.contains(&ext.as_str()).then_some(path)
}

pub fn write_text(text: &str) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut ctx| ctx.set_text(text))
        .map_err(|e| e.to_string())
}

pub fn write_image(width: u32, height: u32, rgba: Vec<u8>) -> Result<(), String> {
    let mut ctx = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    ctx.set_image(arboard::ImageData {
        width: width as usize,
        height: height as usize,
        bytes: rgba.into(),
    })
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quoted_path_from_copy_as_path_is_recognized() {
        let path = std::env::temp_dir().join("bloom_clipboard_quoted.png");
        std::fs::write(&path, b"x").unwrap();
        let text = format!("\"{}\"\r\n", path.display());
        let found = path_from_text(&text);
        let bare = path_from_text(&path.display().to_string());
        let _ = std::fs::remove_file(&path);
        assert_eq!(found, Some(path.clone()));
        assert_eq!(bare, Some(path));
    }

    #[test]
    fn copied_edits_are_told_apart_from_other_text() {
        let edits = "bloom_stack = 1\nsource = [1, 1]\nmodifier = []\n".to_string();
        assert!(matches!(from_text(edits), Some(ClipboardImage::Edits(_))));
        assert!(from_text("bloom stacks are nice".into()).is_none());
    }

    #[test]
    fn text_that_is_not_a_supported_file_stays_text() {
        assert_eq!(path_from_text("hello world"), None);
        assert_eq!(path_from_text("\"\""), None);
        assert_eq!(path_from_text("Cargo.toml"), None);
    }
}
