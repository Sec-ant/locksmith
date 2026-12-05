#![no_main]

mod canonical_roundtrip;

use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &str| {
    if let Ok(lock) = canonical_roundtrip::validated(input) {
        canonical_roundtrip::assert_canonical_roundtrip(&lock, "fuzz input").unwrap();
    }
});
