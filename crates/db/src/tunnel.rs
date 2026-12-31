//! What a connection goes through (`ssh`, `kubectl port-forward`, an older
//! connection's own script): started before connecting, kept running while the
//! connection is open, started again when it has died, and stopped with the connection.
//!
//! The command runs in the user's login shell, so its PATH has Homebrew, krew and
//! the like, as in Terminal (an app opened from the Dock gets a bare PATH). It runs
//! in its own process group, so stopping it stops whatever it started. A watcher in
//! the same group ends it when Livingstone's end of a pipe closes, which happens on
//! quit or crash too, so a forward never outlives the app.

use std::io::Read as _;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use livingstone_core::{DbError, ErrorKind, PgTarget, Result};

/// The command line's stand-in for a free local port.
pub const PORT_PLACEHOLDER: &str = "{port}";

/// How long to wait for the port to accept connections. Allows for a browser
/// sign-in (SSO) that the command may start.
const READY_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs the user's command with `sh`, behind a watcher that stops the whole process
/// group (command, its children, the watcher) when stdin, Livingstone's pipe, closes.
/// The command's own stdin is /dev/null: it can't prompt.
const SCRIPT: &str = r#"exec 3<&0
eval "$LIVINGSTONE_START_COMMAND" </dev/null &
pid=$!
(read _ <&3; kill 0) &
wait $pid"#;

/// Answers `ssh`'s questions (a passphrase, a new server's fingerprint) in the app:
/// the program `ssh` starts to ask, and the socket that program finds the app at.
static ASKPASS: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
/// The environment variable that carries the socket.
pub const ASKPASS_SOCKET: &str = "LIVINGSTONE_ASKPASS";

pub fn set_askpass(program: PathBuf, socket: PathBuf) {
    let _ = ASKPASS.set((program, socket));
}

/// Questions the user hasn't answered yet. Meanwhile no tunnel is given up on.
static QUESTIONS: AtomicUsize = AtomicUsize::new(0);

/// Held while a question is on screen.
pub struct Question(());

impl Question {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        QUESTIONS.fetch_add(1, Ordering::SeqCst);
        Self(())
    }
}

