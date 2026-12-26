//! Locate the process's memory controller and honor every enclosing limit.
use std::path::{Path, PathBuf};

// Unknown controller data falls back to deployment budgets (32 MiB client /
// 64 MiB server) after their 1/16 and 1/8 conversion, not to 32 MiB of host RAM.
const UNKNOWN_AVAILABLE: u64 = 512 * 1024 * 1024;

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn available() -> Option<u64> {
    use std::io::Read;
    fn read(path: &Path, limit: u64) -> Option<String> {
        let mut text = String::new();
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            // The unified root is exempt from memory.max. A controller not
            // enabled for this existing group has no direct limit either;
            // enclosing groups are still checked. Permission/read failures
            // remain unknown and use the effective deployment fallback.
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && path.file_name().is_some_and(|name| name == "memory.max")
                    && path.parent().is_some_and(Path::is_dir) =>
            {
                return Some("max".into());
            }
            Err(_) => return None,
        };
        file.take(limit + 1).read_to_string(&mut text).ok()?;
        (text.len() as u64 <= limit).then_some(text)
    }
    let meminfo = read(Path::new("/proc/meminfo"), 16 * 1024)?;
    let host = meminfo.lines().find_map(|line| {
        line.strip_prefix("MemAvailable:")?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    })?;
    let cgroups = read(Path::new("/proc/self/cgroup"), 16 * 1024);
    let mounts = read(Path::new("/proc/self/mountinfo"), 64 * 1024);
    Some(match (cgroups, mounts) {
        (Some(cgroups), Some(mounts)) => limited(host, &cgroups, &mounts, |path| read(path, 64)),
        _ => host,
    })
}

