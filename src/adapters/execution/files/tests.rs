use super::search::ValidatedSearch;
use std::fs::{self, File};

use super::Workspace;
use crate::adapters::execution::WorkspaceAccess;
use crate::core::conversation::{ToolCallId, ToolOutcome, ToolRequest};
use crate::engine::ports::tools::ToolExecutor;
use crate::tests::workspace::TestWorkspace;
use serde_json::{Value, json};

fn grant(root: &TestWorkspace, access: WorkspaceAccess) -> Workspace {
    Workspace::new(File::open(&root.0).unwrap().into(), access).unwrap()
}

#[test]
fn sync_failure_stays_uncertain_without_disclosing_the_source() {
    let error = super::WorkspaceError::Published(std::io::Error::other("private diagnostic"));
    let execution = crate::engine::ports::tools::ToolExecution::from(error);
    let ToolOutcome::Uncertain(message) = execution.outcome else {
        panic!("a published write must not be retried as a failure");
    };
    assert!(message.contains("published"));
    assert!(!message.contains("private diagnostic"));
}

fn call(workspace: &mut Workspace, name: &str, args: Value) -> ToolOutcome {
    let Value::Object(args) = args else {
        panic!("expected object")
    };
    workspace
        .execute(
            &ToolRequest::new(ToolCallId::new(1), name.into(), args),
            &|| false,
        )
        .outcome
}

#[test]
fn grep_filters_before_reading_and_preserves_literal_matches() {
    let root = TestWorkspace::new();
    fs::create_dir(root.0.join("src")).unwrap();
    fs::write(root.0.join("src/a.txt"), vec![0; 100]).unwrap();
    fs::write(root.0.join("src/b.rs"), "no\n.* .*\r\ncafé .*").unwrap();
    let workspace = grant(&root, WorkspaceAccess::ReadOnly);
    let mut budget = super::traversal::SearchBudget::new(&|| false);
    budget.remaining_scan_bytes = 50;
    let args = crate::core::tools::SearchArguments {
        path: "src",
        pattern: ".*",
        include: Some("*.rs"),
        limit: None,
    };
    let output = workspace
        .grep(&ValidatedSearch::for_grep(&args).unwrap(), &mut budget)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&output.json).unwrap(),
        json!({
            "matches":[{"path":"src/b.rs","line":2,"preview":".* .*"},{"path":"src/b.rs","line":3,"preview":"café .*"}],
            "complete":true
        })
    );
}

#[test]
fn invalid_files_discard_hits_but_never_refund_scanned_bytes() {
    let root = TestWorkspace::new();
    fs::write(root.0.join("a"), b"hit\n\xff\n").unwrap();
    fs::write(root.0.join("b"), b"hit\n\0\n").unwrap();
    fs::write(root.0.join("c"), b"hit\n").unwrap();
    let workspace = grant(&root, WorkspaceAccess::ReadOnly);
    let args = crate::core::tools::SearchArguments {
        path: ".",
        pattern: "hit",
        include: None,
        limit: None,
    };
    let mut budget = super::traversal::SearchBudget::new(&|| false);
    budget.remaining_scan_bytes = 12;
    let output = workspace
        .grep(&ValidatedSearch::for_grep(&args).unwrap(), &mut budget)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&output.json).unwrap(),
        json!({"matches":[],"complete":false,"reason":"scan_bytes"})
    );
    assert_eq!(budget.remaining_scan_bytes, 0);
    let output = workspace
        .grep(
            &ValidatedSearch::for_grep(&args).unwrap(),
            &mut super::traversal::SearchBudget::new(&|| false),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&output.json).unwrap(),
        json!({"matches":[{"path":"c","line":1,"preview":"hit"}],"complete":false,"reason":"skipped"})
    );
}

#[test]
fn glob_matches_relative_to_the_start_and_returns_readable_workspace_paths() {
    let root = TestWorkspace::new();
    fs::create_dir_all(root.0.join("src/sub.rs")).unwrap();
    for name in [
        "src/é.rs",
        "src/sub.rs/a.rs",
        "src/.hidden.rs",
        "src/file.txt",
    ] {
        fs::write(root.0.join(name), "").unwrap();
    }
    let workspace = grant(&root, WorkspaceAccess::ReadOnly);
    for (pattern, paths) in [
        ("*.rs", json!(["src/é.rs"])),
        ("**/*.rs", json!(["src/sub.rs/a.rs", "src/é.rs"])),
        ("missing", json!([])),
    ] {
        let output = workspace
            .glob(
                &glob_search("src", pattern, &30.into()),
                &mut super::traversal::SearchBudget::new(&|| false),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&output.json).unwrap(),
            json!({"paths":paths,"complete":true})
        );
    }
    assert!(
        workspace
            .glob(
                &glob_search("src", "[unclosed", &30.into()),
                &mut super::traversal::SearchBudget::new(&|| false)
            )
            .is_err()
    );
}

