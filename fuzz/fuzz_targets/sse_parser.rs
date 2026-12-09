//! SSE parser: never panics, and the result does not depend on how the input is chunked.
#![no_main]

use kelpie_core::sse::SseParser;

libfuzzer_sys::fuzz_target!(|input: (Vec<u8>, Vec<u8>)| {
    let (data, cuts) = input;
    let whole = SseParser::new(4096).feed(&data);

    let mut parser = SseParser::new(4096);
    let mut chunked = Ok(Vec::new());
    let mut rest = &data[..];
    for &cut in cuts.iter().chain(std::iter::once(&u8::MAX)) {
        let n = (usize::from(cut) % 17).min(rest.len());
        let (chunk, tail) = if cut == u8::MAX {
            (rest, &[][..])
        } else {
            rest.split_at(n)
        };
        rest = tail;
        match (&mut chunked, parser.feed(chunk)) {
            (Ok(events), Ok(more)) => events.extend(more),
            (acc @ Ok(_), Err(e)) => *acc = Err(e),
            (Err(_), _) => break,
        }
        if rest.is_empty() {
            break;
        }
    }
    // Limits can trip at different points when chunked, so only compare successful parses.
    if let (Ok(a), Ok(b)) = (&whole, &chunked) {
        assert_eq!(a, b);
    }
});