fn unescape(value: &str) -> Option<String> {
    let mut result = String::new();
    let mut parts = value.split('\\');
    result.push_str(parts.next()?);
    for part in parts {
        let byte = match part.get(..3)? {
            "040" => ' ',
            "011" => '\t',
            "012" => '\n',
            "134" => '\\',
            _ => return None,
        };
        result.push(byte);
        result.push_str(&part[3..]);
    }
    Some(result)
}
fn safe_path(value: &str) -> bool {
    value.starts_with('/') && !value.split('/').any(|part| matches!(part, "." | ".."))
}
fn controller(cgroups: &str, mounts: &str) -> Option<(PathBuf, PathBuf, bool)> {
    for line in cgroups.lines().take(128) {
        let mut fields = line.splitn(3, ':');
        let hierarchy = fields.next()?;
        let names = fields.next()?;
        let group = fields.next()?;
        let unified = hierarchy == "0" && names.is_empty();
        if !safe_path(group) || !unified && !names.split(',').any(|name| name == "memory") {
            continue;
        }
        for mount in mounts.lines().take(1024) {
            let Some((before, after)) = mount.split_once(" - ") else {
                continue;
            };
            let mut filesystem = after.split_whitespace();
            let kind = filesystem.next()?;
            let _source = filesystem.next()?;
            let options = filesystem.next()?;
            if if unified {
                kind != "cgroup2"
            } else {
                kind != "cgroup" || !options.split(',').any(|name| name == "memory")
            } {
                continue;
            }
            let fields: Vec<_> = before.split_whitespace().take(6).collect();
            if fields.len() < 5 {
                continue;
            }
            let root = unescape(fields[3])?;
            let mount = unescape(fields[4])?;
            if !safe_path(&root) || !safe_path(&mount) {
                continue;
            }
            let relative = if root == "/" || group == "/" {
                group.trim_start_matches('/')
            } else if group == root {
                ""
            } else if let Some(relative) = group.strip_prefix(&(root + "/")) {
                relative
            } else {
                continue;
            };
            let mount = PathBuf::from(mount);
            return Some((mount.join(relative), mount, unified));
        }
    }
    None
}
pub(super) fn limited(
    host: u64,
    cgroups: &str,
    mounts: &str,
    mut read: impl FnMut(&Path) -> Option<String>,
) -> u64 {
    let Some((mut group, mount, unified)) = controller(cgroups, mounts) else {
        return host;
    };
    let (limit, used) = if unified {
        ("memory.max", "memory.current")
    } else {
        ("memory.limit_in_bytes", "memory.usage_in_bytes")
    };
    let mut remaining = host;
    for _ in 0..64 {
        match (read(&group.join(limit)), read(&group.join(used))) {
            (Some(limit), _) if unified && limit.trim() == "max" => {}
            (Some(limit), Some(used)) => {
                match (limit.trim().parse::<u64>(), used.trim().parse::<u64>()) {
                    (Ok(limit), Ok(used)) => remaining = remaining.min(limit.saturating_sub(used)),
                    _ => remaining = remaining.min(UNKNOWN_AVAILABLE),
                }
            }
            _ => remaining = remaining.min(UNKNOWN_AVAILABLE),
        }
        if group == mount {
            return remaining;
        }
        if !group.pop() || !group.starts_with(&mount) {
            return remaining.min(UNKNOWN_AVAILABLE);
        }
    }
    remaining.min(UNKNOWN_AVAILABLE)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unreadable_controllers_preserve_effective_deployment_budgets_and_small_hosts() {
        let mount = "29 23 0:26 / /sys/fs/cgroup rw - cgroup2 cgroup rw";
        let observed = limited(4 * 1024 * 1024 * 1024, "0::/service", mount, |_| None);
        assert_eq!(observed / 16, 32 * 1024 * 1024);
        assert_eq!(observed / 8, 64 * 1024 * 1024);
        assert_eq!(
            limited(16 * 1024 * 1024, "0::/service", mount, |_| None),
            16 * 1024 * 1024
        );
        assert_eq!(
            limited(4 * 1024 * 1024 * 1024, "0::/service", mount, |path| Some(
                if path.ends_with("memory.max") {
                    "max"
                } else {
                    "1"
                }
                .into()
            )),
            4 * 1024 * 1024 * 1024
        );
    }
    #[test]
    fn process_and_parent_limits_use_the_actual_mount_and_saturate() {
        let mount = "29 23 0:26 / /sys/fs/cgroup rw - cgroup2 cgroup rw";
        let files = [
            ("/sys/fs/cgroup/system.slice/service/memory.max", "100"),
            ("/sys/fs/cgroup/system.slice/service/memory.current", "20"),
            ("/sys/fs/cgroup/system.slice/memory.max", "60"),
            ("/sys/fs/cgroup/system.slice/memory.current", "50"),
        ];
        let read = |path: &Path| {
            files
                .iter()
                .find(|(file, _)| path == Path::new(file))
                .map(|(_, text)| (*text).into())
        };
        assert_eq!(limited(1000, "0::/system.slice/service", mount, read), 10);
        assert_eq!(limited(5, "0::/system.slice/service", mount, read), 5);
        assert_eq!(
            limited(1000, "0::/system.slice/service", mount, |path| read(path)
                .map(|text: String| if text == "20" {
                    "200".into()
                } else {
                    text
                })),
            0
        );
    }
    #[test]
    fn namespaces_legacy_controllers_and_unknown_values_remain_bounded() {
        let mount = "29 23 0:26 /container /memory\\040controller rw - cgroup2 cgroup rw";
        assert_eq!(
            controller("0::/", mount),
            Some((
                PathBuf::from("/memory controller/"),
                PathBuf::from("/memory controller"),
                true
            ))
        );
        assert_eq!(
            controller("0::/container/job", mount)
                .expect("matching cgroup mount")
                .0,
            PathBuf::from("/memory controller/job")
        );
        let legacy = "29 23 0:26 / /memory rw - cgroup cgroup rw,memory";
        assert_eq!(
            limited(500, "5:cpu,memory:/job", legacy, |path| Some(
                if path.ends_with("memory.limit_in_bytes") {
                    "100"
                } else {
                    "25"
                }
                .into()
            )),
            75
        );
        assert_eq!(
            limited(500, "0::/container/job", mount, |_| Some("max".into())),
            500
        );
        assert!(controller("0::/../other", mount).is_none());
        assert_eq!(limited(500, "invalid", "invalid", |_| None), 500);
    }
}
