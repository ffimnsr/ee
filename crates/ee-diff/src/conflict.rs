//! Conflict-marker parsing and stray-marker scanning for three-way merges.

use std::fmt;

/// The four marker kinds emitted by Git's merge conflict formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConflictMarkerKind {
    Start,
    Base,
    Separator,
    End,
}

impl ConflictMarkerKind {
    /// Canonical seven-character marker for this kind.
    pub const fn marker(self) -> &'static str {
        match self {
            ConflictMarkerKind::Start => "<<<<<<<",
            ConflictMarkerKind::Base => "|||||||",
            ConflictMarkerKind::Separator => "=======",
            ConflictMarkerKind::End => ">>>>>>>",
        }
    }

    /// Parses a marker line, requiring the seven marker characters followed by
    /// end-of-line or whitespace (Git appends labels after a space).
    pub fn from_line(line: &str) -> Option<Self> {
        let (marker, kind) = if line.starts_with("<<<<<<<") {
            ("<<<<<<<", ConflictMarkerKind::Start)
        } else if line.starts_with("|||||||") {
            ("|||||||", ConflictMarkerKind::Base)
        } else if line.starts_with("=======") {
            ("=======", ConflictMarkerKind::Separator)
        } else if line.starts_with(">>>>>>>") {
            (">>>>>>>", ConflictMarkerKind::End)
        } else {
            return None;
        };
        let rest = &line[marker.len()..];
        if rest.is_empty() || rest.chars().next().is_some_and(char::is_whitespace) {
            Some(kind)
        } else {
            None
        }
    }
}

/// One stray conflict marker line found in result text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrayConflictMarker {
    /// 0-based line index.
    pub line: usize,
    pub kind: ConflictMarkerKind,
    pub text: String,
}

/// Scans arbitrary lines for conflict-marker syntax.
pub fn scan_conflict_markers(lines: &[String]) -> Vec<StrayConflictMarker> {
    lines
        .iter()
        .enumerate()
        .filter_map(|(line, text)| {
            ConflictMarkerKind::from_line(text).map(|kind| StrayConflictMarker {
                line,
                kind,
                text: text.clone(),
            })
        })
        .collect()
}

/// Returns whether any conflict-marker line remains in `lines`.
pub fn has_stray_conflict_markers(lines: &[String]) -> bool {
    lines.iter().any(|line| ConflictMarkerKind::from_line(line).is_some())
}

/// A successfully parsed marker block from a conflicted result file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedConflictBlock {
    pub start_line: usize,
    /// Exclusive end line (one past the closing marker).
    pub end_line: usize,
    pub ours: Vec<String>,
    pub base: Vec<String>,
    pub has_base: bool,
    pub theirs: Vec<String>,
    pub marker_lines: Vec<String>,
}

/// Parse error for malformed conflict marker blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ConflictParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "conflict marker error at line {}: {}", self.line + 1, self.message)
    }
}

impl std::error::Error for ConflictParseError {}

/// Parses standard (`<<<<<<<`/`=======`/`>>>>>>>`) and `diff3`/`zdiff3`
/// (`|||||||` base section) conflict marker blocks.
pub fn parse_conflict_markers(
    lines: &[String],
) -> Result<Vec<ParsedConflictBlock>, ConflictParseError> {
    let mut blocks = Vec::new();
    let mut index = 0usize;
    while index < lines.len() {
        if ConflictMarkerKind::from_line(&lines[index]) != Some(ConflictMarkerKind::Start) {
            index += 1;
            continue;
        }
        let start_line = index;
        let mut ours = Vec::new();
        let mut base = Vec::new();
        let mut theirs = Vec::new();
        let mut has_base = false;
        let mut section = Section::Ours;
        index += 1;
        let mut end_line = None;
        while index < lines.len() {
            let marker = ConflictMarkerKind::from_line(&lines[index]);
            match (section, marker) {
                (Section::Ours, Some(ConflictMarkerKind::Base)) => {
                    has_base = true;
                    section = Section::Base;
                    index += 1;
                }
                (Section::Ours | Section::Base, Some(ConflictMarkerKind::Separator)) => {
                    section = Section::Theirs;
                    index += 1;
                }
                (Section::Theirs, Some(ConflictMarkerKind::End)) => {
                    end_line = Some(index + 1);
                    index += 1;
                    break;
                }
                (_, Some(ConflictMarkerKind::Start)) => {
                    return Err(ConflictParseError {
                        line: index,
                        message: String::from("nested conflict marker"),
                    });
                }
                (Section::Theirs, Some(ConflictMarkerKind::Base))
                | (Section::Theirs, Some(ConflictMarkerKind::Separator))
                | (Section::Base, Some(ConflictMarkerKind::Base))
                | (_, Some(ConflictMarkerKind::End)) => {
                    return Err(ConflictParseError {
                        line: index,
                        message: String::from("unexpected conflict marker"),
                    });
                }
                _ => {
                    match section {
                        Section::Ours => ours.push(lines[index].clone()),
                        Section::Base => base.push(lines[index].clone()),
                        Section::Theirs => theirs.push(lines[index].clone()),
                    }
                    index += 1;
                }
            }
        }
        let Some(end_line) = end_line else {
            return Err(ConflictParseError {
                line: start_line,
                message: String::from("unterminated conflict block"),
            });
        };
        blocks.push(ParsedConflictBlock {
            start_line,
            end_line,
            ours,
            base,
            has_base,
            theirs,
            marker_lines: lines[start_line..end_line].to_vec(),
        });
    }
    Ok(blocks)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Ours,
    Base,
    Theirs,
}
