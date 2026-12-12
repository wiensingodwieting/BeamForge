//! Exercise the real BeamForge binary without GUI, network or user data.
#![cfg(target_os = "linux")]
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output},
};

fn run(mode: &str, path: &Path) -> Output {
    // This cap is on the test process, not on GUI/archive parsing in production.
    // Positional args prevent shell interpolation of fixture paths.
    Command::new("bash")
        .args([
            "-c",
            "ulimit -v 1048576 || exit 125; exec timeout --kill-after=3s 60s \"$@\"",
            "archive-test",
        ])
        .arg(env!("CARGO_BIN_EXE_beamforge"))
        .arg(mode)
        .arg(path)
        .current_dir(path.parent().unwrap())
        .output()
        .unwrap()
}

fn make(path: &Path, entries: usize) {
    let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for i in 0..entries {
        writer
            .start_file(format!("vehicles/test/resource-{i:05}.txt"), options)
            .unwrap();
        writer.write_all(b"fixture payload").unwrap();
    }
    drop(writer.finish().unwrap());
}

fn peak(output: &Output) -> u64 {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    println!("exit={:?}\n{stdout}{stderr}", output.status.code());
    stderr
        .lines()
        .find_map(|line| {
            line.strip_prefix("VmHWM:")?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .expect("missing peak RSS measurement")
}

#[test]
fn real_binary_measures_archive_inspection_and_rejects_corrupt_payload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("collection sample.zip");
    make(&path, 20_000);
    let before = fs::metadata(&path).unwrap().len();
    let started = std::time::Instant::now();
    let result = run("--check-archive", &path);
    println!("20k entry inspection elapsed: {:?}", started.elapsed());
    assert!(result.status.success(), "{:?}", result);
    assert!(String::from_utf8_lossy(&result.stdout).contains("20000 entries"));
    assert!(peak(&result) < 512 * 1024);
    assert_eq!(fs::metadata(&path).unwrap().len(), before);

    let path = dir.path().join("small.zip");
    make(&path, 1);
    let result = run("--verify-archive", &path);
    assert!(result.status.success(), "{:?}", result);
    assert!(peak(&result) < 512 * 1024);
    let mut bytes = fs::read(&path).unwrap();
    let pos = bytes
        .windows(15)
        .position(|b| b == b"fixture payload")
        .unwrap();
    bytes[pos] ^= 1;
    fs::write(&path, &bytes).unwrap();
    let result = run("--check-archive", &path);
    assert!(result.status.success(), "{:?}", result);
    let result = run("--verify-archive", &path);
    assert_eq!(result.status.code(), Some(1));
    assert!(peak(&result) < 512 * 1024);
    assert!(String::from_utf8_lossy(&result.stderr).contains("checksum"));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    // No config/profiles/preview outputs from diagnostic modes.
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn real_binary_rejects_archive_with_over_budget_actual_record_count() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large-record-count.zip");
    make(&path, 100_001);
    let before = fs::metadata(&path).unwrap().len();
    let started = std::time::Instant::now();
    let result = run("--check-archive", &path);
    println!("100001 record rejection elapsed: {:?}", started.elapsed());
    assert_eq!(result.status.code(), Some(1));
    assert!(peak(&result) < 512 * 1024);
    assert!(String::from_utf8_lossy(&result.stderr).contains("central directory exceeds budget"));
    assert_eq!(fs::metadata(&path).unwrap().len(), before);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
