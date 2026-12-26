//! Deterministic smoke for the same harness used by libFuzzer.
#![cfg(all(target_os = "linux", feature = "security-harness"))]

use beamforge::security_harness::{exercise, seeds, MAX_INPUT, MODES};

#[test]
fn valid_and_invalid_controls() {
    for (mode, seed) in seeds().iter().enumerate() {
        assert!(
            exercise(mode as u8, seed),
            "positive control: {}",
            MODES[mode]
        );
        // Mod metadata intentionally falls back to the filename for malformed JSON.
        if mode != 2 {
            assert!(
                !exercise(mode as u8, b"\xff\x00not a valid input"),
                "negative control: {}",
                MODES[mode]
            );
        }
    }
    assert!(!exercise(6, br#"["../outside.zip"]"#));
    assert!(!exercise(5, b"[]"));
    assert!(!exercise(8, b"{}"));
    assert!(!exercise(8, br#"{"fixture.zip":"elsewhere"}"#));
    assert!(!exercise(
        7,
        b"[General]\nAuthKey = \"BF_SYNTHETIC_NOT_A_SECRET\"\nPort = \"invalid\""
    ));
    assert!(!exercise(0, &vec![0; MAX_INPUT + 1]));
}

fn random(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn deterministic_mutated_inputs() {
    let mut state = 0xBEEF_16F0_9753_ACE1u64;
    for (mode, seed) in seeds().iter().enumerate() {
        let mut accepted = 0;
        let count = 128;
        for index in 0..count {
            let mut input = seed.clone();
            let pos = random(&mut state) as usize % input.len();
            let byte = random(&mut state) as u8;
            match index % 4 {
                0 => input[pos] ^= byte | 1,
                1 => input.truncate(pos),
                2 => input.insert(pos, byte),
                _ => {
                    input = (0..(pos % 64)).map(|_| random(&mut state) as u8).collect();
                }
            }
            if exercise(mode as u8, &input) {
                accepted += 1;
            }
        }
        println!(
            "{}: {count} cases; {accepted} accepted; {} rejected",
            MODES[mode],
            count - accepted
        );
    }
}

#[test]
#[ignore = "explicitly generate synthetic seeds in a new private corpus directory"]
fn generate_corpus() {
    let dir =
        std::path::PathBuf::from(std::env::var_os("BF_FUZZ_CORPUS").expect("set corpus path"));
    // Never overwrite a previous corpus, even if the caller supplies its path.
    std::fs::create_dir(&dir).expect("new corpus directory");
    for (mode, seed) in seeds().into_iter().enumerate() {
        let mut input = vec![mode as u8];
        input.extend(seed);
        use std::io::Write;
        let path = dir.join(MODES[mode]);
        std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path)
            .unwrap()
            .write_all(&input)
            .unwrap();
    }
}
