#![allow(clippy::unwrap_used)]
use super::*;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    path::PathBuf,
};

struct Mock {
    values: RefCell<BTreeMap<String, String>>,
    writes: RefCell<Vec<(String, String)>>,
    fail_before: RefCell<BTreeSet<usize>>,
    fail_after: RefCell<BTreeSet<usize>>,
    ignore: RefCell<BTreeSet<usize>>,
    failed_read: RefCell<Option<(String, usize)>>,
    can_load: Cell<bool>,
    loads: Cell<usize>,
}
impl Mock {
    fn new() -> Self {
        Self {
            values: RefCell::new(BTreeMap::from([
                (CONGESTION.into(), "cubic".into()),
                (AVAILABLE.into(), "reno cubic bbr".into()),
                (MTU_PROBING.into(), "0".into()),
            ])),
            writes: RefCell::new(Vec::new()),
            fail_before: RefCell::new(BTreeSet::new()),
            fail_after: RefCell::new(BTreeSet::new()),
            ignore: RefCell::new(BTreeSet::new()),
            failed_read: RefCell::new(None),
            can_load: Cell::new(false),
            loads: Cell::new(0),
        }
    }
    fn set(&self, key: &str, value: &str) {
        self.values.borrow_mut().insert(key.into(), value.into());
    }
    fn value(&self, key: &str) -> String {
        self.values.borrow()[key].clone()
    }
}
impl Kernel for Mock {
    fn read(&self, key: &str) -> Result<String> {
        if self
            .failed_read
            .borrow()
            .as_ref()
            .is_some_and(|(failed, after)| key == failed && self.writes.borrow().len() >= *after)
        {
            return Err("simulated unsupported/denied read".into());
        }
        self.values
            .borrow()
            .get(key)
            .cloned()
            .ok_or_else(|| "unsupported sysctl".into())
    }
    fn write(&self, key: &str, value: &str) -> Result<()> {
        self.writes.borrow_mut().push((key.into(), value.into()));
        let count = self.writes.borrow().len();
        if self.fail_before.borrow_mut().remove(&count) {
            return Err("simulated denied write".into());
        }
        if !self.ignore.borrow_mut().remove(&count) {
            self.set(key, value);
        }
        if self.fail_after.borrow_mut().remove(&count) {
            return Err("simulated interruption after write".into());
        }
        Ok(())
    }
    fn load_bbr(&self) -> Result<()> {
        self.loads.set(self.loads.get() + 1);
        if !self.can_load.get() {
            return Err("simulated unavailable module or permission".into());
        }
        self.set(AVAILABLE, "reno cubic bbr");
        Ok(())
    }
}

struct Fixture {
    root: PathBuf,
    base: PathBuf,
    state: PathBuf,
    config: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let base = std::env::var_os("PASSGO_NETWORK_TEST_ROOT").map_or_else(
            || {
                Path::new(option_env!("CARGO_MANIFEST_DIR").unwrap_or("."))
                    .join("../../.local/tests")
            },
            PathBuf::from,
        );
        fs::create_dir_all(&base).unwrap();
        let base = base.canonicalize().unwrap();
        let root = base.join(format!(
            "network-{}-{}",
            std::process::id(),
            TEMPORARY.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self {
            state: root.join("opt/passgo-vps/network.state"),
            config: root.join("etc/sysctl.d/90-passgo-vps.conf"),
            root,
            base,
        }
    }
    fn managed<'a>(&'a self, atomic: &'a AtomicWrite<'a>) -> Managed<'a> {
        Managed {
            state: &self.state,
            config: &self.config,
            atomic,
        }
    }
    fn recommended(&self, kernel: &dyn Kernel) -> Report {
        self.managed(&atomic)
            .apply(kernel, Request::Recommended, true)
    }
    fn snapshot(&self) -> Snapshot {
        Snapshot::parse(&fs::read(&self.state).unwrap()).unwrap()
    }
    fn write(&self, path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        assert!(self.root.starts_with(&self.base));
        assert!(!self.root.is_symlink());
        fs::remove_dir_all(&self.root).unwrap();
    }
}
fn atomic(path: &Path, bytes: &[u8], _mode: u32) -> Result<()> {
    fs::write(path, bytes)?;
    Ok(())
}
fn original(kernel: &Mock) {
    assert_eq!(kernel.value(CONGESTION), "cubic");
    assert_eq!(kernel.value(MTU_PROBING), "0");
}

