//! The device owner's own picture on the About page. A recovery draws its
//! interface from vectors and fonts, but a portrait is a photograph, so it
//! is carried as a plain RGBA raster in the ramdisk, loaded once when the
//! About page is first drawn. A phone without one simply shows no picture.

use std::sync::OnceLock;

/// Where the picture is kept in the recovery's ramdisk.
const FILE: &str = "/skyward/avatar.rgba";

/// A straight-alpha RGBA image, w by h pixels.
#[derive(Clone, Debug)]
pub struct Avatar {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

static LOADED: OnceLock<Option<Avatar>> = OnceLock::new();

/// The owner's picture, or none where there is no file or it is malformed.
/// Loaded once: the About page is drawn again as it scrolls and settles.
pub fn get() -> Option<&'static Avatar> {
    LOADED
        .get_or_init(|| {
            let data = std::fs::read(FILE).ok()?;
            if data.len() < 8 {
                return None;
            }
            let w = u32::from_le_bytes(data[0..4].try_into().ok()?);
            let h = u32::from_le_bytes(data[4..8].try_into().ok()?);
            // Guard against a corrupt header asking for more memory than the
            // file holds, which would be a ridiculous image anyway.
            if w == 0 || h == 0 || w > 1024 || h > 1024 || data.len() < 8 + w as usize * h as usize * 4 {
                return None;
            }
            Some(Avatar { w, h, rgba: data[8..].to_vec() })
        })
        .as_ref()
}
