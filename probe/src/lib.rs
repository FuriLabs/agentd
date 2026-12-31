//! Shared discovery contract. Each inventory returns one byte per name, sandbox first.
//! Zero means missing; positive root indices start at one. Errors fill the inventory.

/// Sandbox directories in search order.
pub const SANDBOX_SEARCH_ROOTS: [&str; 2] = ["/usr/local/bin", "/usr/bin"];
/// A root could not be inspected due to permissions.
pub const ACCESS_DENIED: u8 = 254;
/// The inventory could not be searched reliably.
pub const UNAVAILABLE: u8 = 255;

/// Maximum number of programs per request.
pub const MAX_PROGRAMS: usize = 8;
/// Maximum number of ordered workspace roots.
pub const MAX_WORKSPACE_ROOTS: usize = 8;
/// Maximum program name length in bytes.
pub const MAX_PROGRAM_NAME_BYTES: usize = 64;
const MAX_ROOT_BYTES: usize = 160;

fn is_bounded_and_unique<T: PartialEq>(items: &[T], maximum: usize) -> bool {
    items.len() <= maximum
        && items
            .iter()
            .enumerate()
            .all(|(i, item)| !items[..i].contains(item))
}

/// Check raw workspace-relative roots before path normalization.
pub fn are_valid_workspace_roots(roots: &[String]) -> bool {
    is_bounded_and_unique(roots, MAX_WORKSPACE_ROOTS)
        && roots.iter().all(|root| {
            root.len() <= MAX_ROOT_BYTES
                && !root.contains(char::is_control)
                && root.split('/').all(|part| !matches!(part, "" | "." | ".."))
        })
}

/// Accept a nonempty batch of distinct ASCII basenames.
pub fn are_valid_program_names<T: AsRef<str> + PartialEq>(names: &[T]) -> bool {
    !names.is_empty()
        && is_bounded_and_unique(names, MAX_PROGRAMS)
        && names.iter().all(|name| {
            let name = name.as_ref();
            (1..=MAX_PROGRAM_NAME_BYTES).contains(&name.len())
                && name.bytes().enumerate().all(|(i, b)| {
                    b.is_ascii_alphanumeric() || b == b'_' || (i > 0 && b".+-".contains(&b))
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_raw_components_and_unique_names() {
        assert!(are_valid_workspace_roots(&[
            ".hidden/bin".into(),
            "界".repeat(53)
        ]));
        for root in ["", ".", "/bin", "bin/", "a//b", "a/../b", "a/.", "x\n"] {
            assert!(!are_valid_workspace_roots(&[root.into()]));
        }
        assert!(!are_valid_workspace_roots(&["界".repeat(54)]));
        assert!(are_valid_program_names(&["a+.-".into(), "_".repeat(64)]));
        for name in ["", "-x", ".x", "a/b", "é", "x y"] {
            assert!(!are_valid_program_names(&[name]));
        }
        assert!(!are_valid_program_names(&["x", "x"]));
        assert!(!are_valid_program_names::<&str>(&[]));
    }
}
