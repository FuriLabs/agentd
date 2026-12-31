use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::Command,
};

#[test]
fn invalid_batches_fail_without_partial_output() {
    for args in [
        &["0", "1", "true"][..],
        &["2", "1", "true", "bin"],
        &["1", "2", "true"],
        &["1", "2", "true", "true"],
        &["1", "1", "true", "../bin"],
        &["1", "1", "true", "bin", "bin"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_agentd-probe"))
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn sandbox_follows_packaged_links_but_does_not_search_library_directories() {
    let root = std::env::temp_dir().join(format!("probe-usr-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    for dir in [
        "bin",
        "local/bin",
        "lib",
        "lib64",
        "libexec/tools",
        "workspace/bin",
    ] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let program = root.join("libexec/tools/private");
    fs::write(&program, "").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o111)).unwrap();
    symlink("../libexec/tools/private", root.join("bin/relative")).unwrap();
    symlink(
        "/usr/libexec/tools/private",
        root.join("local/bin/absolute"),
    )
    .unwrap();
    symlink("../../usr/libexec/tools/private", root.join("bin/escape")).unwrap();
    symlink(
        "/usr/libexec/tools/private",
        root.join("workspace/bin/absolute"),
    )
    .unwrap();
    let output = Command::new("bwrap")
        .args([
            "--ro-bind",
            "/lib",
            "/lib",
            "--ro-bind-try",
            "/lib64",
            "/lib64",
            "--ro-bind",
        ])
        .arg(&root)
        .args([
            "/usr",
            "--ro-bind",
            "/usr/lib",
            "/usr/lib",
            "--ro-bind-try",
            "/usr/lib64",
            "/usr/lib64",
            "--ro-bind",
        ])
        .arg(root.join("workspace"))
        .args([
            "/workspace",
            "--ro-bind",
            env!("CARGO_BIN_EXE_agentd-probe"),
            "/probe",
            "/probe",
            "1",
            "4",
            "relative",
            "absolute",
            "private",
            "escape",
            "bin",
        ])
        .output()
        .unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, [2, 1, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn search_is_ordered_and_never_runs_candidates() {
    let root = std::env::temp_dir().join(format!("probe-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    for dir in ["a", "b"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    let script = root.join("a/true");
    fs::write(&script, "#!/usr/bin/sh\ntouch /workspace/ran").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o111)).unwrap();
    symlink("../a/true", root.join("b/probe-link")).unwrap();
    symlink("/usr/bin/true", root.join("b/system")).unwrap();
    symlink("/proc/self/exe", root.join("b/escape")).unwrap();
    fs::write(root.join("a/probe-link"), "").unwrap();
    let run = |roots: &[&str]| {
        let out = Command::new("bwrap")
            .args([
                "--ro-bind",
                "/usr",
                "/usr",
                "--ro-bind",
                "/lib",
                "/lib",
                "--ro-bind-try",
                "/lib64",
                "/lib64",
                "--bind",
            ])
            .arg(&root)
            .args([
                "/workspace",
                "--ro-bind",
                env!("CARGO_BIN_EXE_agentd-probe"),
                "/probe",
                "/probe",
                "1",
                "4",
                "true",
                "probe-link",
                "system",
                "escape",
            ])
            .args(roots)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        out.stdout
    };
    assert_eq!(run(&["a", "b"]), [2, 0, 0, 0, 1, 2, 2, 0]);
    assert_eq!(run(&["b", "a"]), [2, 0, 0, 0, 2, 1, 1, 0]);
    assert_eq!(run(&["a"]), [2, 0, 0, 0, 1, 0, 0, 0]);
    symlink("a/true", root.join("local")).unwrap();
    symlink("./../local", root.join("escape")).unwrap();
    symlink("../escape", root.join("a/escape")).unwrap();
    assert_eq!(run(&["a"]), [2, 0, 0, 0, 1, 0, 0, 0]);
    fs::remove_file(root.join("a/escape")).unwrap();
    symlink("a", root.join("alias")).unwrap();
    symlink("true/", root.join("a/system")).unwrap();
    symlink("escape", root.join("a/escape")).unwrap();
    assert_eq!(run(&["alias"]), [2, 0, 0, 0, 1, 0, 0, 0]);
    assert!(!root.join("ran").exists());
    fs::remove_dir_all(root).unwrap();
}
