use anyhow::{anyhow, bail, Context, Result};
use skyward_config::DeviceConfig;
use skyward_sys::{prop, ToldOnce};
use skyward_vab::{Slot, SnapshotState};
use std::collections::HashMap;
use std::ffi::CStr;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::str::FromStr;
use std::sync::Mutex;

/// Version of this build, shown on the About page.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const CPU: &str = "/sys/devices/system/cpu";
const POWER_SUPPLY: &str = "/sys/class/power_supply";
const SYS_BLOCK: &str = "/sys/class/block";

/// What the recovery shows about the device. A source that may legitimately
/// be absent (no battery driver loaded, build properties missing from the
/// recovery ramdisk) is an `Option`; a source that exists but cannot be read
/// or parsed is an error. The installed system's partitions are the one
/// source the recovery has to do without: where their build properties
/// cannot be read, the details are as where nothing is mounted, and the
/// log says why.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceInfo {
    pub model: String,
    /// The installed ROM's own name, such as `MoKee A10`, where it says one.
    pub product: Option<String>,
    pub codename: String,
    pub soc: Option<skyward_config::Names>,
    pub cpu: Cpu,
    /// `MemTotal` in KiB.
    pub ram_kib: u64,
    /// Panel resolution as width × height in pixels.
    pub panel: Option<(u32, u32)>,
    /// Marketed screen diagonal in inches.
    pub screen: Option<f32>,
    pub os_version: Option<String>,
    pub android: Option<String>,
    /// The locale the installed system is built to start in, such as
    /// `zh-CN`.
    pub locale: Option<String>,
    /// The time zone the installed system is built to start in, by its
    /// name in the tz database, such as `Asia/Shanghai`.
    pub time_zone: Option<String>,
    pub security_patch: Option<PatchLevel>,
    pub kernel: String,
    pub storage: Storage,
    pub battery: Option<Battery>,
    pub slot: Option<Slot>,
    pub snapshot: SnapshotState,
    pub boot: Boot,
}

/// `ro.build.version.security_patch`, a calendar date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatchLevel {
    pub year: u16,
    pub month: u8,
    pub day: u8,
}

