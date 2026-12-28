use super::*;
use crate::adapters::execution::WorkspaceAccess;
use crate::tests::workspace::TestWorkspace;
use std::cell::Cell;
use std::fs;
use std::os::unix::{fs::symlink, net::UnixListener};

fn workspace(root: &TestWorkspace) -> Workspace {
    Workspace::new(
        File::open(&root.0).unwrap().into(),
        WorkspaceAccess::ReadOnly,
    )
    .unwrap()
}

#[test]
fn an_expired_search_does_not_report_an_empty_directory_as_complete() {
    let root = TestWorkspace::new();
    let mut budget = SearchBudget::new(&|| false);
    budget.deadline = Instant::now();
    assert_eq!(
        workspace(&root)
            .walk_files(".", &mut budget, |_, _| panic!())
            .unwrap(),
        Some(SearchStopReason::Timeout)
    );
}

#[test]
fn depth_limit_skips_only_the_deeper_subtree() {
    let root = TestWorkspace::new();
    let deep = root.0.join("sub/".repeat(MAX_DEPTH + 1));
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("too-deep"), "").unwrap();
    fs::write(root.0.join("visible"), "").unwrap();
    let mut paths = Vec::new();
    let result = workspace(&root)
        .walk_files(".", &mut SearchBudget::new(&|| false), |entry, _| {
            paths.push(entry.path.to_owned());
            Ok(())
        })
        .unwrap();
    assert_eq!(result, Some(SearchStopReason::Depth));
    assert_eq!(paths, ["visible"]);
}

#[test]
fn oversized_start_directory_returns_no_arbitrary_prefix() {
    let root = TestWorkspace::new();
    for name in ["z", "x", "b", "a"] {
        fs::write(root.0.join(name), "").unwrap();
    }
    let mut budget = SearchBudget::new(&|| false);
    budget.remaining_entries = 3;
    let result = workspace(&root)
        .walk_files(".", &mut budget, |_, _| panic!("partial batch visited"))
        .unwrap();
    assert_eq!(result, Some(SearchStopReason::Entries));
    budget.remaining_entries = 4;
    let mut paths = Vec::new();
    let result = workspace(&root)
        .walk_files(".", &mut budget, |entry, _| {
            paths.push(entry.path.to_owned());
            Ok(())
        })
        .unwrap();
    assert_eq!(result, None);
    assert_eq!(paths, ["a", "b", "x", "z"]);
}

#[test]
fn only_visible_single_link_regular_files_are_visited() {
    let root = TestWorkspace::new();
    let outside = TestWorkspace::new();
    fs::write(outside.0.join("secret"), "private").unwrap();
    symlink(&outside.0, root.0.join("escape")).unwrap();
    symlink(".", root.0.join("cycle")).unwrap();
    fs::hard_link(outside.0.join("secret"), root.0.join("alias")).unwrap();
    let _socket = UnixListener::bind(root.0.join("socket")).unwrap();
    rustix::fs::mkfifoat(File::open(&root.0).unwrap(), "pipe", Mode::RWXU).unwrap();
    fs::create_dir(root.0.join(".hidden")).unwrap();
    fs::write(root.0.join(".hidden/secret"), "").unwrap();
    fs::create_dir(root.0.join("dir")).unwrap();
    fs::write(root.0.join("dir/file"), "").unwrap();
    let mut paths = Vec::new();
    let result = workspace(&root)
        .walk_files(".", &mut SearchBudget::new(&|| false), |entry, _| {
            paths.push(entry.path.to_owned());
            Ok(())
        })
        .unwrap();
    assert_eq!(result, None);
    assert_eq!(paths, ["dir/file"]);
}

#[test]
fn replacement_directory_cannot_redirect_a_walk() {
    let root = TestWorkspace::new();
    let dir = root.0.join("dir");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("a"), "").unwrap();
    fs::write(dir.join("b"), "original").unwrap();
    let mut contents = String::new();
    workspace(&root)
        .walk_files("dir", &mut SearchBudget::new(&|| false), |entry, _| {
            if entry.relative_path == "a" {
                fs::rename(&dir, root.0.join("moved")).unwrap();
                fs::create_dir(&dir).unwrap();
                fs::write(dir.join("b"), "replacement").unwrap();
            } else {
                use std::io::Read;
                entry
                    .reader()
                    .unwrap()
                    .read_to_string(&mut contents)
                    .unwrap();
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(contents, "original");
}

#[test]
fn vanished_entries_and_non_utf8_names_mark_partial_coverage() {
    use std::os::unix::ffi::OsStrExt;
    let root = TestWorkspace::new();
    for name in ["a", "b", "c"] {
        fs::write(root.0.join(name), "").unwrap();
    }
    fs::write(root.0.join(std::ffi::OsStr::from_bytes(b"\xff")), "").unwrap();
    let result = workspace(&root)
        .walk_files(".", &mut SearchBudget::new(&|| false), |entry, _| {
            assert_eq!(entry.path, "a");
            fs::remove_file(root.0.join("b")).unwrap();
            fs::remove_file(root.0.join("c")).unwrap();
            symlink("a", root.0.join("c")).unwrap();
            Ok(())
        })
        .unwrap();
    assert_eq!(result, Some(SearchStopReason::Skipped));
}

#[test]
fn search_errors_hide_the_operating_system_message() {
    let root = TestWorkspace::new();
    let error = workspace(&root)
        .walk_files("sentinel", &mut SearchBudget::new(&|| false), |_, _| Ok(()))
        .unwrap_err();
    assert_eq!(error.to_string(), "cannot open search directory");
}

#[test]
fn cancellation_stops_before_the_next_entry() {
    let root = TestWorkspace::new();
    for name in ["a", "b"] {
        fs::write(root.0.join(name), "").unwrap();
    }
    let cancel = Cell::new(false);
    let result =
        workspace(&root).walk_files(".", &mut SearchBudget::new(&|| cancel.get()), |_, _| {
            assert!(!cancel.replace(true));
            Ok(())
        });
    assert!(matches!(result, Err(WorkspaceError::Cancelled)));
}
