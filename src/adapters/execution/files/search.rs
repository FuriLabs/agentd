use super::WorkspaceError;
use super::traversal::SearchStopReason;
use crate::configs::files::MAX_RESULT_BYTES;
use crate::configs::{files::MAX_PATH_BYTES, search::*};
use crate::core::tools::{SearchArguments, Tool};
use serde_json::json;

pub(super) struct SearchReport {
    pub json: String,
    pub count: u32,
    pub reason: Option<SearchStopReason>,
}

struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SearchResults<String> {
    pub fn paths(limit: usize) -> Self {
        Self::new("paths", limit)
    }
}

impl SearchResults<super::grep::GrepMatch> {
    pub fn matches(limit: usize) -> Self {
        Self::new("matches", limit)
    }
}

pub(super) struct SearchResults<T> {
    key: &'static str,
    items: Vec<T>,
    limit: usize,
    serialized_bytes: usize,
}

impl<T: serde::Serialize + Ord> SearchResults<T> {
    // A late binary marker invalidates this file's items, not the I/O already spent.
    pub fn collect_file(
        &mut self,
        scan: impl FnOnce(&mut Self) -> Result<(), SearchStopReason>,
    ) -> Result<(), SearchStopReason> {
        let count = self.items.len();
        let serialized_bytes = self.serialized_bytes;
        let result = scan(self);
        if result == Err(SearchStopReason::Skipped) {
            self.items.truncate(count);
            self.serialized_bytes = serialized_bytes;
        }
        result
    }

    fn new(key: &'static str, limit: usize) -> Self {
        // Reserve the longest possible status before taking the first item.
        let serialized_bytes =
            json!({(key):[],"complete":false,"reason":SearchStopReason::ResultBytes.code()})
                .to_string()
                .len();
        Self {
            key,
            items: Vec::new(),
            limit,
            serialized_bytes,
        }
    }

    pub fn push(&mut self, item: T) -> Result<(), SearchStopReason> {
        let mut count = ByteCount(0);
        serde_json::to_writer(&mut count, &item).map_err(|_| SearchStopReason::Skipped)?;
        let size = count.0;
        let comma = usize::from(!self.items.is_empty());
        if size + comma > MAX_RESULT_BYTES - self.serialized_bytes {
            return Err(SearchStopReason::ResultBytes);
        }
        self.serialized_bytes += size + comma;
        self.items.push(item);
        if self.items.len() == self.limit {
            return Err(SearchStopReason::Limit);
        }
        Ok(())
    }

    pub fn finish(mut self, reason: Option<SearchStopReason>) -> SearchReport {
        self.items.sort_unstable();
        let count = u32::try_from(self.items.len()).expect("search result limit fits in u32");
        let mut output = json!({(self.key):self.items,"complete":reason.is_none()});
        if let Some(reason) = reason {
            output["reason"] = json!(reason.code());
        }
        SearchReport {
            json: output.to_string(),
            count,
            reason,
        }
    }
}

pub(super) struct ValidatedSearch<'a> {
    root: &'a str,
    pattern: &'a str,
    include: Option<&'a str>,
    limit: usize,
}

