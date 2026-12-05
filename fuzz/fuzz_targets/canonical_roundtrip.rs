use locksmith::{FormatOptions, Lockfile, LockfileError};
use std::fmt::Display;

pub(super) fn validated(input: &str) -> Result<Lockfile, LockfileError> {
    let lock = Lockfile::parse(input)?;
    lock.validate(Default::default())?;
    Ok(lock)
}

pub(super) fn assert_canonical_roundtrip(
    lock: &Lockfile,
    case: impl Display,
) -> Result<(), LockfileError> {
    let options = FormatOptions {
        canonical: true,
        ..Default::default()
    };
    let yaml = lock.to_yaml(options)?;
    let roundtrip = Lockfile::parse(&yaml)?;
    assert_eq!(roundtrip.environment(), lock.environment(), "{case}");
    assert_eq!(roundtrip.project(), lock.project(), "{case}");
    assert_eq!(roundtrip.to_yaml(options)?, yaml, "{case}");
    Ok(())
}
