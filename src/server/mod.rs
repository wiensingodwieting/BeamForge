//! Own exactly one child. UI polling never reads or writes process pipes.
use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc::{self, Receiver, SyncSender, TrySendError},
    Arc,
};
use std::thread::{self, JoinHandle};

const LOG_QUEUE: usize = 256;
const MAX_LINE_BYTES: usize = 4096;
const MAX_COMMAND_BYTES: usize = 4096;
const COMMAND_QUEUE: usize = 16;
const POLL_BUDGET: usize = 64;

#[derive(Default)]
pub(crate) struct Supervisor {
    child: Option<Child>,
    commands: Option<SyncSender<String>>,
    logs: Option<Receiver<String>>,
    dropped: Arc<AtomicUsize>,
    workers: Vec<JoinHandle<()>>,
    stopping: bool,
    poll_failed: bool,
}

impl Supervisor {
    pub(crate) fn is_active(&self) -> bool {
        self.child.is_some()
    }

    pub(crate) fn can_start(&self) -> Result<(), String> {
        if self.is_active() || self.workers.iter().any(|worker| !worker.is_finished()) {
            return Err("Previous server or pipe workers still active; stop the server and close any inherited pipes first".into());
        }
        Ok(())
    }

    pub(crate) fn start(&mut self, mut cmd: Command) -> Result<(), String> {
        self.can_start()?;
        self.workers.clear();
        let (log_tx, log_rx) = mpsc::sync_channel(LOG_QUEUE);
        let (command_tx, command_rx) = mpsc::sync_channel::<String>(COMMAND_QUEUE);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Cannot launch server: {e}"))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let stdin = child.stdin.take();
        self.child = Some(child);
        self.logs = Some(log_rx);
        self.dropped = Arc::new(AtomicUsize::new(0));
        self.stopping = false;
        self.poll_failed = false;
        let setup = (|| -> io::Result<()> {
            if let Some(out) = stdout {
                self.workers
                    .push(spawn_reader(out, log_tx.clone(), self.dropped.clone())?);
            }
            if let Some(err) = stderr {
                self.workers
                    .push(spawn_reader(err, log_tx.clone(), self.dropped.clone())?);
            }
            if let Some(mut input) = stdin {
                let dropped = self.dropped.clone();
                self.workers.push(
                    thread::Builder::new()
                        .name("beamforge-stdin".into())
                        .spawn(move || {
                            while let Ok(command) = command_rx.recv() {
                                if let Err(e) =
                                    writeln!(input, "{command}").and_then(|_| input.flush())
                                {
                                    emit(
                                        &log_tx,
                                        &dropped,
                                        format!("--- Command write failed: {e} ---"),
                                    );
                                    break;
                                }
                            }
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

    pub(crate) fn request_stop(&mut self) -> Result<(), String> {
        let child = self.child.as_mut().ok_or("No managed server")?;
        if self.stopping {
            return Ok(());
        }
        // Keep ownership if termination fails. Never use a process name or a PID lookup.
        match child.kill() {
            Ok(()) => (),
            Err(e) => match child.try_wait() {
                Ok(Some(_)) => (),
                _ => return Err(format!("Cannot stop owned server: {e}")),
            },
        }
        self.stopping = true;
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
        if self.stopping || !self.is_active() {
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
            match child.try_wait() {
                Ok(Some(status)) => {
                    lines.push(format!("--- Managed server exited: {status} ---"));
                    self.child = None; // try_wait reaped it
                    self.commands = None;
                    self.stopping = false;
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
        let dropped = self.dropped.swap(0, Ordering::Relaxed);
        if dropped > 0 {
            lines.push(format!(
                "--- {dropped} log messages dropped (queue full) ---"
            ));
        }
        lines
    }

    // Called after the UI event loop exits. Only waits after termination was
    // requested successfully; failures remain visible to the caller.
    pub(crate) fn shutdown(&mut self) -> Result<(), String> {
        if self.is_active() {
            self.request_stop()?;
            if let Some(child) = self.child.as_mut() {
                child
                    .wait()
                    .map_err(|e| format!("Cannot reap server: {e}"))?;
            }
            self.child = None;
        }
        self.commands = None;
        Ok(())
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
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("beamforge-log".into())
        .spawn(move || {
            read_lines(reader, |line| emit(&tx, &dropped, line));
        })
}

// Bound memory even when a process emits a huge unterminated line. Keep
// draining the pipe when the UI queue is full; never block on log delivery.
fn read_lines(mut reader: impl Read, mut output: impl FnMut(String)) {
    let mut chunk = [0u8; 4096];
    let mut line = Vec::with_capacity(MAX_LINE_BYTES);
    let mut truncated = false;
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                for &byte in &chunk[..n] {
                    if byte == b'\n' {
                        output(display_line(&line, truncated));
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
        output(display_line(&line, truncated));
    }
}

fn display_line(bytes: &[u8], truncated: bool) -> String {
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
        read_lines(&bytes[..], |line| lines.push(line));
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].len(), MAX_LINE_BYTES + " [truncated]".len());
        assert_eq!(lines[1], "next");
        assert_eq!(lines[2], "\u{fffd}");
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
        read_lines(Broken, |line| lines.push(line));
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
    fn fixture_child() {
        if std::env::var_os("BEAMFORGE_TEST_CHILD").is_some_and(|v| v == "1") {
            thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    #[test]
    fn stop_only_owned_process() {
        fn fixture() -> Command {
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "server::tests::fixture_child", "--nocapture"])
                .env("BEAMFORGE_TEST_CHILD", "1");
            cmd
        }
        let mut server = Supervisor::default();
        let mut foreign = fixture()
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let result = (|| {
            server.start(fixture())?;
            let second_start_refused = server.can_start().is_err();
            server.request_stop()?;
            server.shutdown()?;
            Ok::<_, String>(
                second_start_refused && foreign.try_wait().map_err(|e| e.to_string())?.is_none(),
            )
        })();
        let _ = foreign.kill();
        let _ = foreign.wait();
        let _ = server.shutdown();
        assert!(result.unwrap());
        assert!(!server.is_active());
    }
}
