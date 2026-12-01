//! The status bar: a strip along the bottom (or top) of the window showing
//! things about the focused pane and the machine — directory, git branch,
//! running program, clock, CPU, memory, battery.
//!
//! What it shows is a comma-separated list of components (`directory, git,
//! spacer, clock`). Nothing here runs a program: the git branch is read
//! from the repository's files, the rest comes from system calls.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::layout::Rect;
use crate::render::{Gpu, Inst};
use crate::theme;

/// Bar height in points.
pub const HEIGHT_PT: f32 = 24.0;
/// How often the machine's numbers are sampled again.
pub const REFRESH: Duration = Duration::from_secs(2);

pub const DEFAULT: &str = "directory, git, job, spacer, cpu, memory, clock";

#[derive(Clone, PartialEq, Debug)]
pub enum Component {
    Directory,
    Git,
    Job,
    User,
    Host,
    Size,
    Clock,
    Cpu,
    Memory,
    Battery,
    /// Flexible space: what follows is pushed to the right.
    Spacer,
    Text(String),
}

/// Component names as written in the config, with what each shows.
pub const NAMES: &[(&str, &str)] = &[
    ("directory", "current directory"),
    ("git", "git branch"),
    ("job", "running program"),
    ("user", "user name"),
    ("host", "host name"),
    ("size", "columns × rows"),
    ("clock", "time"),
    ("cpu", "CPU use"),
    ("memory", "memory in use"),
    ("battery", "battery charge"),
    ("spacer", "pushes the rest to the right"),
];

/// Parse a component list. Anything that is not a component's name is shown
/// as written (quotes around it are dropped).
pub fn parse(list: &str) -> Vec<Component> {
    list.split(',')
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .map(|word| match word.to_lowercase().as_str() {
            "directory" | "cwd" => Component::Directory,
            "git" => Component::Git,
            "job" => Component::Job,
            "user" => Component::User,
            "host" => Component::Host,
            "size" => Component::Size,
            "clock" | "time" => Component::Clock,
            "cpu" => Component::Cpu,
            "memory" | "mem" => Component::Memory,
            "battery" => Component::Battery,
            "spacer" => Component::Spacer,
            _ => {
                let quoted = word.len() >= 2 && word.starts_with('"') && word.ends_with('"');
                Component::Text(if quoted { word[1..word.len() - 1].to_string() } else { word.to_string() })
            }
        })
        .collect()
}

/// What the focused pane contributes.
#[derive(Default)]
pub struct Context<'a> {
    pub cwd: Option<&'a Path>,
    pub job: Option<String>,
    /// The host the shell says it is on (shell integration), if any.
    pub host: Option<&'a str>,
    pub size: (usize, usize),
}

/// The machine's side: sampled every couple of seconds, never per frame.
#[derive(Default)]
pub struct System {
    sampled: Option<Instant>,
    ticks: Option<[u32; 4]>,
    pub cpu: Option<f32>,
    /// Bytes in use and bytes installed.
    pub memory: Option<(u64, u64)>,
    /// Percent charged, and whether it is charging.
    pub battery: Option<(u8, bool)>,
    /// (hours, minutes) of local time.
    pub clock: Option<(u32, u32)>,
    git: Option<(PathBuf, Option<String>)>,
}

impl System {
    /// Sample again if the last sample is old. Only what is shown is asked
    /// for.
    pub fn refresh(&mut self, components: &[Component], cwd: Option<&Path>, now: Instant) {
        let has = |c: Component| components.contains(&c);
        // The branch follows the directory at once.
        if has(Component::Git) && self.git.as_ref().map(|(dir, _)| dir.as_path()) != cwd {
            self.git = cwd.map(|dir| (dir.to_path_buf(), git_branch(dir)));
        }
        if self.sampled.is_some_and(|at| now.duration_since(at) < REFRESH) {
            return;
        }
        self.sampled = Some(now);
        if has(Component::Git) {
            self.git = cwd.map(|dir| (dir.to_path_buf(), git_branch(dir)));
        }
        if has(Component::Cpu) {
            let ticks = sys::cpu_ticks();
            if let (Some(old), Some(new)) = (self.ticks, ticks) {
                self.cpu = cpu_use(old, new).or(self.cpu);
            }
            self.ticks = ticks;
        }
        if has(Component::Memory) {
            self.memory = sys::memory();
        }
        if has(Component::Battery) {
            self.battery = sys::battery();
        }
        self.clock = sys::local_time();
    }

