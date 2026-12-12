use anyhow::{anyhow, bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub mod modprobe;

/// Where a module source's files are in the recovery: the vendor_boot
/// ramdisk's modules under /lib/modules, the vendor_dlkm and vendor
/// partitions where they are mounted, and the kernel's own modules in
/// system_dlkm, which it also keeps in one folder.
pub fn source_dir(source: &str) -> Result<PathBuf> {
    Ok(PathBuf::from(match source {
        "vendor_boot" => "/lib/modules",
        "vendor_dlkm" => "/vendor_dlkm/lib/modules",
        "vendor" => "/vendor/lib/modules",
        "system_dlkm" => "/system_dlkm/flatten/lib/modules",
        _ => bail!("unknown module source {source:?}"),
    }))
}

/// Load `names` (module names without `.ko`) with their dependencies. Each
/// comes from the first of `dirs` that holds it, and its dependencies from
/// that directory's modules.dep; a module the kernel already has counts as
/// loaded. Returns the files loaded, dependencies first.
///
/// An older ROM may ship a module as a symlink to an absolute path such as
/// `/system/lib/modules/pronto/pronto_wlan.ko`, which dangles once the
/// partition is mounted somewhere else (the recovery mounts it under
/// /skyward/wlan). Such an entry still counts as present, and
/// `resolve_path` follows it through the mount.
pub fn load(dirs: &[PathBuf], names: &[String]) -> Result<Vec<PathBuf>> {
    let mut loaded = Vec::new();
    for name in names {
        let file = format!("{name}.ko");
        let dir = dirs
            .iter()
            .find(|d| d.join(&file).symlink_metadata().is_ok())
            .ok_or_else(|| anyhow!("{file} is in none of {dirs:?}"))?;
        let graph = parse_dep(dir)?;
        for m in graph.load_order(std::slice::from_ref(&file)) {
            let path = graph
                .resolve_path(&m)
                .ok_or_else(|| anyhow!("{m} is listed in {}/modules.dep but missing", dir.display()))?;
            insmod(&path, "")?;
            loaded.push(path);
        }
    }
    Ok(loaded)
}

/// A `modules.dep` graph: each module file mapped to the module files it
/// depends on. Keys and values are reduced to bare file names so the graph is
/// independent of where the modules were sourced from (GKI devices keep them
/// in several places: vendor_boot ramdisk, vendor_dlkm, vendor).
#[derive(Debug, Default)]
pub struct ModuleGraph {
    pub base: PathBuf,
    pub deps: BTreeMap<String, Vec<String>>,
}

/// Read `base/modules.dep`. A ROM that ships none (YunOS 4.4 and other old
/// layouts keep a bare folder of modules) gives an empty graph: each module
/// then loads on its own, with no dependency order to honour, which is right
/// for the single self-contained driver those ROMs carry.
pub fn parse_dep(base: impl AsRef<Path>) -> Result<ModuleGraph> {
    let base = base.as_ref().to_path_buf();
    let dep_path = base.join("modules.dep");
    let text = match fs::read_to_string(&dep_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ModuleGraph { base, deps: BTreeMap::new() });
        }
        Err(e) => return Err(e).with_context(|| format!("read {}", dep_path.display())),
    };
    let mut deps = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((lhs, rhs)) = line.split_once(':') else {
            continue;
        };
        let name = basename(lhs.trim());
        let ds = rhs.split_whitespace().map(basename).collect();
        deps.insert(name, ds);
    }
    Ok(ModuleGraph { base, deps })
}

fn basename(p: &str) -> String {
    Path::new(p)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string())
}

impl ModuleGraph {
    /// Topologically ordered load list. With an empty `requested`, every module
    /// in the graph is scheduled; otherwise only the requested modules and
    /// their transitive dependencies, dependencies first.
    pub fn load_order(&self, requested: &[String]) -> Vec<String> {
        let mut order = Vec::new();
        let mut seen = BTreeSet::new();
        let list: Vec<String> = if requested.is_empty() {
            self.deps.keys().cloned().collect()
        } else {
            requested.to_vec()
        };
        for m in list {
            self.visit(&m, &mut seen, &mut order);
        }
        order
    }

    fn visit(&self, m: &str, seen: &mut BTreeSet<String>, order: &mut Vec<String>) {
        if !seen.insert(m.to_string()) {
            return;
        }
        if let Some(ds) = self.deps.get(m) {
            for d in ds {
                self.visit(d, seen, order);
            }
        }
        order.push(m.to_string());
    }

