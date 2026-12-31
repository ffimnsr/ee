//! `impl VlfStore` methods: read.
use super::*;

impl VlfStore {
    pub(super) fn read_with_seam(&self, range: ByteRange) -> io::Result<SeamResult> {
        let token = self.pager.current_generation();
        self.read_with_seam_token(range, token)
    }

    pub(super) fn read_with_seam_token(
        &self,
        range: ByteRange,
        token: CancelGeneration,
    ) -> io::Result<SeamResult> {
        // Check decoded cache first. A hit only serves when the cached decode
        // fully covers the requested range: the cache is keyed by range start,
        // so a later wider request must not see a truncated seam (the render
        // path depends on exact-range reads).
        if let Some((text, decoded_range)) = self.decoded_cache.borrow_mut().get(range.start.0) {
            if decoded_range.start.0 <= range.start.0 && decoded_range.end.0 >= range.end.0 {
                return Ok(SeamResult { text, original_range: range, decoded_range });
            }
        }

        let file_size = self.pager.file_size();
        let expanded_start = range.start.0.saturating_sub(UTF8_SEAM_SLACK);
        let expanded_end = (range.end.0 + UTF8_SEAM_SLACK).min(file_size);

        let page_bytes = self.pager.read_at(ByteRange::new(expanded_start, expanded_end), token)?;
        self.record_pager_read(expanded_end - expanded_start);
        let raw = page_bytes.as_bytes();

        // Offsets within `raw`.
        let req_start = (range.start.0 - expanded_start) as usize;
        let req_end = ((range.end.0 - expanded_start) as usize).min(raw.len());

        // Walk backward from req_start past any continuation bytes to find the
        // nearest codepoint start ≤ req_start.
        let mut actual_start = req_start;
        while actual_start > 0 && is_utf8_continuation(raw[actual_start]) {
            actual_start -= 1;
        }

        // Walk forward from req_end past any trailing continuation bytes to
        // include the full last codepoint.
        let mut actual_end = req_end;
        while actual_end < raw.len() && is_utf8_continuation(raw[actual_end]) {
            actual_end += 1;
        }

        let text = String::from_utf8_lossy(&raw[actual_start..actual_end]).into_owned();
        let decoded_range = ByteRange::new(
            expanded_start + actual_start as u64,
            expanded_start + actual_end as u64,
        );

        // Determine cache priority from the active viewport.
        let priority = {
            let vp = self.viewport.borrow();
            let batch = vp.batch_size;
            let overscan_start = vp.window_start.0.saturating_sub(batch);
            let overscan_end = vp.window_end.0.saturating_add(batch).min(file_size);
            if decoded_range.start.0 < vp.window_end.0 && decoded_range.end.0 > vp.window_start.0 {
                PagePriority::Viewport
            } else if decoded_range.start.0 < overscan_end && decoded_range.end.0 > overscan_start {
                PagePriority::Overscan
            } else {
                PagePriority::Background
            }
        };

        self.decoded_cache.borrow_mut().put(range.start.0, text.clone(), decoded_range, priority);
        self.update_peak_stats();

        Ok(SeamResult { text, original_range: range, decoded_range })
    }

