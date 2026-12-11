mod common;

use common::Sandbox;
use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn sandbox_is_unique_and_cleans_up() {
    let first = Sandbox::new().unwrap();
    let second = Sandbox::new().unwrap();
    assert_ne!(first.root(), second.root());
    for path in [first.storage(), first.target(), first.profiles()] {
        assert!(path.is_dir());
    }
    let root = first.root().to_owned();
    fs::write(first.storage().join("fixture.zip"), b"fixture").unwrap();
    assert!(!second.storage().join("fixture.zip").exists());
    drop(first);
    assert!(!root.exists());
    assert!(second.root().is_dir());
}

#[test]
fn mock_server_process_is_owned_and_reaped() {
    let sandbox = Sandbox::new().unwrap();
    // A fixed script, no user input, no BeamMP executable or global signals.
    #[cfg(unix)]
    let mut command = {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf 'READY\\n'; exit 0"]);
        cmd
    };
    #[cfg(windows)]
    let mut command = {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/D", "/C", "echo READY"]);
        cmd
    };
    let mut child = command
        .current_dir(sandbox.root())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("mock process did not finish: {result:?}");
            }
        }
    };
    let mut output = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    assert!(status.success());
    assert_eq!(output.replace("\r\n", "\n"), "READY\n");
}

#[test]
fn loopback_http_fixture_transfers_expected_bytes() {
    // No public interface, fixed payload, OS-assigned port, bounded I/O.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let timeout = Duration::from_secs(3);
    let mut client = TcpStream::connect_timeout(&address, timeout).unwrap();
    client.set_read_timeout(Some(timeout)).unwrap();
    client.set_write_timeout(Some(timeout)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut server = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(err) => panic!("loopback accept failed: {err}"),
        }
    };
    server.set_nonblocking(false).unwrap();
    server.set_read_timeout(Some(timeout)).unwrap();
    server.set_write_timeout(Some(timeout)).unwrap();
    let request = b"GET /fixture HTTP/1.0\r\n\r\n";
    client.write_all(request).unwrap();
    let mut received = vec![0; request.len()];
    server.read_exact(&mut received).unwrap();
    assert_eq!(received.as_slice(), request);
    let response = b"HTTP/1.0 200 OK\r\nContent-Length: 7\r\n\r\nfixture";
    server.write_all(response).unwrap();
    drop(server);
    let mut actual = Vec::new();
    client.read_to_end(&mut actual).unwrap();
    assert_eq!(actual.as_slice(), response);
}