#[test]
fn recommended_install_is_idempotent_and_uninstall_restores_initial_runtime() {
    let f = Fixture::new();
    let k = Mock::new();
    assert_eq!(f.recommended(&k).outcome, Outcome::Confirmed);
    assert_eq!(k.value(CONGESTION), "bbr");
    assert_eq!(k.value(MTU_PROBING), "1");
    let initial = fs::read(&f.state).unwrap();
    assert_eq!(f.recommended(&k).outcome, Outcome::Confirmed);
    assert_eq!(fs::read(&f.state).unwrap(), initial);
    assert_eq!(k.writes.borrow().len(), 2);
    assert_eq!(
        f.managed(&atomic).restore(&k, true).outcome,
        Outcome::Confirmed
    );
    original(&k);
    assert!(!f.state.exists());
    assert!(!f.config.exists());
}

#[test]
fn existing_bbr_and_mtu_two_are_neither_downgraded_nor_owned() {
    for algorithm in ["bbr", "bbr2", "bbr3"] {
        let f = Fixture::new();
        let k = Mock::new();
        k.set(CONGESTION, algorithm);
        k.set(MTU_PROBING, "2");
        assert_eq!(f.recommended(&k).outcome, Outcome::Confirmed);
        assert!(k.writes.borrow().is_empty());
        assert!(!f.state.exists());
        assert!(!f.config.exists());
        assert_eq!(k.loads.get(), 0);
    }
}

#[test]
fn module_loading_is_optional_and_mtu_can_degrade_independently() {
    for load in [false, true] {
        let f = Fixture::new();
        let k = Mock::new();
        k.set(AVAILABLE, "reno cubic");
        k.can_load.set(load);
        let report = f.recommended(&k);
        assert_eq!(
            report.outcome,
            if load {
                Outcome::Confirmed
            } else {
                Outcome::Degraded
            }
        );
        assert_eq!(k.loads.get(), 1);
        assert_eq!(k.value(CONGESTION), if load { "bbr" } else { "cubic" });
        assert_eq!(k.value(MTU_PROBING), "1");
        assert_eq!(f.snapshot().entries.contains_key(CONGESTION), load);
    }
}

#[test]
fn unsupported_kernel_reads_do_not_prevent_safe_independent_tuning() {
    let f = Fixture::new();
    let k = Mock::new();
    *k.failed_read.borrow_mut() = Some((CONGESTION.into(), 0));
    assert_eq!(f.recommended(&k).outcome, Outcome::Degraded);
    assert_eq!(k.value(MTU_PROBING), "1");
    assert!(!f.snapshot().entries.contains_key(CONGESTION));
    assert!(f.managed(&atomic).status(&k).join("\n").contains("未确认"));
}

#[test]
fn denied_partial_ambiguous_and_ignored_writes_restore_originals() {
    for fault in ["first", "second", "after-first", "after-second", "readback"] {
        let f = Fixture::new();
        let k = Mock::new();
        match fault {
            "first" => {
                k.fail_before.borrow_mut().insert(1);
            }
            "second" => {
                k.fail_before.borrow_mut().insert(2);
            }
            "after-first" => {
                k.fail_after.borrow_mut().insert(1);
            }
            "after-second" => {
                k.fail_after.borrow_mut().insert(2);
            }
            "readback" => {
                k.ignore.borrow_mut().insert(1);
            }
            _ => unreachable!(),
        }
        let report = f.recommended(&k);
        assert_eq!(report.outcome, Outcome::Degraded, "{fault}");
        original(&k);
        assert!(f.snapshot().phase == Phase::Released);
        assert!(!f.config.exists());
    }
}