impl FromStr for PatchLevel {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self> {
        let parts: Vec<&str> = s.split('-').collect();
        let [y, m, d] = parts.as_slice() else { bail!("security patch {s:?} is not YYYY-MM-DD") };
        let level = PatchLevel { year: parse(y, "patch year")?, month: parse(m, "patch month")?, day: parse(d, "patch day")? };
        if !(1..=12).contains(&level.month) || !(1..=31).contains(&level.day) {
            bail!("security patch {s:?} is not a date");
        }
        Ok(level)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cpu {
    pub cores: u32,
    /// Highest `cpuinfo_max_freq` across cores in kHz; absent until the
    /// cpufreq driver is loaded.
    pub max_khz: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Storage {
    /// Size of the userdata partition in bytes.
    pub total: u64,
    /// Free bytes on /data, counted like `File.getFreeSpace()`, while /data
    /// is mounted.
    pub free: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charge {
    Charging,
    Discharging,
    NotCharging,
    Full,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Battery {
    pub level: u8,
    pub charge: Charge,
    /// Tenths of a degree Celsius.
    pub temp: Option<i32>,
    /// Kernel `POWER_SUPPLY_HEALTH` text such as `Good`.
    pub health: Option<String>,
    pub cycles: Option<u32>,
    /// Design capacity in µAh.
    pub design: Option<u64>,
    /// Present full-charge capacity in µAh.
    pub full: Option<u64>,
    /// Voltage in µV.
    pub voltage: Option<u64>,
    /// A charger charging it quickly, as Xiaomi's Qualcomm phones tell
    /// beside their power supplies.
    pub quick: bool,
    /// A charger or a computer powers the phone, by cable or wirelessly: a
    /// power supply besides the battery is online.
    pub plugged: bool,
}

impl Battery {
    /// Whether it charges, or is full and topped up.
    pub fn charging(&self) -> bool {
        matches!(self.charge, Charge::Charging | Charge::Full)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Boot {
    /// From `androidboot.vbmeta.device_state`.
    pub unlocked: Option<bool>,
    /// `androidboot.verifiedbootstate`: green, yellow, orange or red.
    pub verified: Option<String>,
}

pub fn collect(cfg: &DeviceConfig) -> Result<DeviceInfo> {
    collect_with(cfg, battery_now()?)
}

/// The phone's details with `battery` for the battery, read apart: by one
/// who reads it oftener than the rest, or who goes on without it where it
/// cannot be read, as the pages do when they come up.
pub fn collect_with(cfg: &DeviceConfig, battery: Option<Battery>) -> Result<DeviceInfo> {
    let d = &cfg.display;
    let unlocked = match skyward_block::boot_param("androidboot.vbmeta.device_state")?.as_deref() {
        None => None,
        Some("locked") => Some(false),
        Some("unlocked") => Some(true),
        Some(other) => bail!("androidboot.vbmeta.device_state {other:?}"),
    };
    let system = SystemProps::current()?;
    Ok(DeviceInfo {
        // The system names the exact edition; the configured model covers a
        // system whose partitions are not mounted.
        // 这台机装什么 ROM 都还是 Mi 3 / Mi 4；ROM 自己的名字另说。
        model: cfg.device.model.clone(),
        product: system.get("ro.product.marketname").or_else(|| system.get("ro.product.model")),
        codename: cfg.device.codename.clone(),
        soc: cfg.device.soc.clone(),
        cpu: cpu(Path::new(CPU))?,
        ram_kib: mem_total(&read("/proc/meminfo")?)?,
        panel: (d.width > 0 && d.height > 0).then_some((d.width, d.height)),
        screen: d.diagonal,
        os_version: rom_version(&system, cfg),
        android: system.get("ro.build.version.release"),
        locale: system.get("ro.product.locale"),
        time_zone: system.get(TIME_ZONE).filter(|zone| !zone.is_empty()),
        security_patch: system.get("ro.build.version.security_patch").map(|s| s.parse()).transpose()?,
        kernel: kernel_release()?,
        storage: storage()?,
        battery,
        slot: skyward_vab::current_slot()?,
        snapshot: skyward_vab::snapshot_state()?,
        boot: Boot { unlocked, verified: skyward_block::boot_param("androidboot.verifiedbootstate")? },
    })
}

/// The ROMs that keep their version under a prop of their own, with the name
/// each goes by. A ROM that names itself here wins over the display id, and
/// the value is read for its version alone: `crDroid-9.0-cancro` is shown
/// as `crDroid 9.0`, `EmotionUI_8.0.0` as `EMUI 8.0.0`. ROMs not listed
/// fall back to the display id, which most of them put their name in.
const NAMED_ROMS: &[(&str, &str)] = &[
    // LineageOS and the ROMs that grew out of it.
    ("ro.pixelexperience.version", "Pixel Experience"),
    ("ro.pixelos.version", "PixelOS"),
    ("ro.crdroid.version", "crDroid"),
    ("ro.arrow.version", "ArrowOS"),
    ("ro.evolution.version", "Evolution X"),
    ("ro.evolutionx.version", "Evolution X"),
    ("ro.havoc.version", "Havoc-OS"),
    ("ro.rr.version", "Resurrection Remix"),
    ("ro.omni.version", "OmniROM"),
    ("ro.aicp.version", "AICP"),
    ("ro.pa.version", "Paranoid Android"),
    ("ro.aospa.version", "AOSPA"),
    ("ro.aosip.version", "AOSiP"),
    ("ro.syberia.version", "Syberia"),
    ("ro.nusantara.version", "Nusantara"),
    ("ro.ancient.version", "Ancient"),
    ("ro.bliss.version", "Bliss"),
    ("ro.colt.version", "Colt OS"),
    ("ro.corvus.version", "Corvus"),
    ("ro.fluid.version", "Fluid"),
    ("ro.legion.version", "Legion OS"),
    ("ro.stagos.version", "StagOS"),
    ("ro.xtended.version", "Xtended"),
    ("ro.superior.version", "Superior"),
    ("ro.du.version", "Dirty Unicorns"),
    ("ro.pixys.version", "PixysOS"),
    ("ro.aex.version", "AOSPExtended"),
    ("ro.candy.version", "CandyRoms"),
    // The builds the phone's own makers ship, which name their version
    // nowhere but in a prop of the maker's: `EmotionUI_8.0.0`, `V3.0.0`.
    ("ro.build.version.emui", "EMUI"),
    ("ro.build.version.opporom", "ColorOS"),
    ("ro.build.version.oxygenos", "OxygenOS"),
    ("ro.oxygen.version", "OxygenOS"),
    ("ro.build.version.h2os", "HydrogenOS"),
    ("ro.flyme.version", "Flyme"),
    ("ro.smartisan.version", "Smartisan OS"),
    ("ro.build.version.oneui", "One UI"),
];

/// The version line the pages show for the installed ROM. ROMs whose own
/// version string does not name their maker get the name read from a prop
/// of theirs: MIUI's `V9.2.2.0.MXDCNEK` carries no `MIUI` — the ui version
/// prop is what says it; MoKee likewise. ROMs that say it themselves pass
/// the string through, cut to the part that reads as a version.
fn rom_version(system: &SystemProps, cfg: &DeviceConfig) -> Option<String> {
    // LineageOS's incremental (`261010`) carries no `LineageOS` — the
    // lineage version prop says `21.0-20261024-UNOFFICIAL-cancro`, of which
    // the display keeps the first two segments (`21.0-20261024`): the whole
    // string is too long for the version card to draw.
    if let Some(lineage) = system.get("ro.lineage.version").filter(|v| !v.trim().is_empty()) {
        let short = lineage.split('-').take(2).collect::<Vec<_>>().join("-");
        return Some(format!("LineageOS {short}"));
    }
    // dotOS names itself twice: `ro.dot.version` is the build's own long
    // string (`dotOS-R-v5.1.2-cancro-...`), `ro.dot.display.version` the
    // shorter one (`DotOS-v5.1.2-UNOFFICIAL`). Neither reads as a version
    // line on its own, and the configured `ro.build.version.incremental`
    // only says `eng.<builder>...`, which would fall back to "Android 11".
    // The `R` is dotOS 11's series name, kept as the ROM writes it.
    if let Some(dot) = system.get("ro.dot.version").or_else(|| system.get("ro.dot.display.version")).filter(|v| !v.trim().is_empty()) {
        let series = dot.split(|c: char| c == '-' || c == '_' || c == ' ').any(|part| part.eq_ignore_ascii_case("R"));
        return Some(match (version_of(&dot), series) {
            (Some(version), true) => format!("dotOS R {version}"),
            (Some(version), false) => format!("dotOS {version}"),
            (None, true) => "dotOS R".to_string(),
            (None, false) => "dotOS".to_string(),
        });
    }
    // The other ROMs that keep their version under a prop of their own,
    // named as each names itself. Without this a build only ever read as
    // whatever its display id happened to be.
    for (prop, name) in NAMED_ROMS {
        let Some(value) = system.get(prop).filter(|v| !v.trim().is_empty()) else {
            continue;
        };
        return Some(match version_of(&value) {
            Some(version) => format!("{name} {version}"),
            None => name.to_string(),
        });
    }
    let raw = system.get(&cfg.device.os_version_prop)?;
    if system.get("ro.miui.ui.version.name").is_some() {
        Some(format!("MIUI {raw}"))
    } else if let Some(mokee) = system.get("ro.mokee.version").or_else(|| system.get("ro.mk.version")) {
        // MoKee's own prop says `MK90.0-cancro-201910012222-RELEASE`: the
        // version in it (`90.0`) is what the card can draw, not the build.
        Some(match version_of(&mokee) {
            Some(version) => format!("MoKee {version}"),
            None => format!("MoKee {raw}"),
        })
    } else if !looks_like_a_build_id(&raw) {
        // A line that names its ROM itself (`AOSPExtended-6.7-cancro`,
        // `Nitrogen-OS-cancro`) keeps its first segments: the device and the
        // date after them are no part of a version.
        Some(short_line(&raw))
    } else if let Some(display) =
        system.get("ro.build.display.id").filter(|d| d.contains('-') && !looks_like_a_build_id(d))
    {
        // The configured prop reads a build id — cancro is set to
        // `ro.build.version.incremental`, which is `eng.<builder>…` or a
        // `RQ3A.210705.001` — while the ROM wrote its own name into the
        // display id. Naming that says more than naming Android.
        Some(short_line(&display))
    } else if let Some(release) = system.get("ro.build.version.release") {
        // The rest leave a build id in both: `userdebug`, `eng.xxx.20230101`,
        // a wall of test-keys. Naming the Android version says more than
        // that, and never leaves the card with a line it cannot draw.
        Some(format!("Android {release}"))
    } else {
        Some(raw)
    }
}

/// The leading segments of a line that names its ROM:
/// `AOSPExtended-6.7-cancro-20190815` → `AOSPExtended-6.7`.
fn short_line(line: &str) -> String {
    line.split('-').take(2).collect::<Vec<_>>().join("-")
}

/// The version inside a ROM's own version string: `5.1.2` in
/// `dotOS-R-v5.1.2-cancro-20211024`, `9.0` in `crDroid-9.0-cancro`, `8.0.0`
/// in `EmotionUI_8.0.0`. The maker's name, the device and the build's date
/// are left behind, and a date is looked past rather than taken for a
/// version.
fn version_of(line: &str) -> Option<String> {
    for part in line.split(|c: char| c == '-' || c == '_' || c == ' ' || c == '/') {
        let part = part.trim();
        let part = part.strip_prefix('v').or_else(|| part.strip_prefix('V')).unwrap_or(part);
        let Some(start) = part.find(|c: char| c.is_ascii_digit()) else {
            continue;
        };
        let run = &part[start..];
        let end = run.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(run.len());
        let version = run[..end].trim_end_matches('.');
        if version.is_empty() || is_a_date(version) {
            continue;
        }
        return Some(version.to_string());
    }
    None
}

/// Whether a run of digits is a build's date rather than its version:
/// `20211024`, the stamp nearly every build carries.
fn is_a_date(digits: &str) -> bool {
    digits.len() == 8 && (digits.starts_with("19") || digits.starts_with("20"))
}

/// Whether a version line reads as an AOSP build id rather than as a name.
/// The ids carry `userdebug`, `eng.`, `release-keys` or a long run of dates
/// and hashes, or read as AOSP's own `RQ3A.210705.001` — `P`/`Q`/`R` for the
/// Android release, three parts of letters, date and build number, which
/// says nothing about the ROM a phone runs.
fn looks_like_a_build_id(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("userdebug")
        || lower.contains("eng.")
        || lower.contains("test-keys")
        || lower.contains("release-keys")
        || lower.contains("dev-keys")
        || lower.starts_with("aosp_")
        || lower.contains("-user ")
    {
        return true;
    }
    let parts: Vec<&str> = raw.split('.').collect();
    if let [head, date, build] = parts[..] {
        let letters = head.chars().filter(char::is_ascii_alphabetic).count();
        return head.len() <= 6
            && !head.contains(' ')
            && letters >= 2
            && date.len() == 6
            && date.chars().all(|c| c.is_ascii_digit())
            && build.len() == 3
            && build.chars().all(|c| c.is_ascii_digit());
    }
    false
}

/// The property Android keeps its time zone under, by the zone's name in
/// the tz database: the one a build starts in among its build properties,
/// and the one set since among the properties init keeps.
const TIME_ZONE: &str = "persist.sys.timezone";

/// Where init keeps the properties that last from one start to the next,
/// from the top of the data partition.
const KEPT_PROPS: &str = "property/persistent_properties";

/// init's `PersistentProperties` from persistent_properties.proto.
#[derive(Clone, PartialEq, prost::Message)]
struct KeptProps {
    #[prost(message, repeated, tag = "1")]
    properties: Vec<KeptProp>,
}

/// Its `PersistentPropertyRecord`.
#[derive(Clone, PartialEq, prost::Message)]
struct KeptProp {
    #[prost(string, optional, tag = "1")]
    name: Option<String>,
    #[prost(string, optional, tag = "2")]
    value: Option<String>,
}

/// The time zone the installed system is set to, by its name in the tz
/// database, as init keeps it in the data partition mounted at `data`. A
/// data partition made afresh keeps none until the system has started from
/// it.
pub fn kept_time_zone(data: &Path) -> Result<Option<String>> {
    use prost::Message;
    let path = data.join(KEPT_PROPS);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    let kept = KeptProps::decode(bytes.as_slice()).with_context(|| format!("read {} as init's kept properties", path.display()))?;
    let zone = kept.properties.into_iter().find(|p| p.name.as_deref() == Some(TIME_ZONE)).and_then(|p| p.value);
    Ok(zone.filter(|zone| !zone.is_empty()))
}

/// Build properties of the system the About page describes.
enum SystemProps {
    /// Android is running and keeps them in its property area.
    Running,
    /// Recovery is running; they come from the build.prop files of the
    /// installed system's mounted partitions, none when nothing is mounted.
    Installed(HashMap<String, String>),
}

/// Why the installed system's properties could last not be read, as the
/// log was told: the details are collected again and again.
static PROPS_UNREAD: Mutex<ToldOnce> = Mutex::new(ToldOnce::new());

impl SystemProps {
    /// A recovery has to come up whatever state the installed system's
    /// partitions are in, so properties that cannot be read are none, as
    /// where nothing is mounted, and the log is told why.
    fn current() -> Result<SystemProps> {
        if !skyward_config::ramdisk::in_recovery() {
            return Ok(SystemProps::Running);
        }
        let read = match skyward_vab::current_slot()? {
            Some(slot) => installed_props(slot),
            // 非A/B 的机器没有槽位：system 分区只有一份，挂上读它的
            // build.prop，读完摘下。
            None => unmounted_props(),
        };
        let why = read.as_ref().err().map(|e| format!("{e:#}"));
        if PROPS_UNREAD.lock().expect("nothing panics while it is held").untold(why.as_deref()) {
            skyward_sys::kmsg(&format!("the installed system's properties could not be read, and the phone's details go without them: {}", why.unwrap_or_default()))?;
        }
        Ok(SystemProps::Installed(read.unwrap_or_default()))
    }

    fn get(&self, name: &str) -> Option<String> {
        match self {
            SystemProps::Running => prop(name),
            SystemProps::Installed(props) => props.get(name).cloned(),
        }
    }
}

/// The order init reads build.prop files in at boot; later files override
/// earlier ones.
const PROP_ORDER: [&str; 8] = ["system", "system_ext", "system_dlkm", "vendor", "vendor_dlkm", "odm_dlkm", "odm", "product"];

/// What init names the properties the bootloader passes.
const BOOT_PROPS: &str = "ro.boot.";

/// The installed system's properties from its mounted partitions, in
/// init's order. Partitions init does not list, such as Xiaomi's mi_ext,
/// come after the ones it does. Init has the properties the bootloader
/// passes before it reads any of these, and a file may import another named
/// after them, as Xiaomi's odm imports what each hardware version sets; so
/// they come first here too, the same in a recovery as in the system.
/// The build properties of a phone without slots: system (and vendor, where
/// it has one) mounted read-only just long enough to read their
/// build.prop files, in the order init reads them in, then let go.
fn unmounted_props() -> Result<HashMap<String, String>> {
    let by_name = Path::new(skyward_block::BY_NAME);
    let mut props = HashMap::new();
    for (part, files) in
        [("system", &["build.prop", "system/build.prop"][..]), ("vendor", &["default.prop", "build.prop"][..])]
    {
        if !by_name.join(part).try_exists()? {
            continue;
        }
        let at = Path::new("/").join(part);
        let own = !skyward_block::mount::is_mount_point(&at)?;
        if own {
            skyward_block::mount::mount_ro(&by_name.join(part), &at)
                .with_context(|| format!("mount {} to read its build properties", part))?;
        }
        for f in files {
            let path = at.join(f);
            match fs::metadata(&path) {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e).with_context(|| format!("stat {}", path.display())),
                Ok(_) => {}
            }
            rsproperties::load_properties_from_file(&path, None, "u:r:init:s0", &mut props)
                .with_context(|| format!("read {}", path.display()))?;
        }
        if own {
            let _ = skyward_block::mount::umount(&at);
        }
    }
    Ok(props)
}

pub fn installed_props(slot: Slot) -> Result<HashMap<String, String>> {
    let base = |m: &skyward_vab::Mounted| -> String {
        m.partition.strip_suffix(slot.suffix()).expect("mounted partitions carry the slot suffix").to_string()
    };
    let mut parts = skyward_vab::mounted_partitions(slot)?;
    parts.sort_by_key(|m| PROP_ORDER.iter().position(|b| *b == base(m)).unwrap_or(PROP_ORDER.len()));
    let mut props: HashMap<String, String> = skyward_sys::props(BOOT_PROPS).into_iter().collect();
    for m in &parts {
        let files: &[&str] = match base(m).as_str() {
            "system" => &["system/build.prop"],
            "vendor" => &["default.prop", "build.prop"],
            _ => &["etc/build.prop"],
        };
        for f in files {
            let path = m.mount_point.join(f);
            match fs::metadata(&path) {
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e).with_context(|| format!("stat {}", path.display())),
                Ok(_) => {}
            }
            rsproperties::load_properties_from_file(&path, None, "u:r:init:s0", &mut props)
                .with_context(|| format!("read {}", path.display()))?;
        }
    }
    Ok(props)
}

fn read(path: impl AsRef<Path>) -> Result<String> {
    let p = path.as_ref();
    Ok(fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?.trim().to_string())
}

/// `None` when the file does not exist; any other failure is an error.
fn read_opt(path: impl AsRef<Path>) -> Result<Option<String>> {
    let p = path.as_ref();
    match fs::read_to_string(p) {
        Ok(s) => Ok(Some(s.trim().to_string())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", p.display())),
    }
}

fn parse<T: FromStr>(s: &str, what: &str) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    s.parse().map_err(|e| anyhow!("{what}: {s:?}: {e}"))
}

fn parse_opt<T: FromStr>(path: impl AsRef<Path>, what: &str) -> Result<Option<T>>
where
    T::Err: std::fmt::Display,
{
    read_opt(path)?.map(|s| parse(&s, what)).transpose()
}

fn cpu(root: &Path) -> Result<Cpu> {
    let ids = cpulist(&read(root.join("possible"))?)?;
    let mut max_khz: Option<u32> = None;
    for id in &ids {
        let path = root.join(format!("cpu{id}/cpufreq/cpuinfo_max_freq"));
        if let Some(khz) = parse_opt::<u32>(&path, "cpuinfo_max_freq")? {
            max_khz = Some(max_khz.map_or(khz, |m| m.max(khz)));
        }
    }
    Ok(Cpu { cores: ids.len() as u32, max_khz })
}

/// Kernel cpulist syntax: comma-separated ids and inclusive ranges (`0-3,6`).
fn cpulist(s: &str) -> Result<Vec<u32>> {
    let mut ids = Vec::new();
    for part in s.split(',') {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b): (u32, u32) = (parse(a, "cpulist")?, parse(b, "cpulist")?);
                if a > b {
                    bail!("cpulist range {part:?} runs backwards");
                }
                ids.extend(a..=b);
            }
            None => ids.push(parse(part, "cpulist")?),
        }
    }
    Ok(ids)
}

fn mem_total(meminfo: &str) -> Result<u64> {
    let line = meminfo
        .lines()
        .find(|l| l.starts_with("MemTotal:"))
        .ok_or_else(|| anyhow!("MemTotal missing from /proc/meminfo"))?;
    let kib = line["MemTotal:".len()..]
        .trim()
        .strip_suffix("kB")
        .ok_or_else(|| anyhow!("MemTotal is not in kB: {line:?}"))?;
    parse(kib.trim(), "MemTotal")
}

fn kernel_release() -> Result<String> {
    let mut u: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut u) } != 0 {
        return Err(std::io::Error::last_os_error()).context("uname");
    }
    let release = unsafe { CStr::from_ptr(u.release.as_ptr()) };
    Ok(release.to_str().context("kernel release is not UTF-8")?.to_string())
}

