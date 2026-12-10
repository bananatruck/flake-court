//! Running one copy of the command under test.
//!
//! Each run gets its own process group, so a timeout or the end of the run can
//! clean up anything the test left running (a process that left the group with
//! setsid is found as an orphan reparented to Flake Court), and its output goes
//! to a log file that the report can quote from.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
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

/// Most bytes of output kept per run: the end of the output, which the report
/// quotes. Earlier output is dropped, so a test that floods its output cannot
/// fill the disk.
pub const LOG_CAP: usize = 1 << 20;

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
    output: OutputTail,
    mark: String,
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
        kill_leftovers(&self.mark, self.pgid);
        self.output.finish();
        Outcome { exit, duration }
    }
}

impl Running {
    /// Stop the copy at once: kill its process group and reap it.
    pub fn kill(mut self) {
        kill_group(self.pgid);
        let _ = self.child.wait();
        kill_leftovers(&self.mark, self.pgid);
        self.output.finish();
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
    // Check the log can be written before starting anything.
    File::create(&spec.log).map_err(|e| fail(format!("log file: {e}")))?;
    let (read_end, write_end) = pipe().map_err(|e| fail(format!("output pipe: {e}")))?;
    let write_end2 = write_end.try_clone().map_err(|e| fail(e.to_string()))?;
    become_subreaper();
    let mark = format!(
        "{}-{}",
        std::process::id(),
        RUN_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(write_end))
        .stderr(Stdio::from(write_end2));
    for k in &spec.remove_env {
        cmd.env_remove(k);
    }
    for (k, v) in &spec.set_env {
        cmd.env(k, v);
    }
    cmd.env(RUN_MARK, &mark);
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
    let spawned = cmd.spawn();
    // The parent's copies of the write end must be closed, or the reader would
    // never see the end of the output.
    drop(cmd);
    match spawned {
        Ok(child) => {
            let pgid = child.id() as i32;
            Ok(Running {
                child,
                pgid,
                started,
                timeout: spec.timeout,
                output: OutputTail::start(read_end, spec.log.clone()),
                mark,
            })
        }
        Err(e) => Err(fail(e.to_string())),
    }
}

fn pipe() -> std::io::Result<(File, OwnedFd)> {
    let mut fds = [0; 2];
    // SAFETY: pipe2 writes two new descriptors into the array, which we own.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just created and are owned only here.
    unsafe { Ok((File::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

/// The last `LOG_CAP` bytes of a run's output, read from a pipe by a thread so
/// that a test which writes a lot can never block or fill the disk.
struct OutputTail {
    kept: Arc<Mutex<(VecDeque<u8>, u64)>>,
    done: mpsc::Receiver<()>,
    stop: Arc<AtomicBool>,
    reader: thread::JoinHandle<()>,
    log: PathBuf,
}

/// How long the reader waits for output before it looks at its stop flag.
const READER_TICK_MS: libc::c_int = 100;

impl OutputTail {
    fn start(mut pipe: File, log: PathBuf) -> Self {
        let kept = Arc::new(Mutex::new((VecDeque::new(), 0u64)));
        let (tx, done) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let shared = kept.clone();
        let stopped = stop.clone();
        let reader = thread::spawn(move || {
            let mut buf = [0u8; 64 * 1024];
            let fd = pipe.as_raw_fd();
            // Read only after poll says the pipe is readable, so the read never
            // blocks and the stop flag is seen within one tick.
            while !stopped.load(Ordering::SeqCst) {
                let mut p = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one pollfd for a descriptor this thread owns.
                let ready = unsafe { libc::poll(&mut p, 1, READER_TICK_MS) };
                if ready < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if ready == 0 {
                    continue;
                }
                let n = match pipe.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                };
                let mut k = shared.lock().unwrap_or_else(|e| e.into_inner());
                k.0.extend(&buf[..n]);
                let over = k.0.len().saturating_sub(LOG_CAP);
                k.0.drain(..over);
                k.1 += over as u64;
            }
            let _ = tx.send(());
        });
        OutputTail {
            kept,
            done,
            stop,
            reader,
            log,
        }
    }

    /// Write the kept output to the log file. Waits briefly for the end of the
    /// output: a process that left the run's group can hold the pipe open, and
    /// then the reader is stopped, its end of the pipe closed, and what has
    /// arrived so far is written.
    fn finish(self) {
        let _ = self.done.recv_timeout(Duration::from_secs(2));
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.reader.join();
        let k = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        let (bytes, dropped) = (&k.0, k.1);
        let Ok(mut f) = File::create(&self.log) else {
            return;
        };
        let mut body: Vec<u8> = bytes.iter().copied().collect();
        if dropped > 0 {
            // Start at a line boundary, so the first kept line is whole.
            let cut = body.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1);
            let dropped = dropped + cut as u64;
            body.drain(..cut);
            let _ = writeln!(
                f,
                "[flake-court: dropped the first {dropped} bytes of output, kept the last {}]",
                body.len()
            );
        }
        let _ = f.write_all(&body);
    }
}

/// Environment variable that marks every process of one run, so the processes
/// that left the run's group can be told apart from other children.
pub const RUN_MARK: &str = "FLAKE_COURT_RUN";

static RUN_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Make this process the reaper of its orphaned descendants (Linux), so a
/// process that leaves a run's group with setsid() is reparented here when its
/// parent dies, and `kill_leftovers` can find it.
fn become_subreaper() {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        // SAFETY: prctl with PR_SET_CHILD_SUBREAPER only sets a process flag.
        ONCE.call_once(|| unsafe {
            libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
        });
    }
}

/// Kill and reap the processes of one run that outlived its process group:
/// children of this process (reparented to it as subreaper) whose environment
/// carries the run's mark. Repeats until none are left, since killing one can
/// orphan its own children. An empty scan is final only when no child is in
/// the middle of exiting: such a child has already lost its environment, so it
/// cannot be told apart, but its own children are handed to this process only
/// when it becomes a zombie, and one of them may carry the mark. Members of
/// the run's group `group` that were handed to this process and then killed
/// with the group are reaped too, or each would stay a zombie until the trial
/// ends.
// limit: a leftover that cleared its environment (exec with an empty one), or
// a platform without child subreapers, escapes this; a PID namespace per run
// would catch both.
fn kill_leftovers(mark: &str, group: i32) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: getpid cannot fail.
        let me = unsafe { libc::getpid() };
        let needle = format!("{RUN_MARK}={mark}");
        // Exiting takes microseconds; the bound only keeps a stuck exit from
        // stalling the trial.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut rounds = 0;
        loop {
            let (marked, exiting, killed) = scan_children(me, group, needle.as_bytes());
            for pid in killed {
                // SAFETY: pid is a zombie child of this process that no
                // `Child` handle waits for (it is not a group leader), so it
                // cannot have been reaped and reused before this waitpid.
                unsafe {
                    libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG);
                }
            }
            if marked.is_empty() {
                if exiting == 0 || Instant::now() >= deadline {
                    return;
                }
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            rounds += 1;
            if rounds > 100 {
                return;
            }
            for pid in marked {
                // SAFETY: pid is a child of this process, so it cannot have
                // been reaped and reused before this waitpid.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                    libc::waitpid(pid, std::ptr::null_mut(), 0);
                }
            }
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = (mark, group);
}

/// What one child of this process is, for the cleanup of one run.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[derive(Debug, PartialEq, Eq)]
enum ChildKind {
    /// Not a child, a zombie, or a child without the run's mark.
    Other,
    /// A live child that carries the run's mark.
    Marked,
    /// A child that has released its address space (so its environment reads
    /// empty) but is not a zombie yet: its children are not handed on yet.
    Exiting,
    /// A zombie in the run's process group other than its leader: it was
    /// handed to this process when its parent died, then killed with the
    /// group, and only this process can reap it.
    Killed,
}

/// Classify the process whose `/proc/<pid>/stat` is `stat`, for the run whose
/// process group is `group`; `environ` reads its environment and is called
/// only when needed.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn child_kind(
    stat: &str,
    parent: i32,
    group: i32,
    environ: impl FnOnce() -> Option<Vec<u8>>,
    needle: &[u8],
) -> ChildKind {
    // The fields after the command name, which is in parentheses and may
    // itself contain spaces or parentheses: state, ppid, ... (proc(5)).
    let fields: Vec<&str> = stat
        .rsplit(')')
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect();
    if fields.get(1).and_then(|p| p.parse::<i32>().ok()) != Some(parent) {
        return ChildKind::Other;
    }
    // A zombie has already handed its children on. The group leader is the
    // run's own `Child`, which is waited for elsewhere.
    if matches!(fields.first(), Some(&("Z" | "X" | "x"))) {
        let pid = stat.split_whitespace().next().and_then(|p| p.parse().ok());
        let pgrp = fields.get(2).and_then(|p| p.parse().ok());
        return if group > 0 && pgrp == Some(group) && pid != Some(group) {
            ChildKind::Killed
        } else {
            ChildKind::Other
        };
    }
    // vsize, field 23 of stat, is 0 once the address space is gone.
    if fields.get(20) == Some(&"0") {
        return ChildKind::Exiting;
    }
    if environ().is_some_and(|env| env.split(|&b| b == 0).any(|kv| kv == needle)) {
        ChildKind::Marked
    } else {
        ChildKind::Other
    }
}

