//! Own one direct child and its Linux session or Windows job.
//! UI polling never reads or writes process pipes.
use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    Arc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "windows")]
mod windows;

const LOG_QUEUE: usize = 256;
const MAX_LINE_BYTES: usize = 4096;
const MAX_COMMAND_BYTES: usize = 4096;
const COMMAND_QUEUE: usize = 16;
const POLL_BUDGET: usize = 64;
const STOP_GRACE: Duration = Duration::from_secs(10);
const WORKER_POLL: Duration = Duration::from_millis(50);

#[derive(Default)]
pub(crate) struct Supervisor {
    child: Option<Child>,
    session: Option<tempfile::TempDir>,
    commands: Option<SyncSender<String>>,
    logs: Option<Receiver<String>>,
    dropped: Arc<AtomicUsize>,
    workers: Vec<JoinHandle<()>>,
    stop_requested: Arc<AtomicBool>,
    stop_since: Option<Instant>,
    force_sent: bool,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    descendants_reported: bool,
    #[cfg(target_os = "windows")]
    job: Option<windows::Job>,
    #[cfg(target_os = "windows")]
    job_assigned: bool,
    poll_failed: bool,
}

impl Supervisor {
    pub(crate) fn is_active(&self) -> bool {
        self.child.is_some()
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.is_active() || self.workers.iter().any(|worker| !worker.is_finished())
    }

    pub(crate) fn can_start(&self) -> Result<(), String> {
        if self.is_busy() {
            return Err("Previous server or pipe workers still active; stop the server and close any inherited pipes first".into());
        }
        Ok(())
    }

    pub(crate) fn launch(&mut self, launch: crate::launch::Launch) -> Result<(), String> {
        self.can_start()?;
        let result = self.start_private(launch.command, launch.secret.into());
        if self.is_active() {
            self.session = Some(launch.session);
        }
        result
    }

    #[cfg(test)]
    fn start(&mut self, cmd: Command) -> Result<(), String> {
        self.start_private(cmd, "".into())
    }

