//! Installing an app from its APK without Android: the system's installer
//! does not run in a recovery, so the APK is put where Android looks for
//! its own apps instead. The system partition takes it as one of its own,
//! mounted for writing while the copy goes in; where the system would not
//! take it, the APK waits in the shared storage's Download folder for the
//! system's installer to have it once the phone starts.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};

use skyward_block::{mount, probe};

/// Where the system keeps the apps it gives extra rights to. The Magisk
/// manager lives there, so it can run its daemon and hold the su it needs.
const APPS: &str = "priv-app";

/// Where the system partition is mounted for writing.
const MOUNT: &str = "/mnt/system";

/// Put the Magisk app at `path` into the system's privileged apps; where
/// the system would not take it, copy it to `download` instead. Gives the
/// app's name, and whether it went to Download.
pub fn install(path: &Path, download: &str) -> Result<(String, bool)> {
    let name = std::path::Path::new(path)
        .file_stem()
        .and_then(|n| n.to_str())
        .with_context(|| format!("{} has no name", path.display()))?
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' })
        .collect::<String>();
    let named = format!("{name}.apk");
    match system_app(path, &name, &named) {
        Ok(()) => Ok((named, false)),
        Err(why) => {
            // The system would not take it: leave it in Download, where the
            // system's installer finds it once the phone starts.
            let at = Path::new(download).join("Download");
            std::fs::create_dir_all(&at).with_context(|| format!("make {}", at.display()))?;
            let out = at.join(&named);
            std::fs::copy(path, &out).with_context(|| format!("copy {} to {}", path.display(), out.display()))?;
            eprintln!("the system would not take {named}: {why:#}; it waits in Download");
            Ok((named, true))
        }
    }
}

/// Copy the APK into the system partition's privileged apps as one of its
/// own, giving it the folder and permissions Android's own apps have.
fn system_app(path: &Path, name: &str, named: &str) -> Result<()> {
    let device = PathBuf::from(skyward_block::BY_NAME).join("system");
    ensure!(device.exists(), "the system partition is not on the phone");
    let what = probe::filesystem(&device)?.context("the system partition holds no filesystem the phone knows")?;
    let at = Path::new(MOUNT);
    std::fs::create_dir_all(at).context("make /mnt/system")?;
    mount::mount(&device, at, &what, &["rw".to_string()]).context("mount the system for writing")?;
    let done = (|| -> Result<()> {
        // The apps sit at the partition's root; on a system laid out with a
        // nested folder (this phone's build.prop is under system/system),
        // they sit one level below the root instead.
        let base = match at.join("system/build.prop").exists() || at.join("system/app").is_dir() || at.join("system/priv-app").is_dir() {
            true => at.join("system"),
            false => at.to_path_buf(),
        };
        let folder = base.join(APPS).join(name);
        std::fs::create_dir_all(&folder).with_context(|| format!("make {}", folder.display()))?;
        let out = folder.join(named);
        std::fs::copy(path, &out).with_context(|| format!("copy {} to {}", path.display(), out.display()))?;
        std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o644)).context("the APK's permissions")?;
        for p in [folder.as_path(), base.join(APPS).as_path()] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).context("a folder's permissions")?;
        }
        Ok(())
    })();
    let _ = mount::umount(at);
    done
}
