//! Small shared helpers.

use std::io;

/// Returns a random 128-bit value for identifiers.
pub(crate) fn random_u128() -> io::Result<u128> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)?;
    Ok(u128::from_ne_bytes(bytes))
}