#[test]
fn glob_can_find_a_file_beyond_the_list_limit() {
    let root = TestWorkspace::new();
    for i in 0..110 {
        fs::write(root.0.join(format!("item-{i:03}")), "").unwrap();
    }
    let workspace = grant(&root, WorkspaceAccess::ReadOnly);
    let output = workspace
        .glob(
            &glob_search(".", "item-109", &30.into()),
            &mut super::traversal::SearchBudget::new(&|| false),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&output.json).unwrap(),
        json!({"paths":["item-109"],"complete":true})
    );
}

#[test]
fn glob_stops_without_exposing_an_unsorted_directory_prefix() {
    let root = TestWorkspace::new();
    for name in ["z", "b", "a", "c"] {
        fs::write(root.0.join(name), "").unwrap();
    }
    let workspace = grant(&root, WorkspaceAccess::ReadOnly);
    let mut budget = super::traversal::SearchBudget::new(&|| false);
    budget.remaining_entries = 3;
    let output = workspace
        .glob(&glob_search(".", "*", &1.into()), &mut budget)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&output.json).unwrap(),
        json!({"paths":[],"complete":false,"reason":"entries"})
    );
    let output = workspace
        .glob(
            &glob_search(".", "*", &1.into()),
            &mut super::traversal::SearchBudget::new(&|| false),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&output.json).unwrap(),
        json!({"paths":["a"],"complete":false,"reason":"limit"})
    );
}

#[test]
fn read_rejects_binary_content_on_the_requested_page() {
    let root = TestWorkspace::new();
    let mut workspace = grant(&root, WorkspaceAccess::ReadOnly);
    for contents in [b"a\0b", b"a\xffb"] {
        fs::write(root.0.join("notes"), contents).unwrap();
        assert!(matches!(
            call(&mut workspace, "read", json!({"path":"notes"})),
            ToolOutcome::Failed(_)
        ));
    }
}

#[test]
fn replacing_the_workspace_path_does_not_redirect_reads() {
    let root = TestWorkspace::new();
    let path = root.0.join("grant");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("notes"), "original").unwrap();
    let directory = File::open(&path).unwrap();
    let mut workspace = Workspace::new(directory.into(), WorkspaceAccess::ReadOnly).unwrap();
    fs::rename(&path, root.0.join("moved")).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("notes"), "replacement").unwrap();
    assert_eq!(
        call(&mut workspace, "read", json!({"path":"notes"})),
        ToolOutcome::Succeeded("1: original\n".into())
    );
}

#[test]
fn read_rejects_invalid_pagination_and_unknown_arguments() {
    let root = TestWorkspace::new();
    fs::write(root.0.join("notes"), "café\n".repeat(150)).unwrap();
    let mut workspace = grant(&root, WorkspaceAccess::ReadOnly);
    for args in [
        json!({"path":"notes","offset":0}),
        json!({"path":"notes","limit":501}),
        json!({"path":"notes","limit":"100"}),
        json!({"path":"notes","unknown":true}),
    ] {
        assert!(matches!(
            call(&mut workspace, "read", args),
            ToolOutcome::Failed(_)
        ));
    }
}

#[test]
fn read_defaults_to_one_hundred_lines() {
    let root = TestWorkspace::new();
    fs::write(root.0.join("notes"), "café\n".repeat(150)).unwrap();
    let mut workspace = grant(&root, WorkspaceAccess::ReadOnly);
    let ToolOutcome::Succeeded(page) = call(&mut workspace, "read", json!({"path":"notes"})) else {
        panic!("expected text")
    };
    assert!(page.ends_with("[continue at line 101]"));
}

#[test]
fn oversized_line_cannot_exceed_the_result_budget() {
    let root = TestWorkspace::new();
    fs::write(root.0.join("long"), "é".repeat(5000)).unwrap();
    let mut workspace = grant(&root, WorkspaceAccess::ReadOnly);
    assert!(matches!(
        call(&mut workspace, "read", json!({"path":"long"})),
        ToolOutcome::Failed(_)
    ));
}

#[test]
fn page_does_not_decode_the_next_line() {
    let root = TestWorkspace::new();
    fs::write(root.0.join("notes"), b"first\n\xff").unwrap();
    let mut workspace = grant(&root, WorkspaceAccess::ReadOnly);
    assert_eq!(
        call(&mut workspace, "read", json!({"path":"notes","limit":1})),
        ToolOutcome::Succeeded("1: first\n[continue at line 2]".into())
    );
}

#[test]
fn workspace_lists_and_pages_granted_text() {
    let root = TestWorkspace::new();
    fs::create_dir(root.0.join("src")).unwrap();
    fs::write(root.0.join("notes"), "first\ncafé\nlast").unwrap();
    let mut workspace = grant(&root, WorkspaceAccess::ReadOnly);
    assert_eq!(
        call(&mut workspace, "list", json!({"path":"."})),
        ToolOutcome::Succeeded("notes\nsrc/".into())
    );
    assert_eq!(
        call(
            &mut workspace,
            "read",
            json!({"path":"notes","offset":2,"limit":1})
        ),
        ToolOutcome::Succeeded("2: café\n[continue at line 3]".into())
    );
}