#[test]
fn persistence_or_final_snapshot_failure_rolls_back_runtime() {
    for stage in ["config", "applied", "applied-after-write"] {
        let f = Fixture::new();
        let k = Mock::new();
        let fired = Cell::new(false);
        let write = |path: &Path, bytes: &[u8], mode| -> Result<()> {
            let target = match stage {
                "config" => {
                    bytes.starts_with(CONFIG_HEADER.as_bytes()) && bytes != DISABLED.as_bytes()
                }
                _ => bytes.starts_with(format!("{HEADER}applied\n").as_bytes()),
            };
            if target && !fired.replace(true) {
                if stage == "applied-after-write" {
                    atomic(path, bytes, mode)?;
                }
                return Err("simulated durable write failure".into());
            }
            atomic(path, bytes, mode)
        };
        assert_eq!(
            f.managed(&write)
                .apply(&k, Request::Recommended, true)
                .outcome,
            Outcome::Degraded,
            "{stage}"
        );
        original(&k);
        assert!(!f.config.exists());
        assert!(f.snapshot().phase == Phase::Released);
    }
}

#[test]
fn failed_rollback_is_unknown_and_retains_recovery_evidence_until_retry() {
    let f = Fixture::new();
    let k = Mock::new();
    k.fail_after.borrow_mut().insert(1);
    k.fail_before.borrow_mut().insert(2);
    let report = f.recommended(&k);
    assert_eq!(report.outcome, Outcome::Unknown);
    assert!(report.messages.join("\n").contains("证据保留"));
    assert!(f.snapshot().phase == Phase::Applying);
    assert_eq!(k.value(CONGESTION), "bbr");
    assert_eq!(
        f.managed(&atomic).restore(&k, true).outcome,
        Outcome::Confirmed
    );
    original(&k);
    assert!(!f.state.exists());
}

#[test]
fn unreadable_post_write_value_is_unknown_not_a_successful_rollback() {
    let f = Fixture::new();
    let k = Mock::new();
    *k.failed_read.borrow_mut() = Some((CONGESTION.into(), 1));
    assert_eq!(f.recommended(&k).outcome, Outcome::Unknown);
    assert!(f.snapshot().phase == Phase::Applying);
    *k.failed_read.borrow_mut() = None;
    assert_eq!(
        f.managed(&atomic).restore(&k, true).outcome,
        Outcome::Confirmed
    );
    original(&k);
}

#[test]
fn manual_runtime_change_is_preserved_while_owned_persistence_is_removed() {
    let f = Fixture::new();
    let k = Mock::new();
    f.recommended(&k);
    k.set(CONGESTION, "reno");
    let report = f.managed(&atomic).restore(&k, true);
    assert_eq!(report.outcome, Outcome::Confirmed);
    assert_eq!(k.value(CONGESTION), "reno");
    assert_eq!(k.value(MTU_PROBING), "0");
    assert!(report.messages.join("\n").contains("属于后续修改"));
    assert!(!f.config.exists());
    assert!(!f.state.exists());
}

#[test]
fn modified_persistent_file_and_unrelated_user_files_are_preserved() {
    let f = Fixture::new();
    let k = Mock::new();
    let other = f.config.with_file_name("99-administrator.conf");
    f.write(&other, b"net.ipv4.tcp_congestion_control = reno\n");
    let original_user = fs::read(&other).unwrap();
    f.recommended(&k);
    f.write(
        &f.config,
        b"# manually replaced\nnet.ipv4.tcp_mtu_probing = 2\n",
    );
    let replaced = fs::read(&f.config).unwrap();
    let report = f.managed(&atomic).restore(&k, true);
    assert_eq!(report.outcome, Outcome::Degraded);
    original(&k);
    assert_eq!(fs::read(&f.config).unwrap(), replaced);
    assert_eq!(fs::read(&other).unwrap(), original_user);
    assert!(
        report
            .messages
            .join("\n")
            .contains("未声称恢复用户的持久配置")
    );
    assert!(!f.state.exists());
}

