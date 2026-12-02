//! Running one copy of the command under test.
//!
//! Each run gets its own process group, so a timeout or the end of the run can
//! clean up anything the test left running, and its output goes to a log file
//! that the report can quote from.

use std::fs::File;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Set by the signal handler on SIGINT, SIGTERM or SIGHUP.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_interrupt(_sig: libc::c_int) {
    // An atomic store is async-signal-safe.
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// Catch SIGINT, SIGTERM and SIGHUP. Every run sits in its own process group,
/// so Ctrl-C at the terminal reaches only Flake Court; the handler only records
/// the signal, and the run that is waiting kills its group and the trial stops.
pub fn catch_interrupts() {
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: installs a handler that only stores to an atomic; the
        // sigaction struct is fully initialised before the call.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
            libc::sigemptyset(&mut sa.sa_mask);
            sa.sa_flags = libc::SA_RESTART;
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
}

/// Whether an interrupt has arrived since the handler was installed.
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// How a run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
    Timeout,
    /// Stopped because Flake Court itself was interrupted.
    Interrupted,
    SpawnError(String),
}

impl Exit {
    pub fn passed(&self) -> bool {
        matches!(self, Exit::Code(0))
    }

    pub fn describe(&self) -> String {
        match self {
            Exit::Code(c) => format!("exit {c}"),
            Exit::Signal(s) => format!("killed by signal {s}"),
            Exit::Timeout => "timed out".to_string(),
            Exit::Interrupted => "interrupted".to_string(),
            Exit::SpawnError(e) => format!("could not start: {e}"),
        }
    }
}

/// Everything needed to start one copy of the command.
#[derive(Clone, Debug)]
pub struct RunSpec {
    pub argv: Vec<String>,
    pub set_env: Vec<(String, String)>,
    pub remove_env: Vec<String>,
    pub timeout: Duration,
    pub log: PathBuf,
    pub isolate_network: bool,
}

#[derive(Clone, Debug)]
pub struct Outcome {
    pub exit: Exit,
    pub duration: Duration,
}

/// A started copy of the command.
pub struct Running {
    child: Child,
    pgid: i32,
    started: Instant,
    timeout: Duration,
}

impl Running {
    /// Wait for the copy to finish or time out, then kill whatever is left in its
    /// process group.
    pub fn wait(mut self) -> Outcome {
        let exit = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    break match (status.code(), status.signal()) {
                        (Some(c), _) => Exit::Code(c),
                        (None, Some(s)) => Exit::Signal(s),
                        (None, None) => Exit::Code(-1),
                    };
                }
                Ok(None) => {
                    if interrupted() {
                        kill_group(self.pgid);
                        let _ = self.child.wait();
                        break Exit::Interrupted;
                    }
                    if self.started.elapsed() >= self.timeout {
                        kill_group(self.pgid);
                        let _ = self.child.wait();
                        break Exit::Timeout;
                    }
                    thread::sleep(Duration::from_millis(2));
                }
                Err(e) => break Exit::SpawnError(e.to_string()),
            }
        };
        let duration = self.started.elapsed();
        kill_group(self.pgid);
        Outcome { exit, duration }
    }
}

impl Running {
    /// Stop the copy at once: kill its process group and reap it.
    pub fn kill(mut self) {
        kill_group(self.pgid);
        let _ = self.child.wait();
    }
}

fn kill_group(pgid: i32) {
    if pgid > 0 {
        // SAFETY: kill(2) with a negative pid signals a process group we created.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
}

/// Start one copy. A spawn failure is reported as a finished run.
pub fn start(spec: &RunSpec) -> Result<Running, Outcome> {
    let started = Instant::now();
    let fail = |e: String| Outcome {
        exit: Exit::SpawnError(e),
        duration: started.elapsed(),
    };
    let Some((program, args)) = spec.argv.split_first() else {
        return Err(fail("empty command".into()));
    };
    let log = File::create(&spec.log).map_err(|e| fail(format!("log file: {e}")))?;
    let log2 = log.try_clone().map_err(|e| fail(e.to_string()))?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2));
    for k in &spec.remove_env {
        cmd.env_remove(k);
    }
    for (k, v) in &spec.set_env {
        cmd.env(k, v);
    }
    let netns = if spec.isolate_network {
        Some(NetnsSetup::prepare())
    } else {
        None
    };
    // SAFETY: the closure runs in the forked child before exec and only makes
    // async-signal-safe system calls on data prepared before the fork.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if let Some(n) = &netns {
                n.enter()?;
            }
            Ok(())
        });
    }
    match cmd.spawn() {
        Ok(child) => {
            let pgid = child.id() as i32;
            Ok(Running {
                child,
                pgid,
                started,
                timeout: spec.timeout,
            })
        }
        Err(e) => Err(fail(e.to_string())),
    }
}

/// Run one copy to the end.
pub fn run(spec: &RunSpec) -> Outcome {
    match start(spec) {
        Ok(r) => r.wait(),
        Err(o) => o,
    }
}

