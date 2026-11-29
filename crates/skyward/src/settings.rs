//! Where the settings the pages keep between starts live: a file of the
//! recovery's own. On phones with a metadata partition that is the place —
//! it needs no screen lock and is there before data opens. Older phones of
//! cancro's generation have no metadata partition at all, so their settings
//! live on /persist instead, which is mounted from the phone's own table and
//! survives a boot into the system.

use anyhow::{Context, Result};
use skyward_block::{fstab, mount};
use skyward_ui::settings::{Kept, Settings};
use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::Path;

const METADATA: &str = "/metadata";
const PERSIST: &str = "/persist";
const FOLDER_METADATA: &str = "/metadata/skyward";
const FILE_METADATA: &str = "/metadata/skyward/settings.json";
const WRITING_METADATA: &str = "/metadata/skyward/settings.json.new";
const FOLDER_PERSIST: &str = "/persist/skyward";
const FILE_PERSIST: &str = "/persist/skyward/settings.json";
const WRITING_PERSIST: &str = "/persist/skyward/settings.json.new";

/// Whether this phone has the metadata partition Skyward normally keeps its
/// settings on. A single-slot phone of cancro's generation does not, so its
/// settings go on persist instead. Decided once, from the by-name links the
/// recovery makes for every partition the phone has.
fn on_metadata() -> bool {
    Path::new("/dev/block/by-name/metadata").exists()
}

fn folder() -> &'static str {
    if on_metadata() { FOLDER_METADATA } else { FOLDER_PERSIST }
}
fn file() -> &'static str {
    if on_metadata() { FILE_METADATA } else { FILE_PERSIST }
}
fn writing() -> &'static str {
    if on_metadata() { WRITING_METADATA } else { WRITING_PERSIST }
}

/// What the file holds. The recovery starts as well where it cannot be
/// read, as with the partition damaged, so why goes to the kernel log.
pub fn read() -> Result<Kept> {
    match with_store(read_file) {
        Ok(kept) => Ok(kept),
        Err(e) => {
            skyward_sys::kmsg(&format!("the settings were not read: {e:#}"))?;
            Ok(Kept::Unreadable)
        }
    }
}

fn read_file() -> Result<Kept> {
    let path = file();
    match fs::read_to_string(path) {
        Ok(text) => match Settings::read(&text) {
            Ok(settings) => Ok(Kept::Settings(Box::new(settings))),
            Err(e) => {
                skyward_sys::kmsg(&format!("{path} does not read as settings, and is written afresh: {e:#}"))?;
                Ok(Kept::Nothing)
            }
        },
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Kept::Nothing),
        Err(e) => Err(e).with_context(|| format!("read {path}")),
    }
}

/// Write `settings` whole: into a file beside theirs, flushed, then moved
/// over it, with the store writable only while it is written.
pub fn write(settings: &Settings) -> Result<()> {
    with_store(|| {
        if on_metadata() {
            skyward_vab::metadata_writable(true)?;
        }
        let wrote = write_file(settings);
        if on_metadata() {
            let back = skyward_vab::metadata_writable(false);
            wrote?;
            back
        } else {
            wrote
        }
    })
}

fn write_file(settings: &Settings) -> Result<()> {
    let (folder, writing, file) = (folder(), writing(), file());
    fs::create_dir_all(folder).with_context(|| format!("make {folder}"))?;
    let mut f = File::create(writing).with_context(|| format!("make {writing}"))?;
    f.write_all(settings.text().as_bytes()).with_context(|| format!("write {writing}"))?;
    f.sync_all().with_context(|| format!("write {writing}"))?;
    fs::rename(writing, file).with_context(|| format!("move {writing} over {file}"))?;
    File::open(folder).and_then(|f| f.sync_all()).with_context(|| format!("write {folder}"))
}

/// Do `work` on the partition that holds the settings, mounted for the
/// moment where it is not mounted, and taken away again after. Metadata is
/// mounted read-only; persist is mounted from the phone's own table, which
/// mounts it writable.
fn with_store<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    let at = Path::new(if on_metadata() { METADATA } else { PERSIST });
    if mount::is_mount_point(at)? {
        return work();
    }
    if on_metadata() {
        mount::mount_ro(&Path::new(skyward_block::BY_NAME).join("metadata"), at)?;
    } else {
        fstab::mount("persist")?;
    }
    let done = work();
    mount::umount(at)?;
    done
}
