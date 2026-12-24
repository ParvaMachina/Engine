//! Reads a replay container; see the harness for the input format.

#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    parva_fuzz::save::run_replay(data);
});
