#![no_main]

use libfuzzer_sys::fuzz_target;
use locksmith::{FormatOptions, Lockfile};

fuzz_target!(|input: &str| {
    let Ok(lock) = Lockfile::parse(input) else {
        return;
    };
    if lock.validate(Default::default()).is_err() {
        return;
    }
    let options = FormatOptions {
        canonical: true,
        ..Default::default()
    };
    let yaml = lock.to_yaml(options).unwrap();
    let roundtrip = Lockfile::parse(&yaml).unwrap();
    assert_eq!(roundtrip.environment(), lock.environment());
    assert_eq!(roundtrip.project(), lock.project());
    assert_eq!(roundtrip.to_yaml(options).unwrap(), yaml);
});
