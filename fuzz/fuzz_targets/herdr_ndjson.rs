//! herdr NDJSON line parser: arbitrary bytes must never panic.
#![no_main]

libfuzzer_sys::fuzz_target!(|line: &[u8]| {
    let _ = kelpie_herdr::wire::parse_line(line);
});
