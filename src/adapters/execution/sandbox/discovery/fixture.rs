use std::path::Path;

pub(crate) fn probe_path() -> &'static Path {
    static BINARY: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    BINARY.get_or_init(|| {
        let output = std::process::Command::new(env!("CARGO"))
            .args([
                "build",
                "--locked",
                "--offline",
                "-p",
                "agentd-probe",
                "--message-format=json",
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .find_map(|line| {
                let record: serde_json::Value = serde_json::from_str(line).ok()?;
                (record["reason"] == "compiler-artifact"
                    && record["target"]["name"] == "agentd-probe")
                    .then(|| record["executable"].as_str().map(std::path::PathBuf::from))
                    .flatten()
            })
            .expect("probe artifact")
    })
}