    fn start_private(&mut self, mut cmd: Command, secret: Arc<str>) -> Result<(), String> {
        self.can_start()?;
        #[cfg(target_os = "linux")]
        linux::private_session(&mut cmd);
        #[cfg(target_os = "windows")]
        let job = {
            let job = windows::Job::new().map_err(|e| format!("Cannot create server job: {e}"))?;
            windows::Job::suspend(&mut cmd);
            job
        };
        self.workers.clear();
        let (log_tx, log_rx) = mpsc::sync_channel(LOG_QUEUE);
        let (command_tx, command_rx) = mpsc::sync_channel::<String>(COMMAND_QUEUE);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Cannot launch server: {e}"))?;
        #[cfg(target_os = "windows")]
        {
            let assignment = job.attach(&child);
            self.job_assigned = assignment.is_ok();
            if let Err(error) = assignment.and_then(|_| windows::Job::resume(&child)) {
                // This is failed launch cleanup, never a foreign process kill.
                if self.job_assigned {
                    let _ = job.force_stop();
                } else {
                    let _ = child.kill();
                }
                // Retain child/job ownership if cleanup is not complete.
                self.child = Some(child);
                self.job = Some(job);
                self.stop_since = Some(Instant::now());
                return Err(format!("Cannot establish private server job: {error}"));
            }
            self.job = Some(job);
        }
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdin = child.stdin.take();
        self.child = Some(child);
        self.logs = Some(log_rx);
        self.dropped = Arc::new(AtomicUsize::new(0));
        self.stop_requested = Arc::new(AtomicBool::new(false));
        self.stop_since = None;
        self.force_sent = false;
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            self.descendants_reported = false;
        }
        self.poll_failed = false;
        let exiting = Arc::new(AtomicBool::new(false));
        let setup = (|| -> io::Result<()> {
            if let Some(out) = stdout {
                self.workers.push(spawn_reader(
                    out,
                    log_tx.clone(),
                    self.dropped.clone(),
                    secret.clone(),
                    exiting.clone(),
                )?);
            }
            if let Some(err) = stderr {
                self.workers.push(spawn_reader(
                    err,
                    log_tx.clone(),
                    self.dropped.clone(),
                    secret.clone(),
                    exiting.clone(),
                )?);
            }
            if let Some(mut input) = stdin {
                let dropped = self.dropped.clone();
                let stop_requested = self.stop_requested.clone();
                self.workers.push(
                    thread::Builder::new()
                        .name("beamforge-stdin".into())
                        .spawn(move || {
                            command_writer(
                                &mut input,
                                command_rx,
                                &stop_requested,
                                &exiting,
                                |line| {
                                    emit(&log_tx, &dropped, line);
                                },
                            );
                        })?,
                );
                self.commands = Some(command_tx);
            }
            Ok(())
        })();
        if let Err(e) = setup {
            let stop = self.request_stop();
            return Err(format!(
                "Cannot initialize server I/O: {e}; stop request: {stop:?}"
            ));
        }
        Ok(())
    }

    // 0 = normal, 1 = graceful shutdown pending, 2 = explicit force available,
    // 3 = force sent, 4 = inherited pipes still active. A rapid click is not SIGKILL.
    pub(crate) fn stop_phase(&self) -> i32 {
        if !self.is_active() && self.is_busy() {
            4
        } else if self.force_sent {
            3
        } else if let Some(since) = self.stop_since {
            if since.elapsed() >= STOP_GRACE {
                2
            } else {
                1
            }
        } else {
            0
        }
    }

    pub(crate) fn request_stop(&mut self) -> Result<(), String> {
        if !self.is_active() {
            return Err("No managed server".into());
        }
        if self.stop_since.is_none() {
            // Independent of the bounded command queue; no I/O on the UI thread.
            self.stop_requested.store(true, Ordering::Release);
            self.stop_since = Some(Instant::now());
        }
        Ok(())
    }

    pub(crate) fn force_stop(&mut self) -> Result<(), String> {
        if self.stop_phase() != 2 {
            return Err("Force stop is available only after the graceful timeout".into());
        }
        let _child = self.child.as_mut().ok_or("No managed server")?;
        #[cfg(target_os = "linux")]
        linux::kill_session_group(_child)
            .map_err(|e| format!("Cannot stop owned process group: {e}"))?;
        #[cfg(target_os = "windows")]
        {
            // Direct termination only covers launch failure before assignment.
            if self.job_assigned {
                self.job
                    .as_ref()
                    .ok_or("Missing managed server job")?
                    .force_stop()
                    .map_err(|e| format!("Cannot stop owned server job: {e}"))?;
            } else if _child.try_wait().map_err(|e| e.to_string())?.is_none() {
                _child
                    .kill()
                    .map_err(|e| format!("Cannot stop owned process: {e}"))?;
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        _child
            .kill()
            .map_err(|e| format!("Cannot stop owned process: {e}"))?;
        self.force_sent = true;
        self.commands = None;
        Ok(())
    }

    pub(crate) fn send_command(&self, command: String) -> Result<(), String> {
        if command.is_empty()
            || command.len() > MAX_COMMAND_BYTES
            || command.chars().any(|c| matches!(c, '\r' | '\n' | '\0'))
        {
            return Err("Invalid or oversized server command".into());
        }
        if self.stop_since.is_some() || !self.is_active() {
            return Err("No active managed server accepting commands".into());
        }
        self.commands
            .as_ref()
            .ok_or("Server stdin unavailable")?
            .try_send(command)
            .map_err(|e| match e {
                TrySendError::Full(_) => "Server command queue full".into(),
                TrySendError::Disconnected(_) => "Server stdin closed".into(),
            })
    }

    pub(crate) fn poll(&mut self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(child) = self.child.as_mut() {
            #[cfg(target_os = "linux")]
            let result = linux::poll_child(child, &mut self.descendants_reported, &mut lines);
            #[cfg(target_os = "windows")]
            let result = match &self.job {
                Some(job) => job.poll_child(child, &mut self.descendants_reported, &mut lines),
                None => Err(io::Error::other("Missing managed server job")),
            };
            #[cfg(not(any(target_os = "linux", target_os = "windows")))]
            let result = child.try_wait();
            match result {
                Ok(Some(status)) => {
                    lines.push(format!("--- Managed server exited: {status} ---"));
                    self.child = None; // try_wait reaped it
                    #[cfg(target_os = "windows")]
                    {
                        self.job = None;
                        self.job_assigned = false;
                    }
                    self.commands = None;
                    self.stop_since = None;
                    self.force_sent = false;
                    self.poll_failed = false;
                }
                Ok(None) => self.poll_failed = false,
                Err(e) if !self.poll_failed => {
                    self.poll_failed = true;
                    lines.push(format!(
                        "--- Cannot inspect server; retaining ownership: {e} ---"
                    ));
                }
                Err(_) => (),
            }
        }
        if let Some(rx) = &self.logs {
            for _ in 0..POLL_BUDGET {
                match rx.try_recv() {
                    Ok(line) => lines.push(line),
                    Err(_) => break,
                }
            }
        }
        if !self.is_busy() {
            self.session = None;
        }
        let dropped = self.dropped.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            lines.push(format!(
                "--- {dropped} log messages dropped (queue full) ---"
            ));
        }
        lines
    }

    // An unexpected event-loop exit must not silently escalate to SIGKILL.
    // Bound the wait; never wait() or join() on a potentially stuck process.
    pub(crate) fn shutdown(&mut self) -> Result<(), String> {
        if self.is_active() {
            self.request_stop()?;
        }
        let deadline = Instant::now() + STOP_GRACE + Duration::from_secs(2);
        loop {
            let _ = self.poll();
            if self.can_start().is_ok() {
                self.commands = None;
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("Shutdown incomplete; no automatic force stop. Check the server and inherited pipes manually".into());
            }
            thread::sleep(WORKER_POLL);
        }
    }
}

