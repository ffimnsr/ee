//! `[diff]` and `[merge]` configuration settings shared by the diff/merge UI.
//!
//! Raw TOML strings are resolved into typed settings here so workspace and
//! merge constructors stay free of string parsing and keep the schema
//! defaults documented in one place.

use ee_diff::{DiffAlgorithm, DiffOptions, WhitespaceMode};

use super::raw::{DiffToml, MergeToml};

/// Default `[diff] max_file_bytes` (5 MiB).
pub(crate) const DEFAULT_DIFF_MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
/// Default context lines shown around changed hunks.
pub(crate) const DEFAULT_DIFF_CONTEXT_LINES: usize = 3;

/// Preferred diff pane layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum DiffLayoutSetting {
    /// Side-by-side on wide terminals, unified on narrow ones.
    #[default]
    Auto,
    SideBySide,
    Unified,
}

impl DiffLayoutSetting {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            DiffLayoutSetting::Auto => "auto",
            DiffLayoutSetting::SideBySide => "side_by_side",
            DiffLayoutSetting::Unified => "unified",
        }
    }
}

/// Initial merge workspace layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum MergeLayoutSetting {
    #[default]
    ThreePlusOne,
    TwoPlusOne,
    Inline,
}

impl MergeLayoutSetting {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            MergeLayoutSetting::ThreePlusOne => "3+1",
            MergeLayoutSetting::TwoPlusOne => "2+1",
            MergeLayoutSetting::Inline => "inline",
        }
    }
}

/// Resolved `[diff]` settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiffSettings {
    pub layout: DiffLayoutSetting,
    pub algorithm: DiffAlgorithm,
    pub context_lines: usize,
    pub inline_diff: bool,
    pub whitespace: WhitespaceMode,
    pub sync_horizontal_scroll: bool,
    pub sidebar_open: bool,
    pub max_file_bytes: u64,
}

impl Default for DiffSettings {
    fn default() -> Self {
        Self {
            layout: DiffLayoutSetting::default(),
            algorithm: DiffAlgorithm::default(),
            context_lines: DEFAULT_DIFF_CONTEXT_LINES,
            inline_diff: true,
            whitespace: WhitespaceMode::default(),
            sync_horizontal_scroll: true,
            sidebar_open: true,
            max_file_bytes: DEFAULT_DIFF_MAX_FILE_BYTES,
        }
    }
}

impl DiffSettings {
    /// Builds the pure-engine options for this configuration.
    pub(crate) fn options(&self) -> DiffOptions {
        DiffOptions {
            algorithm: self.algorithm,
            whitespace: self.whitespace,
            context_lines: self.context_lines,
            inline_diff: self.inline_diff,
        }
    }

    pub(super) fn merge_toml(&mut self, patch: &DiffToml) {
        if let Some(value) = &patch.layout {
            match value.to_ascii_lowercase().as_str() {
                "auto" => self.layout = DiffLayoutSetting::Auto,
                "side_by_side" | "side-by-side" | "split" | "sidebyside" => {
                    self.layout = DiffLayoutSetting::SideBySide;
                }
                "unified" | "single" | "inline" => self.layout = DiffLayoutSetting::Unified,
                _ => eprintln!("ee: warning: unknown diff.layout `{value}`"),
            }
        }
        if let Some(value) = &patch.algorithm {
            match value.to_ascii_lowercase().as_str() {
                "histogram" => self.algorithm = DiffAlgorithm::Histogram,
                "patience" => self.algorithm = DiffAlgorithm::Patience,
                "myers" => self.algorithm = DiffAlgorithm::Myers,
                _ => eprintln!("ee: warning: unknown diff.algorithm `{value}`"),
            }
        }
        if let Some(value) = patch.context_lines {
            self.context_lines = value;
        }
        if let Some(value) = patch.inline_diff {
            self.inline_diff = value;
        }
        if let Some(value) = &patch.whitespace {
            match value.to_ascii_lowercase().as_str() {
                "exact" => self.whitespace = WhitespaceMode::Exact,
                "ignore_changes" | "ignore-changes" | "ignore" => {
                    self.whitespace = WhitespaceMode::IgnoreChanges;
                }
                "ignore_all" | "ignore-all" | "all" => self.whitespace = WhitespaceMode::IgnoreAll,
                _ => eprintln!("ee: warning: unknown diff.whitespace `{value}`"),
            }
        }
        if let Some(value) = patch.sync_horizontal_scroll {
            self.sync_horizontal_scroll = value;
        }
        if let Some(value) = patch.sidebar_open {
            self.sidebar_open = value;
        }
        if let Some(value) = patch.max_file_bytes {
            self.max_file_bytes = value;
        }
    }

    pub(super) fn to_toml(&self) -> DiffToml {
        DiffToml {
            layout: Some(String::from(self.layout.label())),
            algorithm: Some(String::from(match self.algorithm {
                DiffAlgorithm::Histogram => "histogram",
                DiffAlgorithm::Patience => "patience",
                DiffAlgorithm::Myers => "myers",
            })),
            context_lines: Some(self.context_lines),
            inline_diff: Some(self.inline_diff),
            whitespace: Some(String::from(match self.whitespace {
                WhitespaceMode::Exact => "exact",
                WhitespaceMode::IgnoreChanges => "ignore_changes",
                WhitespaceMode::IgnoreAll => "ignore_all",
            })),
            sync_horizontal_scroll: Some(self.sync_horizontal_scroll),
            sidebar_open: Some(self.sidebar_open),
            max_file_bytes: Some(self.max_file_bytes),
        }
    }
}