#[test]
fn foreign_same_name_without_snapshot_is_not_overwritten() {
    let f = Fixture::new();
    let k = Mock::new();
    f.write(&f.config, b"# external\n");
    assert_eq!(f.recommended(&k).outcome, Outcome::Degraded);
    assert_eq!(fs::read(&f.config).unwrap(), b"# external\n");
    assert!(k.writes.borrow().is_empty());
    assert_eq!(k.loads.get(), 0);
}

#[test]
fn concurrent_foreign_config_creation_cannot_be_replaced() {
    let f = Fixture::new();
    let k = Mock::new();
    let write = |path: &Path, bytes: &[u8], mode| -> Result<()> {
        if bytes.starts_with(CONFIG_HEADER.as_bytes()) && bytes != DISABLED.as_bytes() {
            f.write(&f.config, b"# concurrent administrator\n");
        }
        atomic(path, bytes, mode)
    };
    assert_eq!(
        f.managed(&write)
            .apply(&k, Request::Recommended, true)
            .outcome,
        Outcome::Degraded
    );
    original(&k);
    assert_eq!(
        fs::read(&f.config).unwrap(),
        b"# concurrent administrator\n"
    );
}

#[test]
fn concurrent_foreign_snapshot_creation_stops_before_kernel_writes() {
    let f = Fixture::new();
    let k = Mock::new();
    let write = |path: &Path, bytes: &[u8], mode| -> Result<()> {
        if bytes.starts_with(HEADER.as_bytes()) {
            f.write(&f.state, b"foreign recovery evidence\n");
        }
        atomic(path, bytes, mode)
    };
    assert_eq!(
        f.managed(&write)
            .apply(&k, Request::Recommended, true)
            .outcome,
        Outcome::Unknown
    );
    assert!(k.writes.borrow().is_empty());
    assert_eq!(fs::read(&f.state).unwrap(), b"foreign recovery evidence\n");
}

#[test]
fn interrupted_update_recovers_new_old_or_already_original_runtime() {
    for live in ["bbr", "reno", "cubic", "vegas"] {
        for persistence in ["previous", "target", "disabled", "absent"] {
            let f = Fixture::new();
            let k = Mock::new();
            let snapshot = Snapshot {
                phase: Phase::Applying,
                entries: BTreeMap::from([(
                    CONGESTION.into(),
                    Entry {
                        before: "cubic".into(),
                        target: "bbr".into(),
                        previous: Some("reno".into()),
                    },
                )]),
            };
            f.write(&f.state, snapshot.encode().as_bytes());
            match persistence {
                "previous" => f.write(&f.config, snapshot.config(true).as_bytes()),
                "target" => f.write(&f.config, snapshot.config(false).as_bytes()),
                "disabled" => f.write(&f.config, DISABLED.as_bytes()),
                _ => {}
            }
            k.set(CONGESTION, live);
            let report = f.recommended(&k);
            assert_eq!(report.outcome, Outcome::Degraded, "{live}/{persistence}");
            assert_eq!(
                k.value(CONGESTION),
                if live == "vegas" { "vegas" } else { "cubic" }
            );
            assert!(f.snapshot().phase == Phase::Released);
            assert!(!f.config.exists());
        }
    }
}

#[test]
fn explicit_changes_preserve_first_original_and_upgrade_keeps_user_choices() {
    let f = Fixture::new();
    let k = Mock::new();
    f.recommended(&k);
    assert_eq!(
        f.managed(&atomic)
            .apply(&k, Request::Congestion("reno"), false)
            .outcome,
        Outcome::Confirmed
    );
    assert_eq!(f.snapshot().entries[CONGESTION].before, "cubic");
    assert_eq!(f.snapshot().entries[CONGESTION].target, "reno");
    let bytes = fs::read(&f.state).unwrap();
    assert_eq!(f.recommended(&k).outcome, Outcome::Confirmed);
    assert_eq!(fs::read(&f.state).unwrap(), bytes);
    assert_eq!(k.value(CONGESTION), "reno");
    assert_eq!(
        f.managed(&atomic).restore(&k, true).outcome,
        Outcome::Confirmed
    );
    original(&k);
}