// A stop request has priority over queued user commands. A write already in
// progress may block in the worker; the UI remains able to request force stop.
fn command_writer(
    input: &mut impl Write,
    commands: Receiver<String>,
    stop: &AtomicBool,
    exiting: &AtomicBool,
    mut report: impl FnMut(String),
) {
    let mut lua = false;
    loop {
        let requested = stop.load(Ordering::Acquire);
        let next = if requested {
            None
        } else {
            match commands.recv_timeout(WORKER_POLL) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) if !stop.load(Ordering::Acquire) => break,
                Err(RecvTimeoutError::Disconnected) => None,
            }
        };
        let stopping = requested || stop.load(Ordering::Acquire);
        let command = if stopping {
            if lua {
                ":exit\nexit"
            } else {
                "exit"
            }
        } else if let Some(ref command) = next {
            match command.split_whitespace().next() {
                Some("lua") => lua = true,
                Some(":exit") => lua = false,
                _ => (),
            }
            command
        } else {
            continue;
        };
        if let Err(e) = writeln!(input, "{command}").and_then(|_| input.flush()) {
            report(format!("--- Command write failed: {e} ---"));
            break;
        }
        if stopping {
            report("--- Graceful exit sent; waiting for process termination ---".into());
            // BeamMP may reject an early exit while Lua initializes. Retry once,
            // then close stdin so the console reader can complete shutdown.
            let deadline = Instant::now() + Duration::from_secs(2);
            while !exiting.load(Ordering::Acquire) {
                if Instant::now() >= deadline {
                    if writeln!(input, "exit").and_then(|_| input.flush()).is_ok() {
                        report("--- Retried graceful exit ---".into());
                    }
                    break;
                }
                if matches!(
                    commands.recv_timeout(WORKER_POLL),
                    Err(RecvTimeoutError::Disconnected)
                ) {
                    break;
                }
            }
            break;
        }
    }
}

fn emit(tx: &SyncSender<String>, dropped: &AtomicUsize, line: String) {
    if let Err(TrySendError::Full(_)) = tx.try_send(line) {
        dropped.fetch_add(1, Ordering::Relaxed);
    }
}