    fn branch(&self) -> Option<&str> {
        self.git.as_ref()?.1.as_deref()
    }
}

/// Share of the time between two samples the processors were busy.
/// Ticks are (user, system, idle, nice) and wrap around.
fn cpu_use(old: [u32; 4], new: [u32; 4]) -> Option<f32> {
    let d: Vec<u64> = (0..4).map(|i| new[i].wrapping_sub(old[i]) as u64).collect();
    let total: u64 = d.iter().sum();
    (total > 0).then(|| (d[0] + d[1] + d[3]) as f32 / total as f32)
}

/// The branch checked out in the repository holding `dir` (or a commit's
/// short hash), read from its files.
pub fn git_branch(dir: &Path) -> Option<String> {
    // Only small regular files are read: a repository cannot make this
    // block or swallow memory.
    let read = |path: &Path| {
        let meta = std::fs::metadata(path).ok()?;
        (meta.is_file() && meta.len() <= 4096).then(|| std::fs::read_to_string(path).ok())?
    };
    for dir in dir.ancestors() {
        let dot = dir.join(".git");
        let Ok(meta) = std::fs::metadata(&dot) else { continue };
        let head = if meta.is_dir() {
            dot.join("HEAD")
        } else {
            // A worktree or submodule: `.git` is a file naming the real one.
            let text = read(&dot)?;
            dir.join(text.trim().strip_prefix("gitdir:")?.trim()).join("HEAD")
        };
        let head = read(&head)?;
        let head = head.trim();
        let name: String = match head.strip_prefix("ref: refs/heads/") {
            Some(branch) => branch.chars().filter(|c| !c.is_control()).collect(),
            None => head.chars().filter(char::is_ascii_hexdigit).take(7).collect(),
        };
        return (!name.is_empty()).then_some(name);
    }
    None
}

/// This machine's name.
pub fn host_name() -> Option<String> {
    sys::host_name()
}

