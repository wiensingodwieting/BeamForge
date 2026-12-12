#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &[u8]| {
    if let Some((&mode, data)) = input.split_first() {
        let _ = beamforge::security_harness::exercise(mode, data);
    }
});