fn spawn_reader(
    reader: impl Read + Send + 'static,
    tx: SyncSender<String>,
    dropped: Arc<AtomicUsize>,
    secret: Arc<str>,
    exiting: Arc<AtomicBool>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("beamforge-log".into())
        .spawn(move || {
            read_lines(reader, !secret.is_empty(), |mut line| {
                if line.contains("gracefully shutting down") {
                    exiting.store(true, Ordering::Release);
                }
                if !secret.is_empty() && line.contains(secret.as_ref()) {
                    line = "[redacted server output]".into();
                }
                emit(&tx, &dropped, line);
            });
        })
}

// Bound memory even when a process emits a huge unterminated line. Keep
// draining the pipe when the UI queue is full; never block on log delivery.
fn read_lines(mut reader: impl Read, protect_truncated: bool, mut output: impl FnMut(String)) {
    let mut chunk = [0u8; 4096];
    let mut line = Vec::with_capacity(MAX_LINE_BYTES);
    let mut truncated = false;
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                for &byte in &chunk[..n] {
                    if byte == b'\n' {
                        output(display_line(&line, truncated, protect_truncated));
                        line.clear();
                        truncated = false;
                    } else if line.len() < MAX_LINE_BYTES {
                        line.push(byte);
                    } else {
                        truncated = true;
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                output(format!("--- Server log read failed: {e} ---"));
                break;
            }
        }
    }
    if !line.is_empty() || truncated {
        output(display_line(&line, truncated, protect_truncated));
    }
}