    pub(super) fn read_raw_range_token(
        &self,
        range: ByteRange,
        token: CancelGeneration,
    ) -> io::Result<Vec<u8>> {
        let file_size = self.pager.file_size();
        if range.end.0 > file_size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("read end {} exceeds file_size {}", range.end.0, file_size),
            ));
        }

        let total_len = range.end.0.saturating_sub(range.start.0);
        if total_len == 0 {
            return Ok(Vec::new());
        }

        let chunk_cap = self.pager.max_read_size();
        if chunk_cap == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "max_read_size must be greater than zero",
            ));
        }

        let mut bytes = Vec::with_capacity(total_len as usize);
        let mut pos = range.start.0;
        while pos < range.end.0 {
            let end = pos.saturating_add(chunk_cap).min(range.end.0);
            let chunk = self.pager.read_at(ByteRange::new(pos, end), token)?;
            self.record_pager_read(end - pos);
            bytes.extend_from_slice(chunk.as_bytes());
            pos = end;
        }

        Ok(bytes)
    }

    /// Walk the page index to count lines before `byte_offset`, loading the
    /// relevant page if needed.
    pub(super) fn byte_to_line_internal(&self, offset: u64) -> Option<LogicalLine> {
        // O(log pages): page via the BTreeMap, lines before it via the
        // cumulative prefix (contiguous scanned run only — the same page
        // visibility the old linear walk had).
        let index = self.index.borrow();
        let page = index.page_at_byte(offset)?;
        let acc_lines = index.cum_lines_before(page.file_range.start.0)?;
        let fr = page.file_range;
        drop(index);

        let token = self.pager.current_generation();
        let pb = self.pager.read_at(fr, token).ok()?;
        let bytes = pb.as_bytes();
        let count_end = (offset - fr.start.0).min(bytes.len() as u64) as usize;
        let nl_count = bytecount::count(&bytes[..count_end], b'\n') as u64;
        Some(LogicalLine(acc_lines + nl_count))
    }

    /// Resolve line → byte using page index + sub-page decode.
    pub(super) fn line_to_byte_internal(&self, line: u64) -> LineLookup {
        // Fast path: line 0 always starts at byte 0 for non-empty files.
        if line == 0 && self.pager.file_size() > 0 {
            return LineLookup::Exact(ByteOffset(0));
        }

        // Consecutive-lookup fast path: renders resolve ascending lines two
        // per visual row inside one page. Counting the page from byte 0 per
        // lookup would be O(page) per line (~1 MiB scans per rendered row);
        // resume from the previously resolved line start instead, forwarding
        // across pages when the window spans page boundaries.
        let cursor_opt = {
            let cursor = self.base_line_cursor.borrow();
            *cursor
        };
        if let Some((cursor_line, cursor_byte)) = cursor_opt {
            if line == cursor_line {
                // The cursor already resolved this exact line (the facade's
                // (line, line+1) pair re-queries the previous row's end).
                return LineLookup::Exact(ByteOffset(cursor_byte));
            }
            let ahead = line.saturating_sub(cursor_line);
            if ahead > 0 && ahead <= 4096 {
                if let Some(found) = self.count_forward_from(cursor_byte, ahead) {
                    *self.base_line_cursor.borrow_mut() = Some((line, found.0));
                    return LineLookup::Exact(found);
                }
            }
            let behind = cursor_line.saturating_sub(line);
            if behind > 0 && behind <= 4096 {
                if let Some(found) = self.count_backward_from(cursor_byte, behind) {
                    *self.base_line_cursor.borrow_mut() = Some((line, found.0));
                    return LineLookup::Exact(found);
                }
            }
        }

        // Phase 1: find the page and its line base, under borrow.
        let phase1 = {
            let index = self.index.borrow();
            match index.find_page_for_line(line) {
                Err(LineLookup::Pending) => {
                    // Exact lookup failed; fall back to linear interpolation so
                    // goto-line has an immediate approximate position to jump to
                    // while background indexing continues.
                    return match index.approximate_byte_for_line(line) {
                        Some(approx) => LineLookup::Approximate(approx),
                        None => LineLookup::Pending,
                    };
                }
                Err(lookup) => return lookup,
                Ok(loc) => (loc.page.file_range, loc.lines_before_page),
            }
        };
        let (fr, lines_before) = phase1;

        let line_within_page = line - lines_before;
        if line_within_page == 0 {
            *self.base_line_cursor.borrow_mut() = Some((line, fr.start.0));
            return LineLookup::Exact(fr.start);
        }

        // Phase 2: load page bytes and count newlines to find the exact offset.
        let token = self.pager.current_generation();
        let result = match self.pager.read_at(fr, token) {
            Err(_) => LineLookup::Pending,
            Ok(pb) => {
                let bytes = pb.as_bytes();
                // Sniff `\r` line endings while the page is in hand; a lone
                // `\r` invalidates the unedited overlay fast path beyond this
                // point.
                self.mark_crlf_state(bytes);
                if let Some(i) =
                    memchr::memchr_iter(b'\n', bytes).nth((line_within_page - 1) as usize)
                {
                    let found = ByteOffset(fr.start.0 + i as u64 + 1);
                    // Update the resume cursor on this early return:
                    // the trailing cursor write below is unreachable
                    // here, and without it every lookup re-scans the
                    // page from byte 0 (O(page) per rendered line).
                    *self.base_line_cursor.borrow_mut() = Some((line, found.0));
                    return LineLookup::Exact(found);
                }
                // Descriptor claimed more newlines than bytes contain.
                LineLookup::OutOfRange
            }
        };
        if let LineLookup::Exact(byte) = result {
            *self.base_line_cursor.borrow_mut() = Some((line, byte.0));
        }
        result
    }

    /// Count `ahead` line endings forward from `start_byte`, returning the
    /// byte right after the last counted ending. Stops at the file end
    /// (returns `None`) when the count cannot be satisfied.
    fn count_forward_from(&self, start_byte: u64, ahead: u64) -> Option<ByteOffset> {
        let file_size = self.pager.file_size();
        let mut pos = start_byte;
        let mut remaining = ahead;
        while pos < file_size {
            let index = self.index.borrow();
            let page = index.page_at_byte(pos)?;
            if page.scan_state != crate::vlf::page_index::ScanState::Scanned {
                return None;
            }
            let fr = page.file_range;
            let token = self.pager.current_generation();
            let pb = self.pager.read_at(fr, token).ok()?;
            let bytes = pb.as_bytes();
            let rel = (pos - fr.start.0) as usize;
            let slice = &bytes[rel..];
            for offset in memchr::memchr_iter(b'\n', slice) {
                remaining -= 1;
                if remaining == 0 {
                    let i = rel + offset;
                    let found = ByteOffset(fr.start.0 + i as u64 + 1);
                    // Only the resume-point-to-end slice is fresh evidence:
                    // earlier bytes were already judged by prior lookups.
                    // (Marking `bytes[..i + 1]` made every lookup O(position
                    // in page) — multi-hundred-KB scans per rendered line.)
                    self.mark_crlf_state(&bytes[rel..i + 1]);
                    return Some(found);
                }
            }
            // Page crossed with the target still ahead: judge the whole page
            // (the next scan resumes inside a fresh page).
            if remaining > 0 {
                self.mark_crlf_state(bytes);
            }
            pos = fr.end.0;
        }
        None
    }

    /// Count `behind` line starts backward from `start_byte` (which is itself
    /// the start byte of `cursor_line`, right after the previous `\n`),
    /// returning the start byte of `cursor_line - behind`.
    fn count_backward_from(&self, start_byte: u64, behind: u64) -> Option<ByteOffset> {
        if start_byte == 0 || behind == 0 {
            return None;
        }
        // `start_byte` sits immediately after the `\n` ending `cursor_line - 1`.
        // Walking `behind` lines back means finding the `(behind + 1)`-th `\n`
        // before `start_byte` (whose following byte is the target line start),
        // or hitting byte 0 once we have crossed `behind` newlines.
        let mut pos = start_byte;
        let mut need_newlines = behind + 1;
        while pos > 0 {
            let query_byte = pos - 1;
            let fr = {
                let index = self.index.borrow();
                let page = index.page_at_byte(query_byte)?;
                if page.scan_state != crate::vlf::page_index::ScanState::Scanned {
                    return None;
                }
                page.file_range
            };
            let token = self.pager.current_generation();
            let pb = self.pager.read_at(fr, token).ok()?;
            let bytes = pb.as_bytes();
            let end_rel = (pos - fr.start.0).min(bytes.len() as u64) as usize;
            let slice = &bytes[..end_rel];
            if pos == start_byte && slice.last() != Some(&b'\n') {
                return None;
            }
            for offset in memchr::memrchr_iter(b'\n', slice) {
                need_newlines -= 1;
                if need_newlines == 0 {
                    let found = fr.start.0 + offset as u64 + 1;
                    self.mark_crlf_state(&bytes[offset..end_rel]);
                    return Some(ByteOffset(found));
                }
            }
            self.mark_crlf_state(slice);
            pos = fr.start.0;
        }
        if need_newlines == 1 {
            // Reached byte 0 after crossing `behind` newlines -> line 0 starts at byte 0.
            Some(ByteOffset(0))
        } else {
            None
        }
    }
}