impl Drop for Question {
    fn drop(&mut self) {
        QUESTIONS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct Tunnel {
    /// The command with the port filled in, or what is wrong with the settings.
    command: std::result::Result<String, String>,
    /// What to call it in messages: "ssh", "kubectl", "The connection script".
    name: &'static str,
    /// Where it makes the database reachable.
    host: String,
    port: u16,
    /// The port is ours (`{port}`), not one someone else may already serve.
    own_port: bool,
    timeout: Duration,
    running: Mutex<Option<Running>>,
    /// Set by [`Tunnel::abort`] (the user cancelled connecting): the wait stops and
    /// the command is stopped.
    aborted: std::sync::atomic::AtomicBool,
}

struct Running {
    child: Child,
    /// Held open; closing it (drop, quit, crash) tells the watcher to stop.
    _stdin: Option<ChildStdin>,
    /// The command's output, last few kB, for error messages.
    output: Arc<Mutex<String>>,
}

impl Tunnel {
    /// The tunnel for a Postgres target that goes through something, and the target to
    /// connect to through it (`127.0.0.1` and a free port). `None` for a direct one.
    pub fn plan(target: &PgTarget) -> Option<(Tunnel, PgTarget)> {
        let mut through = target.clone();
        let (command, name, own_port) = if let Some(reach) = &target.reach {
            through.host = "127.0.0.1".into();
            through.port = free_port().unwrap_or(0);
            (reach.command(&target.host, target.port, through.port), reach.program(), true)
        } else {
            let script = target.start_command.as_deref().map(str::trim).filter(|c| !c.is_empty())?;
            let own_port = script.contains(PORT_PLACEHOLDER);
            if own_port {
                through.host = "127.0.0.1".into();
                through.port = free_port().unwrap_or(0);
            }
            (Ok(script.replace(PORT_PLACEHOLDER, &through.port.to_string())), "The connection script", own_port)
        };
        let tunnel = Tunnel {
            command,
            name,
            host: through.host.clone(),
            port: through.port,
            own_port,
            timeout: READY_TIMEOUT,
            running: Mutex::new(None),
            aborted: Default::default(),
        };
        Some((tunnel, through))
    }

    /// Make sure the command is running and its port accepts connections: start it
    /// (again, if it has died) and wait. True when it was started just now. Blocking:
    /// core calls connectors on workers.
    pub fn ensure(&self) -> Result<bool> {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_aborted() {
            return Err(DbError::cancelled());
        }
        let alive = running.as_mut().is_some_and(|r| matches!(r.child.try_wait(), Ok(None)));
        if !alive {
            if let Some(dead) = running.take() {
                stop(dead);
            }
            // A fixed port something else already serves (a forward started by
            // hand): use it rather than fail on "address already in use". A port of
            // our own ({port}) taken by someone else can't be used at all.
            if self.reachable() {
                if self.own_port {
                    return Err(DbError::new(ErrorKind::Connect, format!("Port {} was free a moment ago but is now taken: try again", self.port)));
                }
                return Ok(false);
            }
            *running = Some(self.start()?);
        }
        let mut deadline = Instant::now() + self.timeout;
        loop {
            if self.reachable() {
                return Ok(!alive);
            }
            // The user is typing a passphrase: the clock starts again after it.
            if QUESTIONS.load(Ordering::SeqCst) > 0 {
                deadline = Instant::now() + self.timeout;
            }
            if self.is_aborted() {
                if let Some(r) = running.take() {
                    stop(r);
                }
                return Err(DbError::cancelled());
            }
            let r = running.as_mut().expect("started above");
            if let Ok(Some(status)) = r.child.try_wait() {
                // Its last words may still be in the pipe.
                std::thread::sleep(Duration::from_millis(50));
                let output = r.output.lock().map(|o| o.trim().to_string()).unwrap_or_default();
                if let Some(dead) = running.take() {
                    stop(dead);
                }
                let why = if output.is_empty() { format!("exited ({status})") } else { output };
                return Err(DbError::new(ErrorKind::Connect, format!("{} failed: {}", self.name, why.strip_prefix(&format!("{}: ", self.name)).unwrap_or(&why))));
            }
            if Instant::now() >= deadline {
                if let Some(r) = running.take() {
                    stop(r);
                }
                return Err(DbError::new(
                    ErrorKind::Connect,
                    format!("{} didn't get through within {} s", self.name, self.timeout.as_secs()),
                ));
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    }

    /// Stop it, so [`Tunnel::ensure`] starts a new one: it runs, but nothing comes
    /// through (a pod that was replaced, a network that changed).
    pub fn drop_dead(&self) {
        if let Some(r) = self.running.lock().unwrap_or_else(|e| e.into_inner()).take() {
            stop(r);
        }
        // Its port is free again once it is gone.
        let until = Instant::now() + Duration::from_secs(3);
        while self.own_port && self.reachable() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The last thing it said, to explain a connection that failed through it.
    pub fn said(&self) -> Option<String> {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let output = running.as_ref()?.output.lock().ok()?;
        output.lines().rev().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("Forwarding from") && !l.starts_with("Handling connection")).map(|l| format!("{}: {l}", self.name))
    }

    /// Stop waiting and stop the command (cancel connecting). Non-blocking: the
    /// waiting worker notices within a moment and stops the command itself.
    pub fn abort(&self) {
        self.aborted.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn is_aborted(&self) -> bool {
        self.aborted.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Is something serving the port? On this Mac (the usual case: a port-forward
    /// or `ssh -L`) this never connects: it checks whether the port is taken. A
    /// test connection that hangs up at once makes `kubectl port-forward` see a
    /// reset from the database and quit ("lost connection to pod").
    fn reachable(&self) -> bool {
        let addrs: Vec<SocketAddr> = (self.host.as_str(), self.port).to_socket_addrs().map(|a| a.collect()).unwrap_or_default();
        if !addrs.is_empty() && addrs.iter().all(|a| a.ip().is_loopback()) {
            return addrs.iter().any(|a| port_taken(*a));
        }
        addrs.iter().any(|a| TcpStream::connect_timeout(a, Duration::from_millis(300)).is_ok())
    }

    fn start(&self) -> Result<Running> {
        let command = self.command.as_ref().map_err(|e| DbError::new(ErrorKind::Connect, e.clone()))?;
        let mut child = spawn(command, self.name)?;
        let output = Arc::new(Mutex::new(String::new()));
        for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn std::io::Read + Send>), child.stderr.take().map(|p| Box::new(p) as _)].into_iter().flatten() {
            let output = output.clone();
            std::thread::spawn(move || collect(pipe, &output));
        }
        let stdin = child.stdin.take();
        Ok(Running { child, _stdin: stdin, output })
    }
}

/// Start a command the way the module's comment says. Closing the child's stdin stops it.
pub(crate) fn spawn(command: &str, name: &str) -> Result<Child> {
    spawn_script(SCRIPT, command, name)
}

/// The same for a command that reads the child's stdin itself, and ends with it.
pub(crate) fn spawn_with_input(command: &str, name: &str) -> Result<Child> {
    spawn_script(r#"eval "$LIVINGSTONE_START_COMMAND""#, command, name)
}

fn spawn_script(script: &str, command: &str, name: &str) -> Result<Child> {
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into());
    let mut cmd = Command::new(&shell);
    // A login shell reads ~/.zprofile (Homebrew's PATH) and the like; it then
    // hands over to sh, which runs the command behind the watcher.
    cmd.args(["-l", "-c", "exec /bin/sh -c \"$LIVINGSTONE_SCRIPT\""])
        .env("LIVINGSTONE_SCRIPT", script)
        .env("LIVINGSTONE_START_COMMAND", command)
        .env("PATH", fallback_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some((program, socket)) = ASKPASS.get() {
        // "force": never look for a terminal, there is none.
        cmd.env("SSH_ASKPASS", program).env("SSH_ASKPASS_REQUIRE", "force").env(ASKPASS_SOCKET, socket);
    }
    cmd.spawn().map_err(|e| DbError::new(ErrorKind::Connect, format!("{name} couldn't be started with {shell}: {e}")))
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        if let Some(r) = self.running.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
            stop(r);
        }
    }
}

/// Stop the command and everything it started (its process group).
fn stop(r: Running) {
    stop_child(r.child);
}

pub(crate) fn stop_child(mut child: Child) {
    let pid = child.id() as libc::pid_t;
    // SAFETY: signalling a process group we created; no memory is involved.
    unsafe {
        libc::killpg(pid, libc::SIGTERM);
    }
    // Reap it (without blocking for long) so no zombie is left.
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // SAFETY: as above.
        unsafe {
            libc::killpg(pid, libc::SIGKILL);
        }
        let _ = child.wait();
    });
}

/// Keep the last few kB of a pipe's output.
pub(crate) fn collect(mut pipe: Box<dyn std::io::Read + Send>, output: &Mutex<String>) {
    let mut buf = [0u8; 1024];
    while let Ok(n) = pipe.read(&mut buf) {
        if n == 0 {
            break;
        }
        if let Ok(mut out) = output.lock() {
            out.push_str(&String::from_utf8_lossy(&buf[..n]));
            if out.len() > 4096 {
                let cut = out.len() - 4096;
                let cut = (cut..out.len()).find(|&i| out.is_char_boundary(i)).unwrap_or(cut);
                out.drain(..cut);
            }
        }
    }
}

/// Is a local address's port bound by someone (a listener)? Found by trying to
/// bind it ourselves, then letting go at once.
fn port_taken(addr: SocketAddr) -> bool {
    matches!(std::net::TcpListener::bind(addr), Err(e) if e.kind() == std::io::ErrorKind::AddrInUse)
}

/// A port nothing listens on right now.
fn free_port() -> Option<u16> {
    std::net::TcpListener::bind("127.0.0.1:0").ok()?.local_addr().ok().map(|a| a.port())
}

/// The PATH the login shell starts from: the app's own plus the usual tool
/// folders, in case the shell's profile doesn't add them.
pub(crate) fn fallback_path() -> String {
    let mut path = std::env::var("PATH").unwrap_or_default();
    let home = std::env::var("HOME").unwrap_or_default();
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", &format!("{home}/.krew/bin")] {
        if !path.split(':').any(|p| p == dir) {
            if !path.is_empty() {
                path.push(':');
            }
            path.push_str(dir);
        }
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test at a time: they pick "free" ports at once, and macOS may hand two
    /// of them the same one, so one test's listener answers another's wait.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn target(command: &str) -> PgTarget {
        PgTarget { host: "localhost".into(), port: 5432, user: "u".into(), database: "d".into(), ssl_mode: Default::default(), reach: None, start_command: Some(command.into()) }
    }

    /// A stand-in for `kubectl port-forward`: listens on the port until stopped.
    fn listener() -> &'static str {
        "python3 -c 'import socket,sys,time; s=socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind((\"127.0.0.1\", int(sys.argv[1]))); s.listen(); time.sleep(600)' {port}"
    }

