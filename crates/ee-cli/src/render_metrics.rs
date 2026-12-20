/// Lightweight counters for render-path observability.
///
/// Counters are tracked per-session and are intended for:
/// - regression tests (asserting render_invalidation_count stays bounded)
/// - performance budget tests (render_count × per-frame deadline)
///
/// All methods are `#[inline]` so the cost in release builds is negligible.
#[derive(Debug, Default, Clone)]
pub(crate) struct RenderMetrics {
    /// Total number of completed `terminal.draw()` calls.
    pub(crate) render_count: u64,
}

impl RenderMetrics {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Record one completed render frame.
    #[inline]
    pub(crate) fn record_render(&mut self) {
        self.render_count += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_count_starts_at_zero() {
        let m = RenderMetrics::new();
        assert_eq!(m.render_count, 0);
    }

    #[test]
    fn record_render_increments_count() {
        let mut m = RenderMetrics::new();
        m.record_render();
        m.record_render();
        assert_eq!(m.render_count, 2);
    }
}
