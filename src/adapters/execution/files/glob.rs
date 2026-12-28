use super::search::SearchResults;
use super::traversal::SearchBudget;
use super::{Workspace, WorkspaceError};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

pub(super) fn compile_glob_pattern(pattern: &str) -> Result<GlobSet, WorkspaceError> {
    let glob = GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()
        .map_err(|_| WorkspaceError::InvalidGlob)?;
    GlobSetBuilder::new()
        .add(glob)
        .build()
        .map_err(|_| WorkspaceError::InvalidGlob)
}

impl Workspace {
    pub(super) fn glob(
        &self,
        root: &str,
        pattern: &str,
        limit: usize,
        budget: &mut SearchBudget<'_>,
    ) -> Result<String, WorkspaceError> {
        let matcher = compile_glob_pattern(pattern)?;
        let mut results = SearchResults::<String>::new(limit);
        let reason = self.walk_files(root, budget, |entry, _| {
            if matcher.is_match(entry.relative_path) {
                results.push(entry.path.to_owned())?;
            }
            Ok(())
        })?;
        Ok(results.finish(reason))
    }
}