pub fn storage() -> Result<Storage> {
    let link = Path::new(skyward_block::BY_NAME).join("userdata");
    let dev = fs::canonicalize(&link).with_context(|| format!("resolve {}", link.display()))?;
    let name = dev.file_name().ok_or_else(|| anyhow!("{} has no device name", dev.display()))?;
    let sectors: u64 = parse(&read(Path::new(SYS_BLOCK).join(name).join("size"))?, "block size")?;
    let data = Path::new("/data");
    let free = if is_mountpoint(data)? { Some(skyward_block::mount::space(data).context("read the room in /data")?.free) } else { None };
    Ok(Storage { total: sectors * 512, free })
}

/// The room left in /data at this moment: the device details are gathered
/// before the partition is opened, so pages drawn later ask again.
pub fn data_free_now() -> Option<u64> {
    skyward_block::mount::space(Path::new("/data")).ok().map(|s| s.free)
}

/// A directory is a mountpoint when it lives on a different filesystem from
/// its parent.
fn is_mountpoint(path: &Path) -> Result<bool> {
    let parent = path.parent().ok_or_else(|| anyhow!("{} has no parent", path.display()))?;
    let here = fs::metadata(path).with_context(|| format!("stat {}", path.display()))?;
    let up = fs::metadata(parent).with_context(|| format!("stat {}", parent.display()))?;
    Ok(here.dev() != up.dev())
}