    #[test]
    fn no_command_no_tunnel() {
        let _serial = serial();
        let mut t = target("  ");
        assert!(Tunnel::plan(&t).is_none());
        t.start_command = None;
        assert!(Tunnel::plan(&t).is_none());
    }

    #[test]
    fn port_placeholder_points_the_connection_at_a_free_local_port() {
        let _serial = serial();
        let (tunnel, through) = Tunnel::plan(&target("kubectl port-forward svc/pg {port}:5432")).unwrap();
        assert_eq!(through.host, "127.0.0.1");
        assert_ne!(through.port, 0);
        assert_eq!(tunnel.command, Ok(format!("kubectl port-forward svc/pg {}:5432", through.port)));
        // Without it, the form's host and port are used as they are.
        let (_, through) = Tunnel::plan(&target("ssh -fN -L 5432:db:5432 bastion")).unwrap();
        assert_eq!((through.host.as_str(), through.port), ("localhost", 5432));
    }

    #[test]
    fn starts_waits_for_the_port_and_stops_on_drop() {
        let _serial = serial();
        let (tunnel, through) = Tunnel::plan(&target(listener())).unwrap();
        tunnel.ensure().unwrap();
        assert!(TcpStream::connect(("127.0.0.1", through.port)).is_ok());
        // Already running: no second start.
        tunnel.ensure().unwrap();
        drop(tunnel);
        let deadline = Instant::now() + Duration::from_secs(5);
        while TcpStream::connect(("127.0.0.1", through.port)).is_ok() {
            assert!(Instant::now() < deadline, "still listening after drop");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn restarts_a_command_that_died() {
        let _serial = serial();
        let (tunnel, through) = Tunnel::plan(&target(listener())).unwrap();
        tunnel.ensure().unwrap();
        let pid = tunnel.running.lock().unwrap().as_ref().unwrap().child.id();
        unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
        std::thread::sleep(Duration::from_millis(300));
        tunnel.ensure().unwrap();
        assert!(TcpStream::connect(("127.0.0.1", through.port)).is_ok());
    }

    #[test]
    fn abort_stops_the_wait_and_the_command() {
        let _serial = serial();
        let tunnel = Arc::new(Tunnel::plan(&target("sleep 30 # {port}")).unwrap().0);
        let waiting = {
            let tunnel = tunnel.clone();
            std::thread::spawn(move || tunnel.ensure())
        };
        std::thread::sleep(Duration::from_millis(500));
        let started = Instant::now();
        tunnel.abort();
        let err = waiting.join().unwrap().unwrap_err();
        assert_eq!(err.kind, ErrorKind::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
        assert!(tunnel.running.lock().unwrap().is_none(), "the command is still running");
    }

    #[test]
    fn never_connects_to_check_the_port() {
        let _serial = serial();
        // Like a fragile port-forward: quits when anything connects to it.
        let quits_on_connect = "python3 -c 'import socket,sys; s=socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind((\"127.0.0.1\", int(sys.argv[1]))); s.listen(); s.accept(); sys.exit(3)' {port}";
        let (tunnel, _) = Tunnel::plan(&target(quits_on_connect)).unwrap();
        tunnel.ensure().unwrap();
        tunnel.ensure().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let mut running = tunnel.running.lock().unwrap();
        assert!(matches!(running.as_mut().unwrap().child.try_wait(), Ok(None)), "the check connected and the forward quit");
    }

    #[test]
    fn runs_a_script_of_several_lines() {
        let _serial = serial();
        // Set things up first (here: a variable), then the long-running forward.
        let script = format!("PORT_TO_USE={{port}}\nexport PORT_TO_USE\n{}", listener().replace("{port}", "$PORT_TO_USE"));
        let (tunnel, through) = Tunnel::plan(&target(&script)).unwrap();
        tunnel.ensure().unwrap();
        assert!(TcpStream::connect(("127.0.0.1", through.port)).is_ok());
    }

    #[test]
    fn stops_when_livingstone_goes_away() {
        let _serial = serial();
        // Quit or crash closes Livingstone's end of the pipe, with no chance to signal.
        let (tunnel, through) = Tunnel::plan(&target(listener())).unwrap();
        tunnel.ensure().unwrap();
        let mut running = tunnel.running.lock().unwrap().take().unwrap();
        drop(running._stdin.take());
        let deadline = Instant::now() + Duration::from_secs(5);
        while TcpStream::connect(("127.0.0.1", through.port)).is_ok() {
            assert!(Instant::now() < deadline, "still listening after the pipe closed");
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = running.child.wait();
    }

    #[test]
    fn a_failing_command_reports_its_output() {
        let _serial = serial();
        let (tunnel, _) = Tunnel::plan(&target("echo 'error: services \"pg\" not found' >&2; exit 1 # {port}")).unwrap();
        let err = tunnel.ensure().unwrap_err();
        assert!(err.message.contains("services \"pg\" not found"), "{}", err.message);
    }

    #[test]
    fn gives_up_when_the_port_never_opens() {
        let _serial = serial();
        let (mut tunnel, _) = Tunnel::plan(&target("sleep 30 # {port}")).unwrap();
        tunnel.timeout = Duration::from_millis(800);
        let err = tunnel.ensure().unwrap_err();
        assert!(err.message.contains("didn't get through"), "{}", err.message);
    }

    #[test]
    fn the_login_shell_path_has_homebrew() {
        let _serial = serial();
        let (tunnel, _) = Tunnel::plan(&target("echo \"PATH=$PATH\" >&2; exit 1 # {port}")).unwrap();
        let err = tunnel.ensure().unwrap_err();
        assert!(err.message.contains("/opt/homebrew/bin") || err.message.contains("/usr/local/bin"), "{}", err.message);
    }
}
