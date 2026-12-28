use super::WorkspaceError;
use crate::configs::{files::MAX_PATH_BYTES, search::*};
use crate::core::tools::{SearchArguments, Tool};

fn has_visible_components(path: &str) -> bool {
    path.split('/')
        .all(|part| !part.is_empty() && !part.starts_with('.'))
}

pub(super) fn validate_search(
    args: &SearchArguments<'_>,
    tool: &Tool,
) -> Result<usize, WorkspaceError> {
    if args.path.len() > MAX_PATH_BYTES || (args.path != "." && !has_visible_components(args.path))
    {
        return Err(WorkspaceError::SearchPath);
    }
    for pattern in [Some(args.pattern), args.include].into_iter().flatten() {
        if pattern.is_empty() || pattern.len() > MAX_PATTERN_BYTES || pattern.contains(['\r', '\n'])
        {
            return Err(WorkspaceError::SearchPattern);
        }
    }
    let glob = if *tool == Tool::Glob {
        Some(args.pattern)
    } else {
        args.include
    };
    if let Some(pattern) = glob
        && (pattern.contains(['{', '}']) || !has_visible_components(pattern))
    {
        return Err(WorkspaceError::InvalidGlob);
    }
    match args.limit {
        None => Ok(DEFAULT_LIMIT),
        Some(n) => n
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| (1..=MAX_LIMIT).contains(n))
            .ok_or(WorkspaceError::SearchLimit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_visible_normalized_directories_are_searched() {
        let mut args = SearchArguments {
            path: ".",
            pattern: "**/*.rs",
            include: None,
            limit: None,
        };
        assert_eq!(validate_search(&args, &Tool::Glob).unwrap(), 30);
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
                validate_search(&args, &Tool::Glob),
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
            assert!(validate_search(&args, &Tool::Glob).is_err());
            assert!(validate_search(&args, &Tool::Grep).is_ok());
            args.include = Some(pattern);
            assert!(validate_search(&args, &Tool::Grep).is_err());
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
        assert!(validate_search(&args, &Tool::Grep).is_ok());
        for limit in [json!(-1), json!(0), json!(101), json!(u64::MAX)] {
            let args = SearchArguments {
                limit: limit.as_number(),
                ..args
            };
            assert!(matches!(
                validate_search(&args, &Tool::Grep),
                Err(WorkspaceError::SearchLimit)
            ));
        }
        for pattern in ["", "\n", "x\r", &format!("{exact}x")] {
            args.pattern = pattern;
            assert!(validate_search(&args, &Tool::Grep).is_err());
        }
    }
}
