//! Cached agent transcript render builders and final-response highlighting.
pub(crate) use super::agents_pane::AgentTranscriptRender;
use super::agents_pane::{
    TranscriptRowAction, TranscriptSegment, TranscriptSegmentKind, item_final_response_group,
    item_response_group, item_skipped, response_group_header_line, transcript_item_rows,
};
use super::*;

#[cfg(feature = "agents")]
pub(super) fn render_agent_transcript_uncached(
    app: &App,
    thread: &crate::app::AgentThreadUi,
    width: usize,
    item_hashes: &[u64],
    group_meta: &std::collections::BTreeMap<
        crate::app::ResponseGroupId,
        super::transcript_cache::ResponseGroupRenderMeta,
    >,
    item_cache: &mut super::transcript_cache::ItemRenderCache,
    used_keys: &mut Vec<super::transcript_cache::ItemCacheKey>,
) -> AgentTranscriptRender {
    let mut segments = Vec::new();
    let mut row_count = 0usize;
    let mut group_header_at = std::collections::BTreeMap::new();
    let mut final_response_at = std::collections::BTreeMap::new();
    let mut item_segments = std::collections::BTreeMap::new();
    let mut group_header_segments = std::collections::BTreeMap::new();
    for (item_index, item) in thread.transcript.iter().enumerate() {
        if item_skipped(app, item) {
            continue;
        }
        let response_group = item_response_group(thread, item);
        let final_response_group = item_final_response_group(item);
        if let Some(group) = response_group
            && !thread.transcript_raw
            && !group_header_segments.contains_key(&group)
        {
            let rubber_duck = matches!(
                item,
                crate::app::TranscriptItem::Message { nick, .. } if nick == "rubber-duck"
            );
            let line =
                response_group_header_line(thread, group, group_meta.get(&group), rubber_duck);
            group_header_at.insert(group, row_count);
            let segment_index = segments.len();
            group_header_segments.insert(group, segment_index);
            segments.push(TranscriptSegment {
                start: row_count,
                len: 1,
                kind: TranscriptSegmentKind::Header { line, group, rubber_duck },
                action: Some(TranscriptRowAction::ToggleCollapse(group)),
                highlight_final: false,
            });
            row_count += 1;
        }
        if !thread.transcript_raw
            && response_group.is_some_and(|group| thread.collapsed_response_groups.contains(&group))
        {
            continue;
        }
        if let Some(group) = final_response_group {
            final_response_at.entry(group).or_insert(row_count);
        }
        let item_hash = item_hashes.get(item_index).copied().unwrap_or_default();
        if let Some((rendered, action, highlight_final)) =
            transcript_item_rows(thread, item, item_hash, width, item_cache, used_keys)
        {
            let len = rendered.lines.len();
            let segment_index = segments.len();
            item_segments.insert(item_index, segment_index);
            segments.push(TranscriptSegment {
                start: row_count,
                len,
                kind: TranscriptSegmentKind::Rows { rendered, item_index },
                action,
                highlight_final,
            });
            row_count += len;
        }
    }
    let active_elapsed = thread.active_response_group.and_then(|group| {
        if thread.turn_metrics.contains_key(&group) {
            return None;
        }
        thread.turn_started_at.map(|started| (group, started))
    });
    AgentTranscriptRender {
        width,
        segments,
        row_count,
        group_header_at,
        final_response_at,
        item_segments,
        group_header_segments,
        active_elapsed,
    }
}

/// Paints one selected final-response row with readable text and full-width
/// selection background. Applied when a row is materialized so cached item
/// lines stay unmodified.
#[cfg(feature = "agents")]
pub(super) fn highlight_response_line(line: &mut Line<'static>, width: usize) {
    line.style = line.style.bg(theme::BG_SELECTION).fg(theme::FG_TEXT);
    for span in &mut line.spans {
        span.style = span.style.bg(theme::BG_SELECTION).fg(theme::FG_TEXT);
    }
    let padding = width.saturating_sub(line.width());
    if padding > 0 {
        line.spans.push(Span::styled(
            " ".repeat(padding),
            Style::default().fg(theme::FG_TEXT).bg(theme::BG_SELECTION),
        ));
    }
}
