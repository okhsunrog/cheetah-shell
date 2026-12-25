//! Optional native resource isolation. Only the shell launcher can create a
//! scope. Never derive a control path from an app ID, a peer PID or a title.
use crate::services;
use anyhow::{Context, Result, ensure};
use smithay::reexports::rustix::fs::{Mode, OFlags, openat};
use std::{
    collections::HashSet,
    ffi::OsStr,
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::sync::OnceCell;

#[derive(Clone, Default)]
pub struct Runner(Option<Arc<Manager>>);

struct Manager {
    program: PathBuf,
    available: OnceCell<bool>,
}

impl Manager {
    fn command(&self, unit: &str) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args([
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--no-ask-password",
            "--expand-environment=no",
            "--property=MemoryAccounting=yes",
            // The NixOS unit stops this target in ExecStopPost. Moving an
            // application out of the login scope must not let it survive
            // logout. Neither dependency starts or stops the session itself.
            "--property=PartOf=cheetah-session.target",
            "--property=After=cheetah-session.target",
            "--description=Cheetah application",
            "--unit",
            unit,
            "--",
        ]);
        cmd
    }

    /// The user manager may not be reachable or may not be able to move
    /// this login session's children. Probe with an inert command first.
    /// Never retry an application command after an ambiguous launch.
    async fn probe(&self, unit: &str) -> bool {
        let mut cmd = self.command(unit);
        cmd.arg(&self.program)
            .arg("--version")
            .stdout(Stdio::null())
            .stdin(Stdio::null());
        let probe = async {
            let mut child = services::spawn_process(cmd, true).await?;
            Ok::<_, anyhow::Error>(child.wait().await?.success())
        };
        matches!(
            tokio::time::timeout(Duration::from_secs(3), probe).await,
            Ok(Ok(true))
        )
    }
}

impl Runner {
    pub fn new(program: Option<PathBuf>) -> Self {
        Self(program.filter(|p| p.is_absolute()).map(|program| {
            Arc::new(Manager {
                program,
                available: OnceCell::new(),
            })
        }))
    }

    pub async fn command(&self, executable: &OsStr) -> (Command, Option<String>) {
        let direct = || (Command::new(executable), None);
        let Some(manager) = &self.0 else {
            return direct();
        };
        // Independent of the desktop entry and unique across shell restarts.
        let Ok(uuid) = tokio::fs::read_to_string("/proc/sys/kernel/random/uuid").await else {
            return direct();
        };
        let uuid = uuid.trim();
        let enabled = manager
            .available
            .get_or_init(|| async {
                let ok = manager
                    .probe(&format!("app-cheetah-probe-{uuid}.scope"))
                    .await;
                if !ok {
                    tracing::warn!("application scopes unavailable, launching directly");
                }
                ok
            })
            .await;
        if !*enabled {
            return direct();
        }
        let name = format!("app-cheetah-{uuid}.scope");
        let mut cmd = manager.command(&name);
        cmd.arg(executable);
        (cmd, Some(name))
    }
}

/// An open directory pins the identity even if the pathname is later reused.
#[derive(Clone, Debug)]
pub struct Group(Arc<File>);