/// The battery as it is now.
pub fn battery_now() -> Result<Option<Battery>> {
    battery(Path::new(POWER_SUPPLY))
}

/// The first power supply whose type is `Battery`; `None` while no fuel-gauge
/// driver is loaded.
fn battery(root: &Path) -> Result<Option<Battery>> {
    let entries = match fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("read {}", root.display())),
    };
    let mut dirs: Vec<_> = entries.map(|e| e.map(|e| e.path())).collect::<Result<_, _>>()?;
    dirs.sort();
    let mut first = None;
    let mut plugged = false;
    for dir in dirs {
        match read_opt(dir.join("type"))?.as_deref() {
            Some("Battery") => {
                first.get_or_insert(dir);
            }
            Some(_) => plugged |= online(&dir)?,
            None => {}
        }
    }
    let Some(dir) = first else { return Ok(None) };
    let charge = match read(dir.join("status"))?.as_str() {
        "Charging" => Charge::Charging,
        "Discharging" => Charge::Discharging,
        "Not charging" => Charge::NotCharging,
        "Full" => Charge::Full,
        "Unknown" => Charge::Unknown,
        other => bail!("{}: status {other:?}", dir.display()),
    };
    Ok(Some(Battery {
        level: parse(&read(dir.join("capacity"))?, "capacity")?,
        charge,
        temp: parse_opt(dir.join("temp"), "temp")?,
        health: read_opt(dir.join("health"))?,
        cycles: parse_opt(dir.join("cycle_count"), "cycle_count")?,
        design: parse_opt(dir.join("charge_full_design"), "charge_full_design")?,
        full: parse_opt(dir.join("charge_full"), "charge_full")?,
        voltage: parse_opt(dir.join("voltage_now"), "voltage_now")?,
        // How quickly the charger charges: 0 normally, then fast, flash,
        // turbo and super, which the stock SystemUI all counts quick.
        quick: parse_opt::<u8>(root.with_file_name("qcom-battery").join("quick_charge_type"), "quick_charge_type")?.is_some_and(|k| (1..=4).contains(&k)),
        plugged,
    }))
}