    pub fn resolve_path(&self, module: &str) -> Option<PathBuf> {
        let direct = self.base.join(module);
        if direct.exists() {
            return Some(direct);
        }
        // The entry may be a symlink to an absolute path the ROM used when it
        // was the running system, such as /system/lib/modules/pronto/x.ko.
        // The partition is mounted elsewhere in the recovery, so read the
        // target and map it back under the same mount point.
        if let Ok(target) = fs::read_link(&direct) {
            if let Some(found) = self.follow_absolute(&target) {
                return Some(found);
            }
        }
        find_file(&self.base, module)
    }

    /// Where a symlink target that starts at `/system` or `/vendor` lives
    /// once the partition is mounted somewhere else. The partition's files
    /// are the same below that prefix, so the part of the target below it is
    /// looked for under each ancestor of the module folder until one holds it.
    ///
    /// e.g. target = /system/lib/modules/pronto/pronto_wlan.ko
    ///      base   = /skyward/wlan/system/lib/modules
    ///   ->  /skyward/wlan/system/lib/modules/pronto/pronto_wlan.ko
    fn follow_absolute(&self, target: &Path) -> Option<PathBuf> {
        let rest = target
            .strip_prefix("/system")
            .or_else(|_| target.strip_prefix("/vendor"))
            .ok()?;
        for mount in self.base.ancestors() {
            let candidate = mount.join(rest);
            if candidate.exists() {
                return Some(candidate);
            }
        }
        None
    }
}

fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let rd = fs::read_dir(dir).ok()?;
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(f) = find_file(&p, name) {
                return Some(f);
            }
        } else if p.file_name().map(|s| s == name).unwrap_or(false) {
            return Some(p);
        }
    }
    None
}

/// Hand the open module `file` to the kernel with the settings `params`.
///
/// `finit_module` came in with 3.8; on the 3.4 kernels of phones this old
/// the syscall number it takes means something else and answers EPERM, so
/// the image is handed over the way those kernels do it, `init_module`,
/// which reads the whole module from memory.
#[cfg(target_os = "android")]
fn finit_module(file: &fs::File, params: &str) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    let settings = std::ffi::CString::new(params).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let rc = unsafe { libc::syscall(libc::SYS_finit_module, file.as_raw_fd(), settings.as_ptr(), 0 as libc::c_int) };
    if rc == 0 {
        return Ok(());
    }
    let first = std::io::Error::last_os_error();
    match first.raw_os_error() {
        Some(libc::ENOSYS) | Some(libc::EPERM) | Some(libc::EINVAL) => {}
        _ => return Err(first),
    }
    let image = fs::read(file_path(file))?;
    let rc = unsafe {
        libc::syscall(libc::SYS_init_module, image.as_ptr(), image.len() as libc::c_ulong, settings.as_ptr())
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Where an open file is, for the call that needs the module itself.
#[cfg(target_os = "android")]
fn file_path(file: &fs::File) -> std::path::PathBuf {
    use std::os::unix::io::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap_or_default()
}

#[cfg(not(target_os = "android"))]
fn finit_module(_file: &fs::File, _params: &str) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "modules are loaded only on the phone"))
}

pub fn insmod(path: impl AsRef<Path>, params: &str) -> Result<()> {
    let path = path.as_ref();
    let f = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    match finit_module(&f, params) {
        Ok(()) => Ok(()),
        // Already loaded is success for our purposes.
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
        // A driver the kernel already carries, built in, is not loaded
        // again — but only once the kernel has shown it cannot load
        // anything at all. The 3.4 kernels of phones this old may have no
        // module support (`/proc/modules` missing, every load answered
        // ENOSYS), and their `/sys/module` still lists what is built in.
        // Never skip before the attempt, though: a name in `/sys/module`
        // can also be a stub whose code never runs, and skipping that
        // turns a failed load into a silent fake success.
        Err(_)
            if !Path::new("/proc/modules").exists()
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|name| Path::new("/sys/module").join(name).exists()) =>
        {
            Ok(())
        }
        Err(e) => Err(e).with_context(|| format!("finit_module {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_dependencies_first() {
        let mut deps = BTreeMap::new();
        deps.insert("a.ko".to_string(), vec!["b.ko".to_string()]);
        deps.insert("b.ko".to_string(), vec!["c.ko".to_string()]);
        deps.insert("c.ko".to_string(), vec![]);
        let g = ModuleGraph { base: PathBuf::new(), deps };
        let order = g.load_order(&["a.ko".to_string()]);
        assert_eq!(order, vec!["c.ko", "b.ko", "a.ko"]);
    }

    #[test]
    fn strips_paths_to_basenames() {
        assert_eq!(basename("kernel/drivers/foo/bar.ko"), "bar.ko");
    }
}
