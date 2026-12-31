//! Built-in tools. Only enabled names can be resolved from a model request.

use crate::configs::files::MAX_PATH_BYTES;
use crate::configs::files::{DEFAULT_LINES, MAX_EDIT_BYTES, MAX_LINES, MAX_WRITE_BYTES};
use serde_json::{Map, Value};
use std::path::{Component, Path};

pub(crate) struct SearchArguments<'a> {
    pub path: &'a str,
    pub pattern: &'a str,
    pub include: Option<&'a str>,
    pub limit: Option<&'a serde_json::Number>,
}

impl SearchArguments<'_> {
    fn parse(tool: Tool, args: &Map<String, Value>) -> Option<SearchArguments<'_>> {
        let text = |key: &str| args.get(key)?.as_str().filter(|s| !s.contains('\0'));
        let include = match args.get("include") {
            Some(_) if tool == Tool::Grep => Some(text("include")?),
            Some(_) => return None,
            None => None,
        };
        let limit = match args.get("limit") {
            Some(Value::Number(n)) if n.is_i64() || n.is_u64() => Some(n),
            Some(_) => return None,
            None => None,
        };
        if args.len() != 2 + usize::from(include.is_some()) + usize::from(limit.is_some()) {
            return None;
        }
        Some(SearchArguments {
            path: text("path")?,
            pattern: text("pattern")?,
            include,
            limit,
        })
    }
}

/// A parsed call borrowing its arguments from the request.
pub(crate) enum FileOperation<'a> {
    Glob(SearchArguments<'a>),
    Grep(SearchArguments<'a>),
    Read {
        path: &'a Path,
        offset: usize,
        limit: usize,
    },
    List {
        path: &'a Path,
    },
    Write {
        path: &'a Path,
        content: &'a str,
    },
    Edit {
        path: &'a Path,
        old: &'a str,
        new: &'a str,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Read,
    List,
    Write,
    Edit,
    Glob,
    Grep,
    Patch,
    Question,
    Skill,
    Which,
    Shell,
}

pub(crate) enum ToolOperation<'a> {
    File(FileOperation<'a>),
    Discovery(DiscoveryArguments<'a>),
}

pub(crate) struct DiscoveryArguments<'a> {
    programs: &'a [Value],
}

impl<'a> DiscoveryArguments<'a> {
    fn parse(args: &'a Map<String, Value>) -> Option<Self> {
        let programs = args.get("programs")?.as_array()?;
        if args.len() != 1 || programs.len() > crate::configs::discovery::MAX_PROGRAMS {
            return None;
        }
        for program in programs {
            let name = program.as_str()?;
            if name.len() > crate::configs::discovery::MAX_PROGRAM_NAME_BYTES || name.contains('\0')
            {
                return None;
            }
        }
        Some(Self { programs })
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &'a str> {
        self.programs
            .iter()
            .map(|value| value.as_str().expect("validated program string"))
    }
}

impl<'a> FileOperation<'a> {
    fn parse(tool: Tool, args: &'a Map<String, Value>) -> Option<Self> {
        // Keep value errors recoverable as tool results.
        match tool {
            Tool::Glob => return SearchArguments::parse(tool, args).map(FileOperation::Glob),
            Tool::Grep => return SearchArguments::parse(tool, args).map(FileOperation::Grep),
            _ => {}
        }
        let text = |key: &str| args.get(key)?.as_str().filter(|s| !s.contains('\0'));
        let number = |key: &str, default| match args.get(key) {
            None => Some(default),
            Some(value) => usize::try_from(value.as_u64()?).ok().filter(|n| *n > 0),
        };
        let raw_path = text("path")?;
        let path = Path::new(raw_path);
        if path.as_os_str().is_empty()
            || path.as_os_str().len() > MAX_PATH_BYTES
            || path.is_absolute()
            || path.components().any(|part| part == Component::ParentDir)
        {
            return None;
        }
        if matches!(tool, Tool::Write | Tool::Edit)
            && (path.file_name().is_none() || raw_path.ends_with('/') || raw_path.ends_with("/."))
        {
            return None;
        }
        match tool {
            Tool::Read => {
                if !args
                    .keys()
                    .all(|k| matches!(k.as_str(), "path" | "offset" | "limit"))
                {
                    return None;
                }
                Some(FileOperation::Read {
                    path,
                    offset: number("offset", 1)?,
                    limit: number("limit", DEFAULT_LINES).filter(|n| *n <= MAX_LINES)?,
                })
            }
            Tool::List if args.len() == 1 => Some(FileOperation::List { path }),
            Tool::Write if args.len() == 2 => {
                let content = text("content")?;
                (content.len() <= MAX_WRITE_BYTES).then_some(FileOperation::Write { path, content })
            }
            Tool::Edit if args.len() == 3 => {
                let old = text("old")?;
                let new = text("new")?;
                (!old.is_empty()
                    && old != new
                    && old.len() <= MAX_EDIT_BYTES
                    && new.len() <= MAX_WRITE_BYTES)
                    .then_some(FileOperation::Edit { path, old, new })
            }
            _ => None,
        }
    }
}

impl Tool {
    pub(crate) const READ_ONLY: &'static [Self] = &[Self::Read, Self::List, Self::Glob, Self::Grep];
    pub(crate) const READ_WRITE: &'static [Self] = &[
        Self::Read,
        Self::List,
        Self::Glob,
        Self::Grep,
        Self::Write,
        Self::Edit,
    ];

    pub(crate) fn parse_arguments(self, args: &Map<String, Value>) -> Option<ToolOperation<'_>> {
        match self {
            Self::Which => DiscoveryArguments::parse(args).map(ToolOperation::Discovery),
            Self::Glob | Self::Grep | Self::Read | Self::Write | Self::List | Self::Edit => {
                FileOperation::parse(self, args).map(ToolOperation::File)
            }
            Self::Patch | Self::Question | Self::Skill | Self::Shell => None,
        }
    }

    /// Brief model-facing description for the tool schema.
    pub fn description(self) -> &'static str {
        match self {
            Self::Read => "Read numbered lines, starting at line 1.",
            Self::List => "List one directory. Use . for the workspace root.",
            Self::Write => {
                "Create a new UTF-8 file at a relative path with owner approval. No overwrites."
            }
            Self::Edit => {
                "Replace one unique, exact occurrence of old with new in an existing UTF-8 file at a relative path, with owner approval. Use an empty new string to delete the match."
            }
            Self::Glob => {
                "Find visible files under path. Use ** for nested directories. Paths are workspace-relative. Check complete for partial results."
            }
            Self::Grep => {
                "Find literal, case-sensitive text in visible files under path. Optional include glob is relative to path. Results use workspace paths and 1-based lines. Check complete."
            }
            Self::Patch => "Apply approved changes to one file.",
            Self::Question => "Ask the user a question.",
            Self::Skill => "Load skill instructions.",
            Self::Which => {
                "Find up to eight distinct executable basenames in granted inventories. Null means missing. A match does not authorize execution."
            }
            Self::Shell => "Run a sandbox command.",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::List => "list",
            Self::Write => "write",
            Self::Edit => "edit",
            Self::Glob => "glob",
            Self::Grep => "grep",
            Self::Patch => "patch",
            Self::Question => "question",
            Self::Skill => "skill",
            Self::Which => "which",
            Self::Shell => "shell",
        }
    }
}

#[cfg(test)]
mod tests;