#[test]
fn invalid_writes_leave_the_workspace_unchanged() {
    let root = TestWorkspace::new();
    fs::write(root.0.join("notes"), "original").unwrap();
    let mut workspace = grant(&root, WorkspaceAccess::ReadWrite);
    for (name, args) in [
        (
            "edit",
            json!({"path":"missing","old":"original","new":"changed"}),
        ),
        ("write", json!({"path":"notes","content":"changed"})),
        ("write", json!({"path":"file/.","content":"changed"})),
        ("write", json!({"path":"file/","content":"changed"})),
        ("write", json!({"path":"file","content":"\0"})),
        (
            "write",
            json!({"path":"file","content":"é".repeat(crate::configs::files::MAX_WRITE_BYTES)}),
        ),
    ] {
        assert!(
            matches!(call(&mut workspace, name, args), ToolOutcome::Failed(_)),
            "{name}"
        );
    }
    assert_eq!(root.0.read_dir().unwrap().count(), 1);
    assert_eq!(
        fs::read_to_string(root.0.join("notes")).unwrap(),
        "original"
    );
}

#[test]
fn write_never_replaces_an_existing_file() {
    let root = TestWorkspace::new();
    let mut workspace = grant(&root, WorkspaceAccess::ReadWrite);
    let create = json!({"path":"notes","content":"a a b"});
    assert!(matches!(
        call(&mut workspace, "write", create.clone()),
        ToolOutcome::Succeeded(_)
    ));
    assert!(matches!(
        call(&mut workspace, "write", create),
        ToolOutcome::Failed(_)
    ));
    assert_eq!(fs::read_to_string(root.0.join("notes")).unwrap(), "a a b");
}

#[test]
fn edit_requires_exactly_one_match() {
    let root = TestWorkspace::new();
    fs::write(root.0.join("notes"), "a a b").unwrap();
    let mut workspace = grant(&root, WorkspaceAccess::ReadWrite);
    for old in ["a", "missing", ""] {
        assert!(matches!(
            call(
                &mut workspace,
                "edit",
                json!({"path":"notes","old":old,"new":"c"})
            ),
            ToolOutcome::Failed(_)
        ));
    }
    assert!(matches!(
        call(
            &mut workspace,
            "edit",
            json!({"path":"notes","old":"b","new":"c"})
        ),
        ToolOutcome::Succeeded(_)
    ));
    assert_eq!(fs::read_to_string(root.0.join("notes")).unwrap(), "a a c");
}

#[test]
fn read_only_grant_rejects_mutations_and_deferred_tools() {
    let root = TestWorkspace::new();
    fs::write(root.0.join("notes"), "a").unwrap();
    let mut workspace = grant(&root, WorkspaceAccess::ReadOnly);
    for (name, args) in [
        ("write", json!({"path":"new","content":"a"})),
        ("edit", json!({"path":"notes","old":"a","new":"b"})),
        ("shell", json!({"command":"true"})),
        ("which", json!({"programs":["sh"]})),
    ] {
        assert!(matches!(
            call(&mut workspace, name, args),
            ToolOutcome::Failed(_)
        ));
    }
    assert!(!root.0.join("new").exists());
    assert_eq!(fs::read_to_string(root.0.join("notes")).unwrap(), "a");
}

#[test]
fn paths_cannot_escape_through_links_or_parent_components() {
    let root = TestWorkspace::new();
    let outside = TestWorkspace::new();
    let secret = outside.0.join("secret");
    fs::write(&secret, "private").unwrap();
    std::os::unix::fs::symlink(&outside.0, root.0.join("link")).unwrap();
    fs::hard_link(&secret, root.0.join("alias")).unwrap();
    let mut workspace = grant(&root, WorkspaceAccess::ReadWrite);
    for path in [
        secret.to_str().unwrap(),
        "link/secret",
        "alias",
        "../secret",
    ] {
        assert!(matches!(
            call(&mut workspace, "read", json!({"path":path})),
            ToolOutcome::Failed(_)
        ));
        assert!(matches!(
            call(
                &mut workspace,
                "edit",
                json!({"path":path,"old":"private","new":"changed"})
            ),
            ToolOutcome::Failed(_)
        ));
    }
    assert!(matches!(
        call(
            &mut workspace,
            "write",
            json!({"path":"link/new","content":"a"})
        ),
        ToolOutcome::Failed(_)
    ));
    assert!(!outside.0.join("new").exists());
}

fn glob_search<'a>(
    path: &'a str,
    pattern: &'a str,
    limit: &'a serde_json::Number,
) -> ValidatedSearch<'a> {
    ValidatedSearch::for_glob(&crate::core::tools::SearchArguments {
        path,
        pattern,
        include: None,
        limit: Some(limit),
    })
    .unwrap()
}