fn display_line(bytes: &[u8], truncated: bool, protect_truncated: bool) -> String {
    // If a secret is configured we cannot tell whether the retained prefix ends
    // part-way through it. Do not expose any part of an oversized line.
    if truncated && protect_truncated {
        return "[redacted oversized server output]".into();
    }
    let mut text = String::from_utf8_lossy(bytes.strip_suffix(b"\r").unwrap_or(bytes)).into_owned();
    if truncated {
        text.push_str(" [truncated]");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn huge_and_invalid_log_lines_are_bounded() {
        let mut bytes = vec![b'a'; MAX_LINE_BYTES * 10];
        bytes.extend_from_slice(b"\nnext\r\n\xff");
        let mut lines = Vec::new();
        read_lines(&bytes[..], false, |line| lines.push(line));
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].len(), MAX_LINE_BYTES + " [truncated]".len());
        assert_eq!(lines[1], "next");
        assert_eq!(lines[2], "\u{fffd}");
    }
    #[test]
    fn configured_secret_is_not_partially_shown_in_an_oversized_line() {
        let mut output = vec![b' '; MAX_LINE_BYTES - 4];
        output.extend_from_slice(b"fixture-key\nordinary\n");
        let (tx, rx) = mpsc::sync_channel(2);
        let worker = spawn_reader(
            io::Cursor::new(output),
            tx,
            Arc::new(AtomicUsize::new(0)),
            "fixture-key".into(),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        worker.join().unwrap();
        let lines: Vec<_> = rx.into_iter().collect();
        assert_eq!(lines, ["[redacted oversized server output]", "ordinary"]);
    }

    #[test]
    fn persistent_read_error_terminates_reader() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("fixture error"))
            }
        }
        let mut lines = Vec::new();
        read_lines(Broken, false, |line| lines.push(line));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("fixture error"));
    }
    #[test]
    fn queue_overflow_drops_without_blocking() {
        let (tx, rx) = mpsc::sync_channel(1);
        let dropped = AtomicUsize::new(0);
        emit(&tx, &dropped, "first".into());
        emit(&tx, &dropped, "second".into());
        assert_eq!(rx.try_recv().unwrap(), "first");
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
    }
    #[test]
    fn inactive_supervisor_refuses_commands_and_stop() {
        let mut server = Supervisor::default();
        assert!(server.send_command("test".into()).is_err());
        assert!(server.request_stop().is_err());
        assert!(server.poll().is_empty());
    }
    // Reuse the test executable as a native fixture on both platforms.
    // The normal test run does not sleep or spawn another process here.
    #[test]
    #[cfg_attr(target_os = "windows", allow(clippy::zombie_processes))]
    fn fixture_child() {
        match std::env::var("BEAMFORGE_TEST_CHILD").as_deref() {
            Ok("1") => thread::sleep(Duration::from_secs(30)),
            #[cfg(target_os = "windows")]
            Ok("descendant") => {
                let _child = fixture("1")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
            }
            Ok("graceful") => {
                use std::io::BufRead;
                for line in io::stdin().lock().lines() {
                    if line.unwrap() == "exit" {
                        std::fs::write(
                            std::env::var_os("BEAMFORGE_TEST_MARKER").unwrap(),
                            b"graceful",
                        )
                        .unwrap();
                        return;
                    }
                }
                panic!("stdin closed before exit command");
            }
            _ => (),
        }
    }

    fn fixture(mode: &str) -> Command {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "server::tests::fixture_child", "--nocapture"])
            .env("BEAMFORGE_TEST_CHILD", mode);
        cmd
    }

    fn wait_idle(server: &mut Supervisor, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            server.poll();
            if server.can_start().is_ok() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn force_cleanup(server: &mut Supervisor) {
        if server.is_active() && !server.force_sent {
            server.stop_since = Some(Instant::now() - STOP_GRACE);
            let _ = server.force_stop();
        }
        let _ = wait_idle(server, Duration::from_secs(3));
    }

    #[test]
    fn stop_command_has_priority_even_with_full_queue() {
        let (tx, rx) = mpsc::sync_channel(COMMAND_QUEUE);
        for _ in 0..COMMAND_QUEUE {
            tx.try_send("status".into()).unwrap();
        }
        let mut output = Vec::new();
        command_writer(
            &mut output,
            rx,
            &AtomicBool::new(true),
            &AtomicBool::new(true),
            |_| {},
        );
        assert_eq!(output.as_slice(), b"exit\n");
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires an isolated network and a trusted absolute BF_TEST_SERVER executable"]
    fn real_beammp_session() {
        use std::{fs, path::PathBuf};
        let server_path = PathBuf::from(std::env::var_os("BF_TEST_SERVER").unwrap());
        assert!(server_path.is_absolute());
        let tmp = tempfile::tempdir().unwrap();
        let work = tmp.path();
        let client = work.join("custom/Client");
        fs::create_dir_all(&client).unwrap();
        let wrapper = work.join("run.sh");
        fs::write(
            &wrapper,
            br#"exec "$TEST_BINARY" "$@"
"#,
        )
        .unwrap();
        let source = work.join("ServerConfig.toml");
        let original=b"[General]\nResourceFolder='custom'\nPrivate=true\nAuthKey='00000000-0000-0000-0000-000000000000'\n";
        fs::write(&source, original).unwrap();
        let mut launch = crate::launch::prepare(&wrapper, &client).unwrap();
        launch
            .command
            .env_clear()
            .env("TEST_BINARY", server_path)
            .env("HOME", work)
            .env("TMPDIR", work)
            .env("PATH", std::env::var_os("PATH").unwrap());
        let mut server = Supervisor::default();
        server.launch(launch).unwrap();
        let result = (|| -> Result<bool, String> {
            let deadline = Instant::now() + Duration::from_secs(12);
            let mut attached = false;
            let mut requested = false;
            let mut exited = false;
            let mut complete = false;
            while Instant::now() < deadline {
                for line in server.poll() {
                    if !requested && line.contains("ALL SYSTEMS STARTED") {
                        server.send_command("lua".into())?;
                        requested = true;
                    }
                    if line.contains("Attached to Lua") {
                        attached = true;
                        server.request_stop()?;
                    }
                    complete |= line.contains("Shutdown.");
                    exited |= line.contains("exit status: 0");
                }
                if !server.is_busy() {
                    break;
                }
                thread::sleep(WORKER_POLL);
            }
            Ok(attached && complete && exited && !server.is_busy())
        })();
        force_cleanup(&mut server);
        assert!(result.unwrap());
        assert!(client.join("mods.json").exists());
        assert_eq!(fs::read(source).unwrap(), original);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lua_stop_detaches_retries_and_redacts_output() {
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            r#"read a; echo fixture-secret; read b; read c; read d; echo "$a/$b/$c/$d""#,
        ]);
        let mut server = Supervisor::default();
        server.start_private(cmd, "fixture-secret".into()).unwrap();
        server.send_command("lua".into()).unwrap();
        let mut lines = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            lines.extend(server.poll());
            if !lines.is_empty() && server.is_active() {
                server.request_stop().unwrap();
            }
            if !server.is_busy() {
                break;
            }
            thread::sleep(WORKER_POLL);
        }
        force_cleanup(&mut server);
        lines.extend(server.poll());
        assert!(lines.iter().any(|line| line == "lua/:exit/exit/exit"));
        assert!(!lines.join("").contains("fixture-secret"));
    }

    #[test]
    fn graceful_exit_writes_marker_and_disallows_early_force() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("saved");
        let mut cmd = fixture("graceful");
        cmd.env("BEAMFORGE_TEST_MARKER", &marker);
        let mut server = Supervisor::default();
        server.start(cmd).unwrap();
        let result = (|| -> Result<bool, String> {
            server.request_stop()?;
            let early_force_refused = server.force_stop().is_err();
            let command_refused = server.send_command("status".into()).is_err();
            Ok(early_force_refused
                && command_refused
                && wait_idle(&mut server, Duration::from_secs(5))
                && std::fs::read(&marker).is_ok_and(|bytes| bytes.as_slice() == b"graceful"))
        })();
        force_cleanup(&mut server);
        assert!(result.unwrap());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn leader_exit_with_inherited_pipes_blocks_restart_until_group_stops() {
        check_remaining_group("sleep 30 & exit 0");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_job_retains_descendants_without_inherited_pipes() {
        let mut server = Supervisor::default();
        server.start(fixture("descendant")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !server.descendants_reported && Instant::now() < deadline {
            server.poll();
            thread::sleep(Duration::from_millis(20));
        }
        let retained = server.descendants_reported && server.can_start().is_err();
        force_cleanup(&mut server);
        assert!(retained && wait_idle(&mut server, Duration::from_secs(5)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn leader_exit_without_inherited_pipes_still_blocks_restart() {
        check_remaining_group("sleep 30 </dev/null >/dev/null 2>&1 & exit 0");
    }

    #[cfg(target_os = "linux")]
    fn check_remaining_group(script: &str) {
        let mut cmd = Command::new("bash");
        cmd.args(["-c", script]);
        let mut server = Supervisor::default();
        server.start(cmd).unwrap();
        let result = (|| -> Result<bool, String> {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !server.descendants_reported && Instant::now() < deadline {
                server.poll();
                thread::sleep(Duration::from_millis(20));
            }
            let retained = server.descendants_reported && server.can_start().is_err();
            server.request_stop()?;
            server.stop_since = Some(Instant::now() - STOP_GRACE);
            server.force_stop()?;
            Ok(retained && wait_idle(&mut server, Duration::from_secs(5)))
        })();
        force_cleanup(&mut server);
        assert!(result.unwrap());
    }

    #[test]
    fn stop_only_owned_process() {
        let mut server = Supervisor::default();
        let mut foreign = fixture("1")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let result = (|| {
            server.start(fixture("1"))?;
            let second_start_refused = server.can_start().is_err();
            server.request_stop()?;
            server.stop_since = Some(Instant::now() - STOP_GRACE);
            server.poll();
            let not_automatically_forced = server.is_active() && server.stop_phase() == 2;
            server.force_stop()?;
            server.shutdown()?;
            Ok::<_, String>(
                second_start_refused
                    && not_automatically_forced
                    && foreign.try_wait().map_err(|e| e.to_string())?.is_none(),
            )
        })();
        let _ = foreign.kill();
        let _ = foreign.wait();
        force_cleanup(&mut server);
        assert!(result.unwrap());
        assert!(!server.is_active());
    }
}
