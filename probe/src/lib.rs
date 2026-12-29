//! Input limits shared by the daemon and its sandbox probe.

pub const SANDBOX_SEARCH_ROOTS: [&str; 2] = ["/usr/local/bin", "/usr/bin"];
// One byte per name in request order, sandbox first. Zero means miss.
pub const ACCESS_DENIED: u8 = 254;
pub const UNAVAILABLE: u8 = 255;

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
            assert!(!are_valid_program_names(&[name.into()]));
        }
        assert!(!are_valid_program_names(&["x".into(), "x".into()]));
        assert!(!are_valid_program_names(&[]));
    }
}

pub const MAX_PROGRAMS: usize = 8;
/// Maximum number of ordered workspace roots.
pub const MAX_WORKSPACE_ROOTS: usize = 8;
pub const MAX_PROGRAM_NAME_BYTES: usize = 64;

fn is_bounded_and_unique(items: &[String], maximum: usize) -> bool {
    items.len() <= maximum
        && items
            .iter()
            .enumerate()
            .all(|(i, item)| !items[..i].contains(item))
}

pub fn are_valid_workspace_roots(roots: &[String]) -> bool {
    is_bounded_and_unique(roots, MAX_WORKSPACE_ROOTS)
        && roots.iter().all(|root| {
            root.len() <= 160
                && !root.contains(char::is_control)
                && root.split('/').all(|part| !matches!(part, "" | "." | ".."))
        })
}

pub fn are_valid_program_names(names: &[String]) -> bool {
    !names.is_empty()
        && is_bounded_and_unique(names, MAX_PROGRAMS)
        && names.iter().all(|name| {
            (1..=MAX_PROGRAM_NAME_BYTES).contains(&name.len())
                && name.bytes().enumerate().all(|(i, b)| {
                    b.is_ascii_alphanumeric() || b == b'_' || (i > 0 && b".+-".contains(&b))
                })
        })
}