/// Resolved `[merge]` settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MergeSettings {
    pub layout: MergeLayoutSetting,
    pub show_base: bool,
    pub auto_advance_conflict: bool,
    pub guard_conflict_markers: bool,
}

impl Default for MergeSettings {
    fn default() -> Self {
        Self {
            layout: MergeLayoutSetting::default(),
            show_base: true,
            auto_advance_conflict: false,
            guard_conflict_markers: true,
        }
    }
}

impl MergeSettings {
    pub(super) fn merge_toml(&mut self, patch: &MergeToml) {
        if let Some(value) = &patch.layout {
            match value.to_ascii_lowercase().as_str() {
                "3+1" | "three_plus_one" | "three-plus-one" | "stacked" => {
                    self.layout = MergeLayoutSetting::ThreePlusOne;
                }
                "2+1" | "two_plus_one" | "two-plus-one" => {
                    self.layout = MergeLayoutSetting::TwoPlusOne;
                }
                "inline" | "lens" | "conflict_lens" | "conflict-lens" => {
                    self.layout = MergeLayoutSetting::Inline;
                }
                _ => eprintln!("ee: warning: unknown merge.layout `{value}`"),
            }
        }
        if let Some(value) = patch.show_base {
            self.show_base = value;
        }
        if let Some(value) = patch.auto_advance_conflict {
            self.auto_advance_conflict = value;
        }
        if let Some(value) = patch.guard_conflict_markers {
            self.guard_conflict_markers = value;
        }
    }

    pub(super) fn to_toml(&self) -> MergeToml {
        MergeToml {
            layout: Some(String::from(self.layout.label())),
            show_base: Some(self.show_base),
            auto_advance_conflict: Some(self.auto_advance_conflict),
            guard_conflict_markers: Some(self.guard_conflict_markers),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::raw::EeToml;
    use crate::config::{ConfigLayerKind, EditorSettings};

    #[test]
    fn diff_and_merge_defaults_are_stable() {
        let settings = EditorSettings::default();
        assert_eq!(settings.diff.layout, DiffLayoutSetting::Auto);
        assert_eq!(settings.diff.algorithm, DiffAlgorithm::Histogram);
        assert_eq!(settings.diff.context_lines, 3);
        assert!(settings.diff.inline_diff);
        assert_eq!(settings.diff.whitespace, WhitespaceMode::Exact);
        assert!(settings.diff.sync_horizontal_scroll);
        assert!(settings.diff.sidebar_open);
        assert_eq!(settings.diff.max_file_bytes, 5 * 1024 * 1024);
        assert_eq!(settings.merge.layout, MergeLayoutSetting::ThreePlusOne);
        assert!(settings.merge.show_base);
        assert!(!settings.merge.auto_advance_conflict);
        assert!(settings.merge.guard_conflict_markers);
    }

    #[test]
    fn diff_and_merge_toml_roundtrip() {
        let raw: EeToml = toml::from_str(
            r#"
[diff]
layout = "unified"
algorithm = "patience"
context_lines = 7
inline_diff = false
whitespace = "ignore_all"
sync_horizontal_scroll = false
sidebar_open = false
max_file_bytes = 1048576

[merge]
layout = "2+1"
show_base = false
auto_advance_conflict = true
guard_conflict_markers = false
"#,
        )
        .unwrap();
        let mut settings = EditorSettings::default();
        settings.merge_toml(&raw, ConfigLayerKind::UserXdg);
        assert_eq!(settings.diff.layout, DiffLayoutSetting::Unified);
        assert_eq!(settings.diff.algorithm, DiffAlgorithm::Patience);
        assert_eq!(settings.diff.context_lines, 7);
        assert!(!settings.diff.inline_diff);
        assert_eq!(settings.diff.whitespace, WhitespaceMode::IgnoreAll);
        assert!(!settings.diff.sync_horizontal_scroll);
        assert!(!settings.diff.sidebar_open);
        assert_eq!(settings.diff.max_file_bytes, 1_048_576);
        assert_eq!(settings.merge.layout, MergeLayoutSetting::TwoPlusOne);
        assert!(!settings.merge.show_base);
        assert!(settings.merge.auto_advance_conflict);
        assert!(!settings.merge.guard_conflict_markers);
        let rendered = settings.diff.to_toml();
        assert_eq!(rendered.layout.as_deref(), Some("unified"));
        assert_eq!(rendered.max_file_bytes, Some(1_048_576));
        let merge_rendered = settings.merge.to_toml();
        assert_eq!(merge_rendered.layout.as_deref(), Some("2+1"));
    }

    #[test]
    fn diff_options_reflect_settings() {
        let settings = DiffSettings {
            algorithm: DiffAlgorithm::Myers,
            whitespace: WhitespaceMode::IgnoreChanges,
            context_lines: 1,
            inline_diff: false,
            ..DiffSettings::default()
        };
        let options = settings.options();
        assert_eq!(options.algorithm, DiffAlgorithm::Myers);
        assert_eq!(options.whitespace, WhitespaceMode::IgnoreChanges);
        assert_eq!(options.context_lines, 1);
        assert!(!options.inline_diff);
    }
}