/// The last `max_lines` non-blank lines of a log file, for the report. A Rust
/// stack backtrace and the note about enabling one are cut first, so the excerpt
/// shows the panic message rather than stack frames.
pub fn tail(path: &Path, max_lines: usize) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text
        .lines()
        .take_while(|l| l.trim() != "stack backtrace:")
        .filter(|l| !l.trim().is_empty())
        .filter(|l| {
            !l.starts_with("note: run with `RUST_BACKTRACE=")
                && !l.starts_with("note: Some details are omitted")
        })
        .collect();
    let from = lines.len().saturating_sub(max_lines);
    lines[from..].join("\n")
}

/// Data for moving the child into a new network namespace that has only a
/// loopback interface. Unprivileged: the child first enters a new user namespace
/// in which its own user and group are mapped to themselves.
#[derive(Debug)]
struct NetnsSetup {
    uid_map: Vec<u8>,
    gid_map: Vec<u8>,
}

impl NetnsSetup {
    fn prepare() -> Self {
        // SAFETY: getuid and getgid cannot fail.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        NetnsSetup {
            uid_map: format!("{uid} {uid} 1\n").into_bytes(),
            gid_map: format!("{gid} {gid} 1\n").into_bytes(),
        }
    }

    /// Runs in the child between fork and exec.
    fn enter(&self) -> std::io::Result<()> {
        // SAFETY: plain system calls on buffers owned by self; see pre_exec above.
        unsafe {
            if libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            write_file(c"/proc/self/setgroups", b"deny")?;
            write_file(c"/proc/self/uid_map", &self.uid_map)?;
            write_file(c"/proc/self/gid_map", &self.gid_map)?;
            loopback_up()
        }
    }
}

unsafe fn write_file(path: &std::ffi::CStr, data: &[u8]) -> std::io::Result<()> {
    let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let n = libc::write(fd, data.as_ptr().cast(), data.len());
    libc::close(fd);
    if n < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

unsafe fn loopback_up() -> std::io::Result<()> {
    let sock = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
    if sock < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut req: libc::ifreq = std::mem::zeroed();
    for (dst, src) in req.ifr_name.iter_mut().zip(b"lo\0") {
        *dst = *src as libc::c_char;
    }
    let mut result = Ok(());
    if libc::ioctl(sock, libc::SIOCGIFFLAGS as _, &mut req) != 0 {
        result = Err(std::io::Error::last_os_error());
    } else {
        req.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short;
        if libc::ioctl(sock, libc::SIOCSIFFLAGS as _, &req) != 0 {
            result = Err(std::io::Error::last_os_error());
        }
    }
    libc::close(sock);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(argv: &[&str], dir: &Path) -> RunSpec {
        RunSpec {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            set_env: vec![],
            remove_env: vec![],
            timeout: Duration::from_secs(10),
            log: dir.join("log"),
            isolate_network: false,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fc-runner-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn exit_status_is_the_verdict() {
        let d = scratch("exit");
        assert_eq!(run(&spec(&["true"], &d)).exit, Exit::Code(0));
        assert_eq!(run(&spec(&["false"], &d)).exit, Exit::Code(1));
        assert!(!Exit::Timeout.passed());
    }

    #[test]
    fn output_lands_in_the_log() {
        let d = scratch("log");
        let s = spec(&["sh", "-c", "echo one; echo two >&2; exit 3"], &d);
        assert_eq!(run(&s).exit, Exit::Code(3));
        assert_eq!(tail(&s.log, 5), "one\ntwo");
        assert_eq!(tail(&s.log, 1), "two");
    }

    #[test]
    fn tail_skips_a_rust_backtrace() {
        let d = scratch("backtrace");
        let log = d.join("log");
        std::fs::write(
            &log,
            "\nthread 'main' panicked at src/main.rs:3:5:\nboom\n\nstack backtrace:\n   0: frame\n   1: frame\n",
        )
        .unwrap();
        assert_eq!(
            tail(&log, 3),
            "thread 'main' panicked at src/main.rs:3:5:\nboom"
        );
    }

    #[test]
    fn timeout_kills_the_whole_group() {
        let d = scratch("timeout");
        let marker = d.join("survived");
        let script = format!("(sleep 1; touch {}) & sleep 30", marker.display());
        let mut s = spec(&["sh", "-c", &script], &d);
        s.timeout = Duration::from_millis(200);
        let o = run(&s);
        assert_eq!(o.exit, Exit::Timeout);
        assert!(o.duration < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(1500));
        assert!(!marker.exists(), "background child outlived the run");
    }

    #[test]
    fn environment_is_applied() {
        let d = scratch("env");
        let mut s = spec(
            &["sh", "-c", "test \"$FC_X\" = yes && test -z \"$HOME\""],
            &d,
        );
        s.set_env.push(("FC_X".into(), "yes".into()));
        s.remove_env.push("HOME".into());
        assert_eq!(run(&s).exit, Exit::Code(0));
    }

    #[test]
    fn missing_program_is_a_spawn_error() {
        let d = scratch("spawn");
        let o = run(&spec(&["/nonexistent/flake-court-test"], &d));
        assert!(matches!(o.exit, Exit::SpawnError(_)), "{:?}", o.exit);
    }
}
