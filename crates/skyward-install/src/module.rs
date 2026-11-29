//! Installing a Magisk module without Magisk: a module is a zip holding a
//! `module.prop` and whatever else it runs with, and Magisk on the phone
//! takes what is in `modules_update` and merges it into `modules` when it
//! starts. So installing one is reading the zip's `module.prop` for who it
//! is, and unpacking the rest where Magisk looks for it.

use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};

/// Where Magisk takes installed modules from, under the data partition.
const MODULES_UPDATE: &str = "adb/modules_update";

/// Unpack the module at `path` into `data`'s `adb/modules_update`, and
/// give the name its `module.prop` says it goes by.
pub fn install(path: &Path) -> Result<String> {
    let file = std::fs::File::open(path).with_context(|| format!("read {}", path.display()))?;
    let mut zip = zip::ZipArchive::new(file).with_context(|| format!("open {}", path.display()))?;
    // Who the module is comes before anything is written: a zip without a
    // module.prop is not a module, and one without an id has nowhere to go.
    let text = prop_of(&mut zip).context("read module.prop")?;
    let (id, called) = read_prop(&text);
    let Some(id) = id else { bail!("the module's module.prop names no id") };
    ensure!(
        !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'),
        "the module's id {id:?} names no folder"
    );

    let into = Path::new("/data").join(MODULES_UPDATE).join(&id);
    // The old install of this module, if there is one, gives way to this.
    if into.exists() {
        std::fs::remove_dir_all(&into).with_context(|| format!("clear {}", into.display()))?;
    }
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        if entry.name().starts_with("META-INF/") {
            continue;
        }
        let out = hold(&into, entry.name())?;
        if entry.is_dir() {
            std::fs::create_dir_all(&out).with_context(|| format!("make {}", out.display()))?;
            continue;
        }
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("make {}", parent.display()))?;
        }
        let mut file = std::fs::File::create(&out).with_context(|| format!("write {}", out.display()))?;
        std::io::copy(&mut entry, &mut file).with_context(|| format!("write {}", out.display()))?;
        if let Some(mode) = entry.unix_mode() {
            let _ = std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode));
        }
    }
    Ok(called.unwrap_or(id))
}

/// The module's `module.prop`, as a text. A zip without one is not a
/// module.
fn prop_of(zip: &mut zip::ZipArchive<std::fs::File>) -> Result<String> {
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        if entry.is_dir() || !entry.name().ends_with("module.prop") || entry.name().starts_with("META-INF/") {
            continue;
        }
        let mut text = String::new();
        entry.read_to_string(&mut text).context("read module.prop")?;
        return Ok(text);
    }
    // Magisk itself ships as a zip that patches the boot image; name it
    // for what it is, so the mistake is plain before anything is written.
    let magisk = zip.file_names().any(|n| {
        n.ends_with("boot_patch.sh") || n.contains("libmagisk") || n.ends_with("module_installer.sh")
    });
    if magisk {
        bail!("这是 Magisk 本体安装包（它用来修补 boot 分区），不是 Magisk 模块；模块 zip 里要有一个 module.prop。装 Magisk 应用请用「安装 Magisk 应用」那行。")
    }
    bail!("the module zip holds no module.prop: it is not a Magisk module")
}

/// Who `module.prop` says the module is: its id, and the name it goes by.
fn read_prop(text: &str) -> (Option<String>, Option<String>) {
    let mut id = None;
    let mut name = None;
    for line in text.lines() {
        let (key, value) = match line.split_once('=') {
            Some((key, value)) => (key.trim(), value.trim()),
            None => continue,
        };
        match key {
            "id" if id.is_none() => id = Some(value.to_string()),
            "name" if name.is_none() => name = Some(value.to_string()),
            _ => {}
        }
    }
    (id, name)
}

/// Where entry `name` of the zip goes under `into`: a name that climbs out
/// of the module's folder is refused, for it would write wherever it likes.
fn hold(into: &Path, name: &str) -> Result<PathBuf> {
    let mut out = into.to_path_buf();
    for part in Path::new(name) {
        match part.to_str() {
            Some(".") => {}
            Some("..") => bail!("the module tries to write outside its folder: {}", name),
            Some(part) => out.push(part),
            None => bail!("the module holds a name that is not text: {}", name),
        }
    }
    Ok(out)
}
