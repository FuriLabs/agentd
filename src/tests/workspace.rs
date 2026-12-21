use std::{fs, os::unix::fs::DirBuilderExt, path::PathBuf};

pub(crate) struct TestWorkspace(pub(crate) PathBuf);

impl TestWorkspace {
    pub(crate) fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "agentd-workspace-{:032x}",
            crate::utils::random_u128().unwrap()
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestWorkspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