/// Whether the power supply in `dir` says a charger or a computer is
/// attached to it.
fn online(dir: &Path) -> Result<bool> {
    let path = dir.join("online");
    said_online(fs::read_to_string(&path)).with_context(|| format!("read {}", path.display()))
}

/// What a power supply's `online` file says, as reading it went. A supply
/// without one has no say, and one whose driver cannot tell yet, as
/// Qualcomm's USB-C connector cannot early in a boot, answers "try again":
/// either is taken as offline, and the next reading asks again.
fn said_online(read: std::io::Result<String>) -> std::io::Result<bool> {
    match read {
        Ok(s) => Ok(s.trim() == "1"),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::WouldBlock) => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpulist_ranges_and_singles() {
        assert_eq!(cpulist("0-7").unwrap(), (0..8).collect::<Vec<_>>());
        assert_eq!(cpulist("0-3,6,8-9").unwrap(), vec![0, 1, 2, 3, 6, 8, 9]);
        assert_eq!(cpulist("0").unwrap(), vec![0]);
        assert!(cpulist("3-1").is_err());
        assert!(cpulist("").is_err());
    }

    #[test]
    fn mem_total_from_meminfo() {
        // Values reported by a Xiaomi 17 Ultra.
        let text = "MemTotal:       15472464 kB\nMemFree:         2381608 kB\n";
        assert_eq!(mem_total(text).unwrap(), 15_472_464);
        assert!(mem_total("MemFree: 1 kB\n").is_err());
    }

    #[test]
    fn the_time_zone_the_system_is_set_to_is_read_from_what_init_keeps() {
        use prost::Message;
        let record = |name: &str, value: &str| KeptProp { name: Some(name.into()), value: Some(value.into()) };
        let data = tempfile::tempdir().unwrap();
        assert_eq!(kept_time_zone(data.path()).unwrap(), None, "a data partition made afresh");
        let file = data.path().join(KEPT_PROPS);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let kept = KeptProps { properties: vec![record("persist.sys.locale", "tr-TR"), record(TIME_ZONE, "Europe/Istanbul"), record("persist.sys.timezone_confidence", "100")] };
        fs::write(&file, kept.encode_to_vec()).unwrap();
        assert_eq!(kept_time_zone(data.path()).unwrap().as_deref(), Some("Europe/Istanbul"));
        fs::write(&file, KeptProps { properties: vec![record("persist.sys.locale", "tr-TR"), record(TIME_ZONE, "")] }.encode_to_vec()).unwrap();
        assert_eq!(kept_time_zone(data.path()).unwrap(), None, "a system that has set none");
        fs::write(&file, [0xff, 0xff, 0xff]).unwrap();
        assert!(kept_time_zone(data.path()).is_err(), "a file that is not init's");
    }

    #[test]
    fn patch_level_parses_dates_only() {
        let p: PatchLevel = "2026-10-01".parse().unwrap();
        assert_eq!(p, PatchLevel { year: 2026, month: 10, day: 1 });
        assert!("2026-13-01".parse::<PatchLevel>().is_err());
        assert!("2026-10".parse::<PatchLevel>().is_err());
        assert!("October 2026".parse::<PatchLevel>().is_err());
    }

    #[test]
    fn kernel_release_is_readable() {
        assert!(!kernel_release().unwrap().is_empty());
    }

    #[test]
    fn a_battery_charged_quickly_says_so_beside_the_power_supplies() {
        // The 17 Ultra's in the recovery, on a charger it charges slowly on.
        let class = tempfile::tempdir().unwrap();
        let supplies = class.path().join("power_supply");
        let bat = supplies.join("battery");
        fs::create_dir_all(&bat).unwrap();
        for (name, value) in [("type", "Battery"), ("status", "Charging"), ("capacity", "96"), ("temp", "377")] {
            fs::write(bat.join(name), format!("{value}\n")).unwrap();
        }
        let b = battery(&supplies).unwrap().expect("a battery");
        assert_eq!((b.level, b.temp, b.quick), (96, Some(377), false), "a phone that does not tell charges as it may");
        let qcom = class.path().join("qcom-battery");
        fs::create_dir_all(&qcom).unwrap();
        fs::write(qcom.join("quick_charge_type"), "0\n").unwrap();
        assert!(!battery(&supplies).unwrap().expect("a battery").quick);
        fs::write(qcom.join("quick_charge_type"), "3\n").unwrap();
        assert!(battery(&supplies).unwrap().expect("a battery").quick, "turbo charging is quick");
    }

    #[test]
    fn the_phone_is_plugged_in_while_a_power_supply_besides_the_battery_is_online() {
        // The 13 Ultra's power supplies in the recovery.
        let class = tempfile::tempdir().unwrap();
        let supplies = class.path().join("power_supply");
        let supply = |name: &str, files: &[(&str, &str)]| {
            let dir = supplies.join(name);
            fs::create_dir_all(&dir).unwrap();
            for (file, value) in files {
                fs::write(dir.join(file), format!("{value}\n")).unwrap();
            }
        };
        supply("battery", &[("type", "Battery"), ("status", "Discharging"), ("capacity", "80")]);
        supply("usb", &[("type", "USB"), ("online", "0")]);
        supply("wireless", &[("type", "Wireless"), ("online", "0")]);
        supply("ucsi-source-psy-soc:qcom,pmic_glink:qcom,ucsi1", &[("type", "USB"), ("online", "0")]);
        assert!(!battery(&supplies).unwrap().expect("a battery").plugged, "on its battery alone");
        supply("usb", &[("type", "USB_PD"), ("online", "1")]);
        supply("ucsi-source-psy-soc:qcom,pmic_glink:qcom,ucsi1", &[("online", "1")]);
        assert!(battery(&supplies).unwrap().expect("a battery").plugged, "on a charger's cable");
        supply("usb", &[("type", "USB"), ("online", "0")]);
        supply("ucsi-source-psy-soc:qcom,pmic_glink:qcom,ucsi1", &[("online", "0")]);
        supply("wireless", &[("online", "1")]);
        assert!(battery(&supplies).unwrap().expect("a battery").plugged, "on a wireless charger");
    }

    #[test]
    fn a_power_supply_that_cannot_tell_yet_is_taken_as_offline() {
        use std::io::Error;
        assert!(said_online(Ok("1\n".into())).unwrap());
        assert!(!said_online(Ok("0\n".into())).unwrap());
        assert!(!said_online(Err(Error::from(ErrorKind::WouldBlock))).unwrap(), "Qualcomm's USB-C connector early in a boot");
        assert!(!said_online(Err(Error::from(ErrorKind::NotFound))).unwrap(), "a supply without the file");
        assert!(said_online(Err(Error::from(ErrorKind::PermissionDenied))).is_err(), "anything else is an error");
    }
}