#[test]
fn unsupported_algorithm_and_invalid_mtu_never_report_confirmation() {
    let f = Fixture::new();
    let k = Mock::new();
    for request in [
        Request::Congestion("vegas"),
        Request::Congestion("bbr;evil"),
        Request::MtuProbing("3"),
    ] {
        assert_eq!(
            f.managed(&atomic).apply(&k, request, false).outcome,
            Outcome::Degraded
        );
        assert!(k.writes.borrow().is_empty());
        assert!(!f.state.exists());
    }
}

#[test]
fn custom_mtu_values_use_the_same_transaction_and_original_can_release_ownership() {
    let f = Fixture::new();
    let k = Mock::new();
    assert_eq!(
        f.managed(&atomic)
            .apply(&k, Request::MtuProbing("2"), false)
            .outcome,
        Outcome::Confirmed
    );
    assert_eq!(k.value(MTU_PROBING), "2");
    assert_eq!(
        f.managed(&atomic)
            .apply(&k, Request::MtuProbing("1"), false)
            .outcome,
        Outcome::Confirmed
    );
    assert_eq!(f.snapshot().entries[MTU_PROBING].before, "0");
    assert_eq!(
        f.managed(&atomic)
            .apply(&k, Request::MtuProbing("0"), false)
            .outcome,
        Outcome::Confirmed
    );
    original(&k);
    assert!(f.snapshot().phase == Phase::Released);
    assert!(!f.config.exists());
}

#[test]
fn manual_conflict_suspends_automatic_reapplication_but_explicit_resume_can_manage_again() {
    let f = Fixture::new();
    let k = Mock::new();
    f.recommended(&k);
    k.set(CONGESTION, "reno");
    assert_eq!(f.recommended(&k).outcome, Outcome::Degraded);
    assert_eq!(k.value(CONGESTION), "reno");
    assert_eq!(k.value(MTU_PROBING), "0");
    assert!(f.snapshot().phase == Phase::Released);
    assert_eq!(f.recommended(&k).outcome, Outcome::Confirmed);
    assert_eq!(k.value(CONGESTION), "reno");
    assert_eq!(
        f.managed(&atomic)
            .apply(&k, Request::Recommended, false)
            .outcome,
        Outcome::Confirmed
    );
    assert_eq!(f.snapshot().entries[CONGESTION].before, "reno");
}

#[test]
fn invalid_snapshots_remain_unknown_and_untouched() {
    for bytes in [
        "unrecognized\n".to_string(),
        format!("{HEADER}applied\n{CONGESTION}\tcubic\tbbr\n{CONGESTION}\tcubic\tbbr\n"),
        format!("{HEADER}applied\nnet.ipv4.ip_forward\t0\t1\n"),
        format!("{HEADER}applying\n{MTU_PROBING}\t0\t3\n"),
    ] {
        let f = Fixture::new();
        let k = Mock::new();
        f.write(&f.state, bytes.as_bytes());
        assert_eq!(f.recommended(&k).outcome, Outcome::Unknown);
        assert_eq!(fs::read(&f.state).unwrap(), bytes.as_bytes());
        assert!(k.writes.borrow().is_empty());
    }
}

#[cfg(unix)]
#[test]
fn symlink_file_and_ancestor_are_refused_without_kernel_access() {
    for ancestor in [false, true] {
        let f = Fixture::new();
        let k = Mock::new();
        let external = f.root.join("external");
        if ancestor {
            fs::create_dir_all(&external).unwrap();
            fs::create_dir_all(f.config.parent().unwrap().parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&external, f.config.parent().unwrap()).unwrap();
        } else {
            f.write(&external, b"foreign");
            fs::create_dir_all(f.config.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(&external, &f.config).unwrap();
        }
        assert_eq!(f.recommended(&k).outcome, Outcome::Unknown);
        assert!(k.writes.borrow().is_empty());
    }
}
