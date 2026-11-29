//! The rainbow cat that appears when the owner's portrait is tapped five
//! times. It is a little film carried in the ramdisk as frames of pixels, so
//! a recovery draws it the same way it draws the portrait: from pixels, not
//! vectors. A build without the file simply shows no cat.
//!
//! Frames are kept as indices into one palette rather than as straight RGBA:
//! four times less to carry, which is what lets a film long enough to move
//! smoothly fit beside the kernel. They are widened to RGBA once, on the
//! first draw of the page.

use std::sync::OnceLock;

/// Where the film is kept in the recovery's ramdisk.
const FILE: &str = "/skyward/nyan.rgba";

/// The most frames a film may hold, and the largest frame: a corrupted file
/// must not ask for a screen's worth of memory per frame.
const MAX_FRAMES: usize = 64;
const MAX_SIDE: u32 = 1024;

/// One frame: its width, height, straight-alpha RGBA pixels, and how long
/// it stays on screen, in milliseconds.
#[derive(Clone, Debug)]
pub struct Frame {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
    pub ms: u64,
}

/// The whole film, loaded once when the hidden page is first drawn.
#[derive(Clone, Debug)]
pub struct Film {
    pub w: u32,
    pub h: u32,
    pub frames: Vec<Frame>,
}

static LOADED: OnceLock<Option<Film>> = OnceLock::new();

/// The film, or none where the recovery carries no such file.
pub fn get() -> Option<&'static Film> {
    LOADED.get_or_init(|| decode(&std::fs::read(FILE).ok()?)).as_ref()
}

/// A film from its bytes: `NYN2` for palette frames, `NYAN` for the older
/// straight-RGBA ones.
fn decode(data: &[u8]) -> Option<Film> {
    match data.get(..4)? {
        b"NYN2" => palette_film(data),
        b"NYAN" => rgba_film(data),
        _ => None,
    }
}

fn header(data: &[u8]) -> Option<(usize, u32, u32)> {
    if data.len() < 9 {
        return None;
    }
    let count = data[4] as usize;
    let w = u16::from_le_bytes(data[5..7].try_into().ok()?) as u32;
    let h = u16::from_le_bytes(data[7..9].try_into().ok()?) as u32;
    // A film of none, or of an impossible size, is no film.
    if count == 0 || count > MAX_FRAMES || w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return None;
    }
    Some((count, w, h))
}

fn delays(data: &[u8], at: usize, count: usize) -> Option<Vec<u64>> {
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let from = at + i * 2;
        out.push(u16::from_le_bytes(data.get(from..from + 2)?.try_into().ok()?) as u64);
    }
    Some(out)
}

/// Frames of one byte each, each byte an index into a palette of 256.
fn palette_film(data: &[u8]) -> Option<Film> {
    let (count, w, h) = header(data)?;
    let palette: &[u8] = data.get(9..9 + 768)?;
    let at = 9 + 768;
    let delays = delays(data, at, count)?;
    let start = at + count * 2;
    let each = w as usize * h as usize;
    if data.len() < start + each * count {
        return None;
    }
    let frames = (0..count)
        .map(|i| {
            let idx = &data[start + i * each..start + (i + 1) * each];
            let mut rgba = Vec::with_capacity(each * 4);
            for &k in idx {
                let rgb = &palette[k as usize * 3..k as usize * 3 + 3];
                rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            Frame { w, h, rgba, ms: delays[i] }
        })
        .collect();
    Some(Film { w, h, frames })
}

/// Frames of four bytes each, as the first films were kept.
fn rgba_film(data: &[u8]) -> Option<Film> {
    let (count, w, h) = header(data)?;
    let delays = delays(data, 9, count)?;
    let start = 9 + count * 2;
    let each = w as usize * h as usize * 4;
    if data.len() < start + each * count {
        return None;
    }
    let frames = (0..count)
        .map(|i| Frame { w, h, rgba: data[start + i * each..start + (i + 1) * each].to_vec(), ms: delays[i] })
        .collect();
    Some(Film { w, h, frames })
}