/// The children of `parent` whose environment contains `needle`, how many
/// children are exiting, and the zombies of `group` to reap, from /proc.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn scan_children(parent: i32, group: i32, needle: &[u8]) -> (Vec<i32>, usize, Vec<i32>) {
    let mut marked = Vec::new();
    let mut exiting = 0;
    let mut killed = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return (marked, exiting, killed);
    };
    for pid in dir.filter_map(|e| e.ok()?.file_name().to_str()?.parse::<i32>().ok()) {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            continue;
        };
        let environ = || std::fs::read(format!("/proc/{pid}/environ")).ok();
        match child_kind(&stat, parent, group, environ, needle) {
            ChildKind::Marked => marked.push(pid),
            ChildKind::Exiting => exiting += 1,
            ChildKind::Killed => killed.push(pid),
            ChildKind::Other => {}
        }
    }
    (marked, exiting, killed)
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

    /// A scratch directory, removed when dropped unless the test is failing.
    struct Scratch(PathBuf);

    impl std::ops::Deref for Scratch {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            if !thread::panicking() {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    fn scratch(name: &str) -> Scratch {
        let d = std::env::temp_dir().join(format!("fc-runner-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Scratch(d)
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

    /// True while `pid` is a live process; a zombie counts as gone, since a
    /// container's init may not reap orphans.
    fn alive(pid: &str) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit(')')
                .next()
                .is_some_and(|rest| !rest.trim_start().starts_with('Z'))
        })
    }

    #[test]
    fn timeout_kills_the_whole_group() {
        // A background descendant records its own pid; after the timeout it
        // must be gone, not merely late.
        let d = scratch("timeout");
        let pidfile = d.join("descendant.pid");
        let _ = std::fs::remove_file(&pidfile);
        let script = format!("sleep 30 & echo $! > {}; sleep 30", pidfile.display());
        let mut s = spec(&["sh", "-c", &script], &d);
        s.timeout = Duration::from_secs(1);
        let o = run(&s);
        assert_eq!(o.exit, Exit::Timeout);
        assert!(o.duration < Duration::from_secs(5));
        let pid = std::fs::read_to_string(&pidfile).unwrap();
        let pid = pid.trim();
        assert!(!pid.is_empty());
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!alive(pid), "background descendant {pid} outlived the run");
    }

    /// Wait up to five seconds for `pid` to be gone.
    fn gone(pid: &str) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        !alive(pid)
    }

    #[test]
    fn a_process_that_leaves_the_group_is_killed_after_the_run() {
        // setsid takes the daemon out of the run's process group, so killing
        // the group does not reach it. It records its own pid, then the run
        // times out (first script) or ends normally (second): either way the
        // daemon must be gone, and the run must not wait on the output it
        // still holds open.
        let d = scratch("setsid");
        for (n, rest) in [(1, "sleep 30"), (2, "exit 0")] {
            let pidfile = d.join(format!("daemon-{n}.pid"));
            let _ = std::fs::remove_file(&pidfile);
            let script = format!(
                "setsid sh -c 'echo $$ > {}; exec sleep 30' & \
                 while ! test -s {}; do sleep 0.01; done; {rest}",
                pidfile.display(),
                pidfile.display()
            );
            let mut s = spec(&["sh", "-c", &script], &d);
            s.timeout = Duration::from_secs(1);
            let started = Instant::now();
            let o = run(&s);
            assert_eq!(o.exit, if n == 1 { Exit::Timeout } else { Exit::Code(0) });
            assert!(
                started.elapsed() < Duration::from_millis(1800),
                "run took {:?}",
                started.elapsed()
            );
            let pid = std::fs::read_to_string(&pidfile).unwrap();
            let pid = pid.trim();
            assert!(!pid.is_empty());
            assert!(gone(pid), "setsid daemon {pid} outlived the run");
        }
    }

    /// True while `pid` is a zombie whose parent is this process.
    fn our_zombie(pid: &str) -> bool {
        let me = std::process::id().to_string();
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            let fields: Vec<&str> = stat
                .rsplit(')')
                .next()
                .unwrap_or("")
                .split_whitespace()
                .collect();
            fields.first() == Some(&"Z") && fields.get(1) == Some(&me.as_str())
        })
    }

    #[test]
    fn a_process_killed_with_the_run_s_group_is_reaped() {
        // The shell exits and leaves a background job in the run's group. The
        // job is reparented to Flake Court, the subreaper, and killed with the
        // group; it must then be reaped, not left as a zombie child for the
        // rest of the trial, where every one counts against the user's
        // process limit.
        let d = scratch("reap");
        for (n, rest) in [(1, "exit 0"), (2, "sleep 30")] {
            let pidfile = d.join(format!("job-{n}.pid"));
            let _ = std::fs::remove_file(&pidfile);
            let script = format!("sleep 30 & echo $! > {}; {rest}", pidfile.display());
            let mut s = spec(&["sh", "-c", &script], &d);
            s.timeout = Duration::from_secs(1);
            run(&s);
            let pid = std::fs::read_to_string(&pidfile).unwrap();
            let pid = pid.trim();
            assert!(!pid.is_empty());
            assert!(gone(pid), "background job {pid} outlived the run");
            assert!(!our_zombie(pid), "background job {pid} was left a zombie");
        }
    }

    #[test]
    fn an_output_reader_held_open_by_an_escaped_process_is_stopped() {
        // Here the test itself plays the escaped descendant that keeps the
        // output pipe open. After the wait for the end of the output, the
        // reader must be gone and the pipe closed, not left blocked holding a
        // thread, a descriptor and up to LOG_CAP bytes.
        let d = scratch("reader");
        let (read, write) = pipe().unwrap();
        let mut w = File::from(write);
        w.write_all(b"kept\n").unwrap();
        let started = Instant::now();
        OutputTail::start(read, d.join("log")).finish();
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(tail(&d.join("log"), 1), "kept");
        let e = w.write_all(b"more").unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::BrokenPipe);
    }

    /// A /proc/<pid>/stat line with the given state, parent and vsize.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn stat_line(state: &str, ppid: i32, vsize: u64) -> String {
        let mut f: Vec<String> = vec![state.into(), ppid.to_string()];
        f.extend((5..23).map(|_| "0".to_string()));
        f.push(vsize.to_string());
        f.extend((24..53).map(|_| "0".to_string()));
        format!("4242 (odd) name) {}", f.join(" "))
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn only_zombies_of_the_run_s_group_other_than_its_leader_are_reaped() {
        // Field 5 of stat, the process group, follows the parent.
        let in_group = |pid: i32, pgrp: i32| {
            stat_line("Z", 7, 0).replacen(
                "4242 (odd) name) Z 7 0 ",
                &format!("{pid} (odd) name) Z 7 {pgrp} "),
                1,
            )
        };
        let none = || None;
        let needle = b"FLAKE_COURT_RUN=1-2";
        assert_eq!(
            child_kind(&in_group(4242, 900), 7, 900, none, needle),
            ChildKind::Killed
        );
        // The leader is the run's own Child, waited for by its handle.
        assert_eq!(
            child_kind(&in_group(900, 900), 7, 900, none, needle),
            ChildKind::Other
        );
        // A zombie of another run's group is that run's to reap.
        assert_eq!(
            child_kind(&in_group(4242, 901), 7, 900, none, needle),
            ChildKind::Other
        );
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_child_that_is_exiting_keeps_the_cleanup_scan_going() {
        // An exiting child reads with an empty environment and is not a zombie
        // yet; a marked setsid child of it is still its own child, so an empty
        // scan in that moment must not end the cleanup.
        let needle = b"FLAKE_COURT_RUN=1-2";
        let marked = || Some(b"A=1\0FLAKE_COURT_RUN=1-2\0".to_vec());
        let empty = || Some(Vec::new());
        assert_eq!(
            child_kind(&stat_line("R", 7, 0), 7, 0, empty, needle),
            ChildKind::Exiting
        );
        assert_eq!(
            child_kind(&stat_line("D", 7, 0), 7, 0, empty, needle),
            ChildKind::Exiting
        );
        // A zombie has handed its children on already.
        assert_eq!(
            child_kind(&stat_line("Z", 7, 0), 7, 0, empty, needle),
            ChildKind::Other
        );
        assert_eq!(
            child_kind(&stat_line("S", 7, 4096), 7, 0, marked, needle),
            ChildKind::Marked
        );
        assert_eq!(
            child_kind(&stat_line("S", 7, 4096), 7, 0, empty, needle),
            ChildKind::Other
        );
        // Not a child of this process: never looked at further.
        assert_eq!(
            child_kind(&stat_line("R", 8, 0), 7, 0, marked, needle),
            ChildKind::Other
        );
        assert_eq!(
            child_kind(&stat_line("S", 8, 4096), 7, 0, marked, needle),
            ChildKind::Other
        );
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn the_scan_sees_a_live_marked_child_and_the_stat_fields_it_reads() {
        // This process's own stat: a live process with an address space.
        let me = unsafe { libc::getpid() };
        let ppid = unsafe { libc::getppid() };
        let stat = std::fs::read_to_string(format!("/proc/{me}/stat")).unwrap();
        let mine = || std::fs::read(format!("/proc/{me}/environ")).ok();
        assert_eq!(
            child_kind(&stat, ppid, 0, mine, b"\0nothing"),
            ChildKind::Other
        );
        assert_eq!(
            child_kind(&stat, ppid, 0, || Some(b"M=1\0".to_vec()), b"M=1"),
            ChildKind::Marked
        );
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
    fn huge_output_keeps_only_its_tail() {
        // 40 MB of output: the run must finish (no pipe deadlock), keep at most
        // LOG_CAP bytes on disk, and still show how the output ended.
        let d = scratch("huge");
        let s = spec(
            &[
                "sh",
                "-c",
                "head -c 40000000 /dev/zero | tr '\\0' x; echo; echo END; exit 4",
            ],
            &d,
        );
        assert_eq!(run(&s).exit, Exit::Code(4));
        let size = std::fs::metadata(&s.log).unwrap().len();
        assert!(size <= LOG_CAP as u64 + 200, "log is {size} bytes");
        assert_eq!(tail(&s.log, 1), "END");
        let text = std::fs::read_to_string(&s.log).unwrap();
        assert!(
            text.starts_with("[flake-court: dropped the first "),
            "{}",
            &text[..80]
        );
    }

    #[test]
    fn death_by_signal_is_a_failure_told_apart_from_an_exit_code() {
        let d = scratch("signal");
        let o = run(&spec(&["sh", "-c", "kill -SEGV $$"], &d));
        assert_eq!(o.exit, Exit::Signal(libc::SIGSEGV));
        assert!(!o.exit.passed());
        assert_eq!(o.exit.describe(), "killed by signal 11");
        // A shell that reports a signal through its own exit code is a code.
        let o = run(&spec(&["sh", "-c", "exit 139"], &d));
        assert_eq!(o.exit, Exit::Code(139));
    }

    #[test]
    fn missing_program_is_a_spawn_error() {
        let d = scratch("spawn");
        let o = run(&spec(&["/nonexistent/flake-court-test"], &d));
        assert!(matches!(o.exit, Exit::SpawnError(_)), "{:?}", o.exit);
    }
}