/// `path` with the home directory written as `~`.
pub fn short_path(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// A long path keeps its end, where the difference is: `…/zero/src/shell`.
fn tail(path: String, max: usize) -> String {
    if path.chars().count() <= max {
        return path;
    }
    let parts: Vec<&str> = path.split('/').collect();
    let mut kept = parts.len() - 1;
    let mut len = parts[kept].chars().count() + 2;
    while kept > 1 && len + parts[kept - 1].chars().count() + 1 <= max {
        kept -= 1;
        len += parts[kept].chars().count() + 1;
    }
    format!("…/{}", parts[kept..].join("/"))
}

fn gigabytes(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

/// The bar's contents: `Some(text)` per component with something to show,
/// `None` for a spacer.
pub fn items(components: &[Component], ctx: &Context, system: &System) -> Vec<Option<String>> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    components
        .iter()
        .filter_map(|component| {
            let text = match component {
                Component::Spacer => return Some(None),
                Component::Directory => tail(short_path(ctx.cwd?, home.as_deref()), 48),
                Component::Git => format!("⎇ {}", system.branch()?),
                Component::Job => ctx.job.clone()?,
                Component::User => std::env::var("USER").ok()?,
                Component::Host => match ctx.host.filter(|h| !h.is_empty()) {
                    Some(host) => host.to_string(),
                    None => sys::host_name()?,
                },
                Component::Size => format!("{}×{}", ctx.size.0, ctx.size.1),
                Component::Clock => {
                    let (h, m) = system.clock?;
                    format!("{h:02}:{m:02}")
                }
                Component::Cpu => format!("CPU {:.0}%", system.cpu? * 100.0),
                Component::Memory => {
                    let (used, total) = system.memory?;
                    format!("Mem {:.1}/{:.0} GB", gigabytes(used), gigabytes(total))
                }
                Component::Battery => {
                    let (percent, charging) = system.battery?;
                    format!("{} {percent}%", if charging { "Charging" } else { "Battery" })
                }
                Component::Text(text) => text.clone(),
            };
            (!text.is_empty()).then_some(Some(text))
        })
        .collect()
}

/// Where each item's text goes: (index into `items`, x, room). Spacers share
/// the room left over; with none, everything sits on the left. What does
/// not fit is cut short, then left out.
fn place(widths: &[Option<f32>], left: f32, right: f32, gap: f32) -> Vec<(usize, f32, f32)> {
    let spacers = widths.iter().filter(|w| w.is_none()).count();
    // Gaps separate neighbouring texts; a spacer is at least a gap wide.
    let gaps = widths.windows(2).filter(|pair| pair[0].is_some() && pair[1].is_some()).count();
    let used: f32 = widths.iter().flatten().sum::<f32>() + gap * gaps as f32;
    let stretch = if spacers > 0 { ((right - left - used) / spacers as f32).max(gap) } else { 0.0 };
    let mut out = Vec::new();
    let mut x = left;
    let mut gap_due = false;
    for (i, width) in widths.iter().enumerate() {
        match width {
            None => {
                x += stretch;
                gap_due = false;
            }
            Some(width) => {
                if gap_due {
                    x += gap;
                }
                let room = right - x;
                if room < gap {
                    break;
                }
                // (A little over, so rounding never cuts a text that fits.)
                out.push((i, x.round(), (room + 1.0).min(*width + 1.0)));
                x += width;
                gap_due = true;
            }
        }
    }
    out
}

/// Draw the bar. `at_top` puts the edge it shares with the terminal below.
pub fn draw(gpu: &mut Gpu, out: &mut Vec<Inst>, bar: Rect, items: &[Option<String>], at_top: bool) {
    let t = gpu.config.theme.clone();
    let s = gpu.scale;
    let line = s.round().max(1.0);
    gpu.rect(out, bar, theme::rgba(t.tab_bar(), 1.0));
    let edge_y = if at_top { bar.y + bar.h - line } else { bar.y };
    gpu.rect(out, Rect { y: edge_y, h: line, ..bar }, theme::rgba(t.divider(), 1.0));

    let pad = (12.0 * s).round();
    let gap = (18.0 * s).round();
    let widths: Vec<Option<f32>> = items.iter().map(|item| item.as_ref().map(|text| gpu.ui_text_width(text))).collect();
    let center = bar.y + bar.h / 2.0;
    let color = theme::rgba(t.tab_inactive_fg(), 1.0);
    for (i, x, room) in place(&widths, bar.x + pad, bar.x + bar.w - pad, gap) {
        if let Some(text) = &items[i] {
            gpu.ui_text(out, text, x, center, room, color);
        }
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use std::ffi::{c_char, c_int, c_long, c_void, CStr};

    use core_foundation::array::{CFArray, CFArrayRef};
    use core_foundation::base::{CFType, CFTypeRef, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;

    #[repr(C)]
    struct Tm {
        sec: c_int,
        min: c_int,
        hour: c_int,
        mday: c_int,
        mon: c_int,
        year: c_int,
        wday: c_int,
        yday: c_int,
        isdst: c_int,
        gmtoff: c_long,
        zone: *const c_char,
    }

    extern "C" {
        fn mach_host_self() -> u32;
        fn host_statistics(host: u32, flavor: c_int, info: *mut u32, count: *mut u32) -> c_int;
        fn host_statistics64(host: u32, flavor: c_int, info: *mut u32, count: *mut u32) -> c_int;
        fn sysctlbyname(name: *const c_char, old: *mut c_void, old_len: *mut usize, new: *mut c_void, new_len: usize) -> c_int;
        fn sysconf(name: c_int) -> c_long;
        fn time(out: *mut c_long) -> c_long;
        fn localtime_r(time: *const c_long, out: *mut Tm) -> *mut Tm;
        fn gethostname(name: *mut c_char, len: usize) -> c_int;
    }

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
        fn IOPSCopyPowerSourcesList(blob: CFTypeRef) -> CFArrayRef;
        fn IOPSGetPowerSourceDescription(blob: CFTypeRef, source: CFTypeRef) -> CFDictionaryRef;
    }

    fn host() -> u32 {
        // One send right for the life of the process.
        static HOST: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        *HOST.get_or_init(|| unsafe { mach_host_self() })
    }

    /// Processor ticks so far, all cores together: user, system, idle, nice.
    pub fn cpu_ticks() -> Option<[u32; 4]> {
        const HOST_CPU_LOAD_INFO: c_int = 3;
        let mut ticks = [0u32; 4];
        let mut count = 4u32;
        let ok = unsafe { host_statistics(host(), HOST_CPU_LOAD_INFO, ticks.as_mut_ptr(), &mut count) } == 0;
        (ok && count == 4).then_some(ticks)
    }

    /// Memory in use (as Activity Monitor counts it: app, wired and
    /// compressed) and installed, in bytes.
    pub fn memory() -> Option<(u64, u64)> {
        const HOST_VM_INFO64: c_int = 4;
        const SC_PAGESIZE: c_int = 29;
        // struct vm_statistics64, as 32-bit words: active is word 1, wired
        // word 3, pages held by the compressor word 32, of 38.
        let mut info = [0u32; 64];
        let mut count = 38u32;
        let ok = unsafe { host_statistics64(host(), HOST_VM_INFO64, info.as_mut_ptr(), &mut count) } == 0;
        if !ok || count < 33 {
            return None;
        }
        let page = unsafe { sysconf(SC_PAGESIZE) }.max(0) as u64;
        let mut total = 0u64;
        let mut len = std::mem::size_of::<u64>();
        let got = unsafe {
            sysctlbyname(c"hw.memsize".as_ptr(), (&mut total as *mut u64).cast(), &mut len, std::ptr::null_mut(), 0)
        };
        if got != 0 || total == 0 || page == 0 {
            return None;
        }
        let used = (info[1] as u64 + info[3] as u64 + info[32] as u64) * page;
        Some((used.min(total), total))
    }

    pub fn local_time() -> Option<(u32, u32)> {
        unsafe {
            let now = time(std::ptr::null_mut());
            let mut tm = std::mem::zeroed::<Tm>();
            (!localtime_r(&now, &mut tm).is_null()).then_some((tm.hour as u32, tm.min as u32))
        }
    }

    /// This machine's name, without the `.local`.
    pub fn host_name() -> Option<String> {
        let mut buf = [0 as c_char; 256];
        if unsafe { gethostname(buf.as_mut_ptr(), buf.len() - 1) } != 0 {
            return None;
        }
        let name = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().ok()?;
        let name = name.strip_suffix(".local").unwrap_or(name);
        (!name.is_empty()).then(|| name.to_string())
    }

    /// The internal battery's charge in percent, and whether it is
    /// charging. `None` on a machine without one.
    pub fn battery() -> Option<(u8, bool)> {
        unsafe {
            let blob = IOPSCopyPowerSourcesInfo();
            if blob.is_null() {
                return None;
            }
            let blob = CFType::wrap_under_create_rule(blob);
            let list = IOPSCopyPowerSourcesList(blob.as_CFTypeRef());
            if list.is_null() {
                return None;
            }
            let list: CFArray<CFType> = CFArray::wrap_under_create_rule(list);
            for source in list.iter() {
                let description = IOPSGetPowerSourceDescription(blob.as_CFTypeRef(), source.as_CFTypeRef());
                if description.is_null() {
                    continue;
                }
                let description: CFDictionary<CFString, CFType> = CFDictionary::wrap_under_get_rule(description);
                let number = |key: &'static str| {
                    description.find(CFString::from_static_string(key))?.downcast::<CFNumber>()?.to_i64()
                };
                let (Some(now), Some(max)) = (number("Current Capacity"), number("Max Capacity")) else { continue };
                if max <= 0 {
                    continue;
                }
                let charging = description
                    .find(CFString::from_static_string("Is Charging"))
                    .and_then(|v| v.downcast::<CFBoolean>())
                    .is_some_and(|b| b == CFBoolean::true_value());
                return Some(((now * 100 / max).clamp(0, 100) as u8, charging));
            }
            None
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod sys {
    pub fn cpu_ticks() -> Option<[u32; 4]> {
        None
    }
    pub fn memory() -> Option<(u64, u64)> {
        None
    }
    pub fn local_time() -> Option<(u32, u32)> {
        None
    }
    pub fn host_name() -> Option<String> {
        None
    }
    pub fn battery() -> Option<(u8, bool)> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_component_lists() {
        assert_eq!(
            parse("directory, GIT ,, spacer, \"on call\", prod, clock"),
            vec![
                Component::Directory,
                Component::Git,
                Component::Spacer,
                Component::Text("on call".into()),
                Component::Text("prod".into()),
                Component::Clock,
            ]
        );
        assert!(parse(" ").is_empty());
        // Every documented name is a component, not text.
        for (name, _) in NAMES {
            assert!(!matches!(parse(name)[0], Component::Text(_)), "{name}");
        }
        assert!(parse(DEFAULT).iter().all(|c| !matches!(c, Component::Text(_))));
    }

    #[test]
    fn items_skip_what_is_unknown() {
        let components = parse("directory, git, job, spacer, size, cpu, memory, battery, clock, hi");
        let mut system = System::default();
        let ctx = Context { cwd: Some(Path::new("/usr/bin")), job: Some("vim".into()), host: None, size: (80, 24) };
        // Nothing sampled yet: only what the pane knows is shown.
        let texts = |system: &System| items(&components, &ctx, system);
        assert_eq!(
            texts(&system),
            vec![Some("/usr/bin".into()), Some("vim".into()), None, Some("80×24".into()), Some("hi".into())]
        );
        system.cpu = Some(0.256);
        system.memory = Some((12 << 30, 32 << 30));
        system.battery = Some((87, true));
        system.clock = Some((9, 5));
        system.git = Some((PathBuf::from("/usr/bin"), Some("main".into())));
        let shown: Vec<String> = texts(&system).into_iter().flatten().collect();
        assert_eq!(
            shown,
            ["/usr/bin", "⎇ main", "vim", "80×24", "CPU 26%", "Mem 12.0/32 GB", "Charging 87%", "09:05", "hi"]
        );
    }

    #[test]
    fn home_is_a_tilde() {
        let home = Some(Path::new("/Users/me"));
        assert_eq!(short_path(Path::new("/Users/me"), home), "~");
        assert_eq!(short_path(Path::new("/Users/me/src/zero"), home), "~/src/zero");
        assert_eq!(short_path(Path::new("/Users/meow"), home), "/Users/meow");
        assert_eq!(short_path(Path::new("/tmp"), None), "/tmp");
        // Long paths lose their beginning.
        assert_eq!(tail("~/src/zero".into(), 20), "~/src/zero");
        assert_eq!(tail("/a/very/long/path/to/some/project/src".into(), 20), "…/some/project/src");
        assert_eq!(tail("/short/averyveryveryverylongdirectoryname".into(), 20), "…/averyveryveryverylongdirectoryname");
    }

    #[test]
    fn cpu_use_from_ticks() {
        assert_eq!(cpu_use([100, 50, 800, 0], [130, 60, 860, 0]), Some(0.4));
        assert_eq!(cpu_use([1, 1, 1, 1], [1, 1, 1, 1]), None);
        // Counters wrap.
        assert_eq!(cpu_use([u32::MAX, 0, 0, 0], [9, 0, 10, 0]), Some(0.5));
    }

    #[test]
    fn reads_git_branch_from_files() {
        let root = std::env::temp_dir().join(format!("zero-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let deep = root.join("repo/src/deep");
        std::fs::create_dir_all(&deep).unwrap();
        assert_eq!(git_branch(&deep), git_branch(&root), "no repository of its own yet");
        std::fs::create_dir_all(root.join("repo/.git")).unwrap();
        std::fs::write(root.join("repo/.git/HEAD"), "ref: refs/heads/feature/status-bar\n").unwrap();
        assert_eq!(git_branch(&deep).as_deref(), Some("feature/status-bar"));
        // A detached HEAD shows the commit.
        std::fs::write(root.join("repo/.git/HEAD"), "0123456789abcdef0123456789abcdef01234567\n").unwrap();
        assert_eq!(git_branch(&deep).as_deref(), Some("0123456"));
        // A worktree's `.git` is a file pointing at the real directory.
        let tree = root.join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::create_dir_all(root.join("repo/.git/worktrees/tree")).unwrap();
        std::fs::write(root.join("repo/.git/worktrees/tree/HEAD"), "ref: refs/heads/fix\n").unwrap();
        std::fs::write(tree.join(".git"), "gitdir: ../repo/.git/worktrees/tree\n").unwrap();
        assert_eq!(git_branch(&tree).as_deref(), Some("fix"));
        // An oversized HEAD is not read.
        std::fs::write(root.join("repo/.git/HEAD"), "x".repeat(10_000)).unwrap();
        assert_eq!(git_branch(&deep), None);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn places_items_around_spacers() {
        // Two on the left, one on the right.
        let placed = place(&[Some(50.0), Some(30.0), None, Some(40.0)], 10.0, 310.0, 20.0);
        let xs: Vec<(usize, f32)> = placed.iter().map(|(i, x, _)| (*i, *x)).collect();
        assert_eq!(xs, [(0, 10.0), (1, 80.0), (3, 270.0)]);
        // No spacer: all on the left.
        let placed = place(&[Some(50.0), Some(30.0)], 10.0, 310.0, 20.0);
        assert_eq!(placed.iter().map(|p| p.1).collect::<Vec<_>>(), [10.0, 80.0]);
        // Too narrow: the last that fits is cut short, the rest dropped.
        let placed = place(&[Some(50.0), None, Some(60.0), Some(40.0)], 0.0, 100.0, 20.0);
        assert_eq!(placed.len(), 2);
        assert_eq!((placed[1].0, placed[1].1, placed[1].2), (2, 70.0, 31.0));
    }
}
