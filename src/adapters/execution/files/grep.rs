//! Literal line search over already-open regular files.
use super::search::ValidatedSearch;
use super::search::{SearchReport, SearchResults};
use super::traversal::{SearchBudget, SearchStopReason};
use super::{Workspace, WorkspaceError, glob};
use crate::configs::search::{MAX_LINE_BYTES, MAX_PREVIEW_BYTES};
use std::io::Read;

#[derive(serde::Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct GrepMatch {
    path: String,
    line: usize,
    preview: String,
}

impl Workspace {
    pub(super) fn grep(
        &self,
        search: &ValidatedSearch<'_>,
        budget: &mut SearchBudget<'_>,
    ) -> Result<SearchReport, WorkspaceError> {
        let include = search
            .include()
            .map(glob::compile_glob_pattern)
            .transpose()?;
        let mut results = SearchResults::<GrepMatch>::new(search.limit());
        let mut scanner = LineScanner::default();
        let reason = self.walk_files(search.root(), budget, |entry, budget| {
            if include
                .as_ref()
                .is_some_and(|filter| !filter.is_match(entry.relative_path))
            {
                return Ok(());
            }
            let reader = entry.reader().map_err(|_| SearchStopReason::Skipped)?;
            results.collect_file(|matches| {
                scanner.scan(reader, budget, |number, text| {
                    if let Some(found) =
                        GrepMatch::from_line(entry.path, number, text, search.pattern())
                    {
                        matches.push(found)?;
                    }
                    Ok(())
                })
            })
        })?;
        Ok(results.finish(reason))
    }
}

struct LineScanner {
    line: Vec<u8>,
    buffer: [u8; 8192],
}

impl Default for LineScanner {
    fn default() -> Self {
        Self {
            line: Vec::new(),
            buffer: [0; 8192],
        }
    }
}

impl LineScanner {
    fn scan(
        &mut self,
        mut file: impl Read,
        budget: &mut SearchBudget<'_>,
        mut visit: impl FnMut(usize, &str) -> Result<(), SearchStopReason>,
    ) -> Result<(), SearchStopReason> {
        let line = &mut self.line;
        let buffer = &mut self.buffer;
        let mut number = 1;
        line.clear();
        loop {
            budget.check()?;
            let available = usize::try_from(budget.remaining_scan_bytes)
                .unwrap_or(usize::MAX)
                .min(buffer.len());
            if available == 0 {
                return Err(SearchStopReason::ScanBytes);
            }
            let count = file
                .read(&mut buffer[..available])
                .map_err(|_| SearchStopReason::Skipped)?;
            budget.consume_scan_bytes(count)?;
            budget.check()?;
            if count == 0 {
                if !line.is_empty() {
                    visit(number, Self::decode_line(line)?)?;
                }
                return Ok(());
            }
            for part in buffer[..count].split_inclusive(|&byte| byte == b'\n') {
                let content = part.strip_suffix(b"\n").unwrap_or(part);
                if content.len() > MAX_LINE_BYTES - line.len() || content.contains(&0) {
                    return Err(SearchStopReason::Skipped);
                }
                line.extend_from_slice(content);
                if part.ends_with(b"\n") {
                    visit(
                        number,
                        Self::decode_line(line.strip_suffix(b"\r").unwrap_or(line))?,
                    )?;
                    number += 1;
                    line.clear();
                }
            }
        }
    }

    fn decode_line(bytes: &[u8]) -> Result<&str, SearchStopReason> {
        std::str::from_utf8(bytes).map_err(|_| SearchStopReason::Skipped)
    }
}

impl super::search::SearchItem for GrepMatch {
    const KEY: &'static str = "matches";
}

impl GrepMatch {
    fn from_line(path: &str, line: usize, text: &str, pattern: &str) -> Option<Self> {
        let index = text.find(pattern)?;
        Some(Self {
            path: path.to_owned(),
            line,
            preview: Self::preview(text, index),
        })
    }

    fn preview(text: &str, index: usize) -> String {
        if text.len() <= MAX_PREVIEW_BYTES {
            return text.to_owned();
        }
        // Leave room for the whole query and both ellipses.
        const WIDTH: usize = MAX_PREVIEW_BYTES - 2 * '…'.len_utf8();
        const _: () = assert!(WIDTH * 3 / 4 >= crate::configs::search::MAX_PATTERN_BYTES + 4);
        let start =
            text.ceil_char_boundary(index.saturating_sub(WIDTH / 4).min(text.len() - WIDTH));
        let end = text.floor_char_boundary(start + WIDTH);
        let mut output = String::with_capacity(MAX_PREVIEW_BYTES);
        if start > 0 {
            output.push('…');
        }
        output.push_str(&text[start..end]);
        if end < text.len() {
            output.push('…');
        }
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn split_utf8_and_crlf_are_decoded_only_after_assembling_the_line() {
        let text = format!("{}é\n{}\r\nlast", "a".repeat(8191), "b".repeat(8189));
        let mut lines = Vec::new();
        LineScanner::default()
            .scan(
                text.as_bytes(),
                &mut SearchBudget::new(&|| false),
                |number, line| {
                    lines.push((number, line.to_owned()));
                    Ok(())
                },
            )
            .unwrap();
        assert!(lines[0].1.ends_with('é'));
        assert_eq!(lines[1].1, "b".repeat(8189));
        assert_eq!(lines[2], (3, "last".to_owned()));
    }

    #[test]
    fn never_report_a_partial_or_overlong_line() {
        let input = vec![b'x'; MAX_LINE_BYTES + 1];
        let mut budget = SearchBudget::new(&|| false);
        let mut scanner = LineScanner::default();
        assert_eq!(
            scanner.scan(&input[..], &mut budget, |_, _| panic!()),
            Err(SearchStopReason::Skipped)
        );
        assert!(scanner.line.len() <= MAX_LINE_BYTES);
        budget.remaining_scan_bytes = 4;
        assert_eq!(
            scanner.scan(&input[..], &mut budget, |_, _| panic!()),
            Err(SearchStopReason::ScanBytes)
        );
    }

    #[test]
    fn cancellation_is_checked_even_without_line_breaks() {
        let checks = Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            checks.get() > 2
        };
        let mut budget = SearchBudget::new(&cancelled);
        assert_eq!(
            LineScanner::default().scan(&[b'x'; 16384][..], &mut budget, |_, _| panic!()),
            Err(SearchStopReason::Cancelled)
        );
        assert!(budget.remaining_scan_bytes > crate::configs::files::MAX_SCAN_BYTES - 16384);
    }

    #[test]
    fn preview_keeps_a_long_match_on_utf8_boundaries() {
        let needle = "é".repeat(128);
        for (left, right) in [(0, 500), (500, 500), (500, 0)] {
            let text = format!("{}{needle}{}", "🦀".repeat(left), "界".repeat(right));
            let output = GrepMatch::preview(&text, text.find(&needle).unwrap());
            assert!(output.contains(&needle));
            assert!(output.len() <= MAX_PREVIEW_BYTES);
        }
    }
}