impl Group {
    /// The direct child is still unreaped here. systemd-run enters the scope
    /// before exec. Do not open the shell's inherited group while it starts.
    pub async fn observe(pid: u32, name: &str) -> Option<Self> {
        for _ in 0..40 {
            let info = tokio::fs::read_to_string(format!("/proc/{pid}/cgroup"))
                .await
                .ok()?;
            if let Some(path) = scope_path(&info, name) {
                let dir = tokio::fs::File::open(path).await.ok()?;
                return Some(Self(Arc::new(dir.into_std().await)));
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        None
    }

    fn open(&self, name: &str, flags: OFlags) -> Result<File> {
        Ok(openat(
            &*self.0,
            name,
            flags | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?
        .into())
    }

    /// Read membership through the directory captured on the original
    /// child. A wrapper may have exited while a descendant still holds it.
    pub(super) fn members(&self) -> Result<HashSet<u32>> {
        BufReader::new(self.open("cgroup.procs", OFlags::RDONLY)?)
            .lines()
            .map(|line| Ok(line?.parse::<u32>()?))
            .collect()
    }

    /// End all of it at once. Nothing in it can start another process first.
    pub(super) fn kill(&self) -> Result<()> {
        Ok(self.open("cgroup.kill", OFlags::WRONLY)?.write_all(b"1")?)
    }

    /// Ask the kernel for a bounded amount of cold file cache. No process
    /// signals, memory.high, hard limits, anonymous swapping or global reclaim.
    pub fn reclaim(
        &self,
        leader: u32,
        protected: &HashSet<u32>,
        cancelled: &AtomicBool,
    ) -> Result<u64> {
        if cancelled.load(Ordering::Acquire) {
            return Ok(0);
        }
        let members = self.members()?;
        if !members.contains(&leader) || !members.is_disjoint(protected) {
            return Ok(0);
        }
        let mut stats = String::new();
        self.open("memory.stat", OFlags::RDONLY)?
            .read_to_string(&mut stats)?;
        let inactive = stats
            .lines()
            .find_map(|line| line.strip_prefix("inactive_file ")?.parse::<u64>().ok())
            .context("missing inactive_file")?;
        let bytes = inactive.min(32 * 1024 * 1024);
        if bytes < 1024 * 1024 {
            return Ok(0);
        }
        let mut knob = self.open("memory.reclaim", OFlags::WRONLY)?;
        if cancelled.load(Ordering::Acquire) {
            return Ok(0);
        }
        let request = format!("{bytes} swappiness=0");
        // EAGAIN means that the kernel reclaimed less than requested.
        // Never retry the same event or claim a measured saving.
        match knob.write(request.as_bytes()) {
            Ok(n) => ensure!(n == request.len(), "short memory.reclaim write"),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e.into()),
        }
        Ok(bytes)
    }
}

fn scope_path(info: &str, name: &str) -> Option<PathBuf> {
    let relative = info.lines().find_map(|l| l.strip_prefix("0::/"))?;
    let path = Path::new(relative);
    (path.file_name() == Some(OsStr::new(name))
        && path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_))))
    .then(|| Path::new("/sys/fs/cgroup").join(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_lifetime_follows_the_session_in_one_direction() {
        let manager = Manager {
            program: "/usr/bin/systemd-run".into(),
            available: OnceCell::new(),
        };
        let command = manager.command("app-cheetah-test.scope");
        let args: Vec<_> = command.get_args().collect();
        for option in [
            "--property=PartOf=cheetah-session.target",
            "--property=After=cheetah-session.target",
        ] {
            assert!(args.contains(&OsStr::new(option)));
        }
        assert!(!args.iter().any(|arg| {
            let arg = arg.to_string_lossy();
            arg.contains("Requires=") || arg.contains("BindsTo=") || arg.contains("Wants=")
        }));
    }

    #[test]
    fn no_fallback_to_parent_or_unrelated_scope() {
        let unit = "app-cheetah-42.scope";
        assert_eq!(
            scope_path("0::/user.slice/app-cheetah-42.scope\n", unit).unwrap(),
            Path::new("/sys/fs/cgroup/user.slice/app-cheetah-42.scope")
        );
        for wrong in [
            "0::/",
            "0::/user.slice/app.slice",
            "0::/user.slice/app-cheetah-42.scope (deleted)",
            "0::/user.slice/app-cheetah-42.scope/other",
            "0::/../app-cheetah-42.scope",
            "0::/user.slice/other.scope",
            "0::/user.slice/app-cheetah-142.scope",
        ] {
            assert!(scope_path(wrong, unit).is_none());
        }
    }

    #[test]
    fn reclaim_is_cancellable_and_targets_only_cold_file_pages() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("cgroup.procs"), "123\n456\n").unwrap();
        let path = root.path().join("memory.reclaim");
        std::fs::write(&path, "").unwrap();
        let stats = root.path().join("memory.stat");
        std::fs::write(&stats, "anon 1000000000\ninactive_file 900000000\n").unwrap();
        let group = Group(Arc::new(File::open(root.path()).unwrap()));
        let reclaim = |leader, protected, stop| {
            group
                .reclaim(leader, &protected, &AtomicBool::new(stop))
                .unwrap()
        };
        assert_eq!(reclaim(123, HashSet::new(), true), 0);
        assert_eq!(reclaim(123, HashSet::from([456]), false), 0);
        assert_eq!(reclaim(789, HashSet::new(), false), 0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
        assert_eq!(reclaim(123, HashSet::new(), false), 32 * 1024 * 1024);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "33554432 swappiness=0"
        );
        std::fs::write(&stats, "inactive_file 65536\n").unwrap();
        assert_eq!(reclaim(123, HashSet::new(), false), 0);
    }

    #[tokio::test]
    #[ignore = "requires a real user manager and a writable cgroup v2 memory controller"]
    async fn one_disposable_child_in_a_private_scope() -> Result<()> {
        let binary =
            std::env::var_os("CHEETAH_TEST_SYSTEMD_RUN").context("CHEETAH_TEST_SYSTEMD_RUN")?;
        let launcher = Runner::new(Some(binary.into()));
        let (mut cmd, name) = launcher.command(OsStr::new("sleep")).await;
        let name = name.context("manager did not accept scopes")?;
        cmd.arg("2");
        let mut child = services::spawn_process(cmd, true).await?;
        let pid = child.id().context("sleep exited early")?;
        let group = Group::observe(pid, &name)
            .await
            .context("missing dedicated scope")?;
        let mut pids = String::new();
        group
            .open("cgroup.procs", OFlags::RDONLY)?
            .read_to_string(&mut pids)?;
        assert_eq!(pids.trim(), pid.to_string());
        let mut knob = group.open("memory.reclaim", OFlags::WRONLY)?;
        match knob.write_all(b"4096 swappiness=0") {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            result => result?,
        }
        assert!(child.wait().await?.success());
        Ok(())
    }
}