impl<'a> ValidatedSearch<'a> {
    pub fn root(&self) -> &'a str {
        self.root
    }
    pub fn pattern(&self) -> &'a str {
        self.pattern
    }
    pub fn include(&self) -> Option<&'a str> {
        self.include
    }
    pub fn limit(&self) -> usize {
        self.limit
    }

    pub fn for_glob(args: &SearchArguments<'a>) -> Result<Self, WorkspaceError> {
        if args.include.is_some() {
            return Err(WorkspaceError::Arguments);
        }
        Self::parse(args, Tool::Glob)
    }

    pub fn for_grep(args: &SearchArguments<'a>) -> Result<Self, WorkspaceError> {
        Self::parse(args, Tool::Grep)
    }

    fn has_visible_components(path: &str) -> bool {
        path.split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.'))
    }

    fn parse(args: &SearchArguments<'a>, tool: Tool) -> Result<Self, WorkspaceError> {
        if args.path.len() > MAX_PATH_BYTES
            || (args.path != "." && !Self::has_visible_components(args.path))
        {
            return Err(WorkspaceError::SearchPath);
        }
        for pattern in [Some(args.pattern), args.include].into_iter().flatten() {
            if pattern.is_empty()
                || pattern.len() > MAX_PATTERN_BYTES
                || pattern.contains(['\r', '\n'])
            {
                return Err(WorkspaceError::SearchPattern);
            }
        }
        let glob = if tool == Tool::Glob {
            Some(args.pattern)
        } else {
            args.include
        };
        if let Some(pattern) = glob
            && (pattern.contains(['{', '}']) || !Self::has_visible_components(pattern))
        {
            return Err(WorkspaceError::InvalidGlob);
        }
        let limit = match args.limit {
            None => Ok(DEFAULT_LIMIT),
            Some(n) => n
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| (1..=MAX_LIMIT).contains(n))
                .ok_or(WorkspaceError::SearchLimit),
        }?;
        Ok(Self {
            root: args.path,
            pattern: args.pattern,
            include: args.include,
            limit,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_byte_fit_keeps_the_last_path_and_the_overflow_status() {
        let mut results = SearchResults::paths(30);
        let path = "\"".repeat(2000);
        results.push(path).unwrap();
        let remaining = MAX_RESULT_BYTES - results.serialized_bytes;
        results.push("a".repeat(remaining - 3)).unwrap();
        let reason = results.push("b".into()).unwrap_err();
        assert_eq!(reason, SearchStopReason::ResultBytes);
        assert_eq!(results.finish(Some(reason)).json.len(), MAX_RESULT_BYTES);
    }

    #[test]
    fn escaped_first_hit_must_fit_with_the_partial_status() {
        let mut results = SearchResults::paths(30);
        let reason = results.push("\u{1}".repeat(MAX_PATH_BYTES)).unwrap_err();
        let output = results.finish(Some(reason)).json;
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&output).unwrap(),
            json!({"complete":false,"reason":"result_bytes","paths":[]})
        );
    }

    #[test]
    fn only_visible_normalized_directories_are_searched() {
        let mut args = SearchArguments {
            path: ".",
            pattern: "**/*.rs",
            include: None,
            limit: None,
        };
        assert_eq!(ValidatedSearch::for_glob(&args).unwrap().limit, 30);
        for path in [
            "",
            "/src",
            "./src",
            "src/.",
            "src/./lib",
            "src//lib",
            "src/",
            "src/..",
            ".git",
            "src/.cache",
        ] {
            args.path = path;
            assert!(matches!(
                ValidatedSearch::for_glob(&args),
                Err(WorkspaceError::SearchPath)
            ));
        }
    }

    #[test]
    fn glob_restrictions_do_not_apply_to_literal_text() {
        for pattern in [
            "{a,{b,c}}",
            r"\{",
            "[}]",
            &"{a,b}".repeat(50),
            "/src/*.rs",
            "src/",
        ] {
            let mut args = SearchArguments {
                path: ".",
                pattern,
                include: None,
                limit: None,
            };
            assert!(ValidatedSearch::for_glob(&args).is_err());
            assert!(ValidatedSearch::for_grep(&args).is_ok());
            args.include = Some(pattern);
            assert!(ValidatedSearch::for_grep(&args).is_err());
        }
    }

    #[test]
    fn limits_and_patterns_are_bounded_before_search() {
        let exact = "é".repeat(128);
        let mut args = SearchArguments {
            path: "src",
            pattern: &exact,
            include: None,
            limit: None,
        };
        assert!(ValidatedSearch::for_grep(&args).is_ok());
        for limit in [json!(-1), json!(0), json!(101), json!(u64::MAX)] {
            let args = SearchArguments {
                limit: limit.as_number(),
                ..args
            };
            assert!(matches!(
                ValidatedSearch::for_grep(&args),
                Err(WorkspaceError::SearchLimit)
            ));
        }
        for pattern in ["", "\n", "x\r", &format!("{exact}x")] {
            args.pattern = pattern;
            assert!(ValidatedSearch::for_grep(&args).is_err());
        }
    }
}
