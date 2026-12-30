//! Line-ending and buffer-line helpers shared by the diff and merge engines.

/// Line ending used when joining logical lines back into text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LineEnding {
    #[default]
    Lf,
    CrLf,
    Cr,
}

impl LineEnding {
    /// Wire/string representation of this line ending.
    pub const fn as_str(self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::CrLf => "\r\n",
            LineEnding::Cr => "\r",
        }
    }
}

/// Detect the dominant line ending in `text`; defaults to LF for single-line input.
pub fn detect_line_ending(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\r' {
            if bytes.get(index + 1) == Some(&b'\n') {
                return LineEnding::CrLf;
            }
            if !bytes.contains(&b'\n') {
                return LineEnding::Cr;
            }
        } else if *byte == b'\n' {
            return LineEnding::Lf;
        }
    }
    LineEnding::Lf
}

/// Split text into logical buffer lines, preserving the trailing empty line for
/// a file ending in a newline and stripping `\r` from CRLF endings.
///
/// An empty document yields zero lines; the buffer/editor model treats it as
/// having no rows rather than one empty row.
pub fn split_text_lines(text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    split_frontend_lines(text)
}

/// Frontend line model used for blobs and buffers: split on `\n`, drop a
/// trailing `\r`, and keep the trailing empty line a final newline produces.
pub(crate) fn split_frontend_lines(text: &str) -> Vec<String> {
    text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line).to_owned()).collect()
}

/// Join logical lines with `ending`, preserving a trailing empty line so file
/// terminator status survives round-trips.
pub fn join_lines(lines: &[String], ending: LineEnding) -> String {
    lines.join(ending.as_str())
}
