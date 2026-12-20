//! Bounded terminal output retention and structured output snapshots.

use std::collections::VecDeque;
use std::time::Instant;

use tokio::sync::watch;

/// Origin of one retained terminal-output chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalOutputStream {
    Stdout,
    Stderr,
}

/// One retained terminal-output chunk. Sequence numbers are per terminal and
/// strictly increase in observed reader-write order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalOutputChunk {
    pub(crate) sequence: u64,
    pub(crate) stream: TerminalOutputStream,
    pub(crate) text: String,
}

/// Structured terminal-output view for MCP callers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalOutputSnapshot {
    /// ACP-compatible combined output; structured callers should use `chunks`.
    pub(crate) combined_output: String,
    pub(crate) chunks: Vec<TerminalOutputChunk>,
    pub(crate) total_bytes: u64,
    pub(crate) truncated: bool,
    pub(crate) output_revision: u64,
    pub(crate) exit_status: Option<ee_agent_protocol::TerminalExitStatus>,
    pub(crate) running: bool,
    pub(crate) elapsed_ms: u64,
}

#[derive(Debug)]
struct RetainedOutputChunk {
    sequence: u64,
    stream: TerminalOutputStream,
    bytes: Vec<u8>,
}

/// Byte-bounded terminal output: preserves stdout/stderr chunk boundaries and
/// truncates oldest output from the front at UTF-8 character boundaries.
///
/// The buffer also carries the shared per-terminal last-activity timestamp,
/// monotonic output revision, and activity notification channel so readers,
/// screen updates, input, and exit transitions wake `wait_activity` waiters.
#[derive(Debug)]
pub(crate) struct BoundedOutput {
    chunks: VecDeque<RetainedOutputChunk>,
    retained_bytes: usize,
    total: u64,
    truncated: bool,
    cap: usize,
    next_sequence: u64,
    revision: u64,
    last_activity_at: Instant,
    activity_tx: watch::Sender<u64>,
}

impl BoundedOutput {
    /// Creates an empty buffer with `cap` max retained bytes.
    #[must_use]
    pub(crate) fn new(cap: usize) -> Self {
        let (activity_tx, _) = watch::channel(0);
        Self {
            chunks: VecDeque::new(),
            retained_bytes: 0,
            total: 0,
            truncated: false,
            cap,
            next_sequence: 1,
            revision: 0,
            last_activity_at: Instant::now(),
            activity_tx,
        }
    }

    /// Appends one stream-tagged chunk, enforcing the shared byte cap.
    pub(crate) fn push(&mut self, stream: TerminalOutputStream, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }

        self.total += chunk.len() as u64;
        self.chunks.push_back(RetainedOutputChunk {
            sequence: self.next_sequence,
            stream,
            bytes: chunk.to_vec(),
        });
        self.next_sequence = self.next_sequence.saturating_add(1);
        self.retained_bytes += chunk.len();
        self.truncate_to_cap();
        self.revision = self.revision.saturating_add(1);
        self.touch();
    }

    fn truncate_to_cap(&mut self) {
        while self.retained_bytes > self.cap {
            let required = self.retained_bytes - self.cap;
            let front = self.chunks.front_mut().expect("retained output must have a chunk");
            let mut cut = required.min(front.bytes.len());
            // Advance to a UTF-8 char boundary so retained combined output
            // remains valid when the source stream is UTF-8.
            while cut < front.bytes.len() && front.bytes[cut] & 0xC0 == 0x80 {
                cut += 1;
            }
            front.bytes.drain(..cut);
            self.retained_bytes -= cut;
            self.truncated = true;
            if front.bytes.is_empty() {
                self.chunks.pop_front();
            }
        }
    }

    /// Retained output tail without materializing the full combined text.
    #[must_use]
    pub(crate) fn tail_string(&self, max_bytes: usize) -> String {
        if max_bytes == 0 {
            return tail_at_char_boundary("", 0);
        }
        let wanted = max_bytes.saturating_add(4);
        let mut pieces: Vec<&[u8]> = Vec::new();
        let mut collected = 0usize;
        for chunk in self.chunks.iter().rev() {
            if collected >= wanted {
                break;
            }
            let take = chunk.bytes.len().min(wanted - collected);
            let start = chunk.bytes.len() - take;
            let slice = &chunk.bytes[start..];
            pieces.push(slice);
            collected += slice.len();
        }
        let mut bytes = Vec::with_capacity(collected);
        for piece in pieces.into_iter().rev() {
            bytes.extend_from_slice(piece);
        }
        let mut start = 0usize;
        while start < bytes.len() && bytes[start] & 0xC0 == 0x80 {
            start += 1;
        }
        let text = String::from_utf8_lossy(&bytes[start..]);
        tail_at_char_boundary(&text, max_bytes)
    }

    /// Retained output as ACP-compatible combined lossy text.
    #[must_use]
    pub(crate) fn as_string(&self) -> String {
        let mut bytes = Vec::with_capacity(self.retained_bytes);
        for chunk in &self.chunks {
            bytes.extend_from_slice(&chunk.bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[must_use]
    pub(super) fn chunks(&self) -> Vec<TerminalOutputChunk> {
        let total = self.chunks.len();
        let mut chunks = Vec::with_capacity(total);
        let mut carry = Vec::new();
        for (index, chunk) in self.chunks.iter().enumerate() {
            let mut bytes = std::mem::take(&mut carry);
            bytes.extend_from_slice(&chunk.bytes);
            let is_last = index + 1 == total;
            let split =
                if is_last { bytes.len() } else { bytes.len() - incomplete_utf8_tail_len(&bytes) };
            if split < bytes.len() {
                carry = bytes[split..].to_vec();
            }
            chunks.push(TerminalOutputChunk {
                sequence: chunk.sequence,
                stream: chunk.stream,
                text: String::from_utf8_lossy(&bytes[..split]).into_owned(),
            });
        }
        chunks
    }

    /// Whether any bytes were dropped by the cap.
    #[must_use]
    pub(crate) fn truncated(&self) -> bool {
        self.truncated
    }

    /// Total bytes ever pushed.
    #[must_use]
    pub(crate) fn total(&self) -> u64 {
        self.total
    }

    /// Monotonic raw-output revision (one increment per pushed chunk).
    #[must_use]
    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// Timestamp of the most recent output/input/screen activity.
    #[must_use]
    pub(crate) fn last_activity_at(&self) -> Instant {
        self.last_activity_at
    }

    /// Subscribes to activity notifications for waiters.
    #[must_use]
    pub(crate) fn subscribe_activity(&self) -> watch::Receiver<u64> {
        self.activity_tx.subscribe()
    }

    /// Records activity without changing retained raw output.
    pub(crate) fn touch(&mut self) {
        self.last_activity_at = Instant::now();
        self.activity_tx.send_modify(|revision| *revision = revision.saturating_add(1));
    }
}

fn incomplete_utf8_tail_len(bytes: &[u8]) -> usize {
    let scan = bytes.len().min(3);
    for tail_len in 1..=scan {
        let start = bytes.len() - tail_len;
        let lead = bytes[start];
        let width = match lead {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => continue,
        };
        if width <= tail_len {
            continue;
        }
        let rest = &bytes[start + 1..];
        if !rest.iter().all(|&byte| byte & 0xC0 == 0x80) {
            continue;
        }
        let second_valid = match (lead, rest.first().copied()) {
            (0xE0, Some(second)) => (0xA0..=0xBF).contains(&second),
            (0xED, Some(second)) => (0x80..=0x9F).contains(&second),
            (0xF0, Some(second)) => (0x90..=0xBF).contains(&second),
            (0xF4, Some(second)) => (0x80..=0x8F).contains(&second),
            _ => true,
        };
        if second_valid {
            return tail_len;
        }
    }
    0
}

pub(super) fn tail_at_char_boundary(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut start = text.len().saturating_sub(max_bytes);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    format!("[tail]\n{}", &text[start..])
}
