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

fn call(workspace: &mut Workspace, name: &str, args: Value) -> ToolOutcome {
    let Value::Object(args) = args else {
        panic!("expected object")
    };
    workspace.execute(&ToolRequest::new(ToolCallId::new(1), name.into(), args))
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
fn create_only_grant_cannot_read_edit_or_overwrite() {
    let root = TestWorkspace::new();
    fs::write(root.0.join("notes"), "original").unwrap();
    let mut workspace = grant(&root, WorkspaceAccess::CreateOnly);
    for (name, args) in [
        ("read", json!({"path":"notes"})),
        ("list", json!({"path":"."})),
        (
            "edit",
            json!({"path":"notes","old":"original","new":"changed"}),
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
