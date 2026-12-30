use ratatui::style::Color;

pub(crate) mod ui {
    use super::Color;

    pub(crate) const BG_APP: Color = Color::Rgb(22, 24, 31);
    pub(crate) const BG_CHROME: Color = Color::Rgb(30, 32, 39);
    pub(crate) const BG_CHROME_ALT: Color = Color::Rgb(24, 25, 38);
    pub(crate) const BG_STATUS: Color = Color::Rgb(49, 54, 68);
    #[cfg(feature = "agents")]
    pub(crate) const BG_AGENT_STATUS: Color = Color::Rgb(42, 48, 65);
    pub(crate) const BG_CURSOR_LINE: Color = Color::Rgb(35, 38, 50);
    pub(crate) const BG_SELECTION: Color = Color::Rgb(68, 71, 90);
    pub(crate) const BG_COLOR_COLUMN: Color = Color::Rgb(55, 35, 35);
    pub(crate) const BG_FIND: Color = Color::Rgb(250, 179, 135);
    pub(crate) const BG_ANNOTATION: Color = Color::Rgb(43, 82, 74);
    pub(crate) const BG_SWIFT_LABEL: Color = Color::Rgb(245, 194, 231);
    pub(crate) const BG_OVERLAY_SHADOW: Color = Color::Rgb(8, 10, 15);
    pub(crate) const BG_PICKER: Color = Color::Rgb(16, 18, 24);
    pub(crate) const BG_PICKER_QUERY: Color = Color::Rgb(19, 22, 30);
    pub(crate) const BG_PICKER_RESULTS: Color = Color::Rgb(14, 16, 22);
    pub(crate) const BG_PICKER_ROW_ALT: Color = Color::Rgb(18, 20, 28);

    // Diff viewer backgrounds: subtle tints over BG_APP so backend syntax
    // foregrounds remain readable.
    pub(crate) const BG_DIFF_ADD: Color = Color::Rgb(27, 43, 35);
    pub(crate) const BG_DIFF_ADD_WORD: Color = Color::Rgb(33, 58, 44);
    pub(crate) const BG_DIFF_DEL: Color = Color::Rgb(49, 29, 35);
    pub(crate) const BG_DIFF_DEL_WORD: Color = Color::Rgb(69, 37, 45);
    pub(crate) const BG_DIFF_MOD: Color = Color::Rgb(45, 42, 29);
    pub(crate) const BG_DIFF_FILLER: Color = Color::Rgb(27, 29, 37);
    pub(crate) const BG_DIFF_FOLD: Color = Color::Rgb(34, 38, 51);

    // Merge panes and conflict banners.
    pub(crate) const BG_MERGE_OURS: Color = Color::Rgb(27, 38, 55);
    pub(crate) const BG_MERGE_BASE: Color = Color::Rgb(42, 36, 49);
    pub(crate) const BG_MERGE_THEIRS: Color = Color::Rgb(51, 34, 41);
    pub(crate) const BG_MERGE_CONFLICT: Color = Color::Rgb(62, 32, 35);
    pub(crate) const BG_MERGE_RESOLVED: Color = Color::Rgb(28, 47, 38);
    pub(crate) const BG_MERGE_RESULT: Color = Color::Rgb(26, 37, 32);

    pub(crate) const BORDER_MUTED: Color = Color::Rgb(88, 91, 112);
    pub(crate) const BORDER_PICKER: Color = Color::Rgb(94, 196, 214);
    pub(crate) const BORDER_PICKER_QUERY: Color = Color::Rgb(59, 66, 86);
    pub(crate) const BORDER_PICKER_RESULTS: Color = Color::Rgb(48, 54, 72);

    pub(crate) const FG_MUTED: Color = Color::Rgb(166, 173, 200);
    pub(crate) const FG_TEXT: Color = Color::Rgb(205, 214, 244);
    pub(crate) const FG_DIM: Color = Color::Rgb(148, 156, 187);
    pub(crate) const FG_KEY: Color = Color::Rgb(137, 220, 235);
    pub(crate) const FG_TAB_INACTIVE: Color = Color::Rgb(186, 194, 222);
    pub(crate) const FG_BUFFER: Color = Color::Rgb(213, 216, 224);
    pub(crate) const FG_STATUS_FILE: Color = Color::Rgb(238, 238, 238);
    pub(crate) const FG_STATUS_FLAG: Color = Color::Rgb(100, 120, 150);
    #[cfg(feature = "agents")]
    pub(crate) const FG_AGENT_STATUS: Color = Color::Rgb(230, 233, 240);
    pub(crate) const FG_SUCCESS: Color = Color::Rgb(166, 227, 161);
    pub(crate) const FG_WARNING: Color = Color::Rgb(250, 179, 135);
    pub(crate) const FG_ERROR: Color = Color::Rgb(243, 139, 168);
    pub(crate) const FG_INFO: Color = Color::Rgb(137, 180, 250);
    pub(crate) const FG_MARKER_HINT: Color = Color::Rgb(166, 227, 161);
    pub(crate) const FG_INVERTED: Color = Color::Rgb(11, 14, 20);
    pub(crate) const FG_SUBTLE: Color = Color::Rgb(70, 80, 100);
    pub(crate) const FG_TILDE: Color = Color::Rgb(65, 72, 95);
    /// Indent-guide rule: dimmer than the tilde fill so deep nesting stays calm.
    pub(crate) const FG_INDENT_GUIDE: Color = Color::Rgb(56, 62, 80);
    pub(crate) const FG_FOLD: Color = Color::Rgb(100, 130, 160);
    pub(crate) const FG_GUTTER_DIM: Color = Color::Rgb(90, 100, 125);
    pub(crate) const FG_LOADING: Color = Color::Rgb(90, 95, 115);
    pub(crate) const FG_EMPTY: Color = Color::DarkGray;
    pub(crate) const FG_PICKER_TITLE: Color = Color::Rgb(232, 236, 241);
    pub(crate) const FG_PICKER_SUBTLE: Color = Color::Rgb(116, 126, 147);
    pub(crate) const FG_PICKER_COUNT: Color = Color::Rgb(158, 167, 188);
    pub(crate) const FG_PICKER_PLACEHOLDER: Color = Color::Rgb(94, 104, 126);
    pub(crate) const FG_PICKER_QUERY: Color = Color::Rgb(224, 228, 235);
    pub(crate) const FG_PICKER_EMPTY: Color = Color::Rgb(112, 121, 144);
    pub(crate) const FG_PICKER_INDEX: Color = Color::Rgb(92, 102, 124);
    pub(crate) const FG_PICKER_FOOTER: Color = Color::Rgb(121, 130, 151);

    #[cfg(test)]
    mod diff_contrast_tests {
        use super::*;
        use crate::theme::syntax;

        fn contrast_ratio(foreground: Color, background: Color) -> f64 {
            let lighter = relative_luminance(foreground);
            let darker = relative_luminance(background);
            (lighter.max(darker) + 0.05) / (lighter.min(darker) + 0.05)
        }

        fn relative_luminance(color: Color) -> f64 {
            let Color::Rgb(red, green, blue) = color else {
                panic!("diff/merge colors must be RGB");
            };
            let channel = |value: u8| {
                let value = f64::from(value) / 255.0;
                if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * channel(red) + 0.7152 * channel(green) + 0.0722 * channel(blue)
        }

        fn diff_merge_backgrounds() -> [(&'static str, Color); 13] {
            [
                ("BG_DIFF_ADD", BG_DIFF_ADD),
                ("BG_DIFF_ADD_WORD", BG_DIFF_ADD_WORD),
                ("BG_DIFF_DEL", BG_DIFF_DEL),
                ("BG_DIFF_DEL_WORD", BG_DIFF_DEL_WORD),
                ("BG_DIFF_MOD", BG_DIFF_MOD),
                ("BG_DIFF_FILLER", BG_DIFF_FILLER),
                ("BG_DIFF_FOLD", BG_DIFF_FOLD),
                ("BG_MERGE_OURS", BG_MERGE_OURS),
                ("BG_MERGE_BASE", BG_MERGE_BASE),
                ("BG_MERGE_THEIRS", BG_MERGE_THEIRS),
                ("BG_MERGE_CONFLICT", BG_MERGE_CONFLICT),
                ("BG_MERGE_RESOLVED", BG_MERGE_RESOLVED),
                ("BG_MERGE_RESULT", BG_MERGE_RESULT),
            ]
        }

        fn syntax_foregrounds() -> [(&'static str, Color); 11] {
            [
                ("comment", syntax::FG_COMMENT),
                ("string", syntax::FG_STRING),
                ("number", syntax::FG_NUMBER),
                ("keyword", syntax::FG_KEYWORD),
                ("function", syntax::FG_FUNCTION),
                ("type", syntax::FG_TYPE),
                ("variable", syntax::FG_VARIABLE),
                ("tag", syntax::FG_TAG_OPERATOR),
                ("punctuation", syntax::FG_PUNCTUATION),
                ("invalid", syntax::FG_INVALID),
                ("heading", syntax::FG_HEADING),
            ]
        }

        #[test]
        fn diff_and_merge_backgrounds_are_distinct_and_readable() {
            for (name, color) in diff_merge_backgrounds() {
                assert_ne!(color, BG_APP, "{name} must not equal BG_APP");
                assert!(
                    contrast_ratio(color, BG_APP) >= 1.04,
                    "{name} tint is too subtle against BG_APP: {}",
                    contrast_ratio(color, BG_APP)
                );
                assert!(
                    contrast_ratio(FG_TEXT, color) >= 7.0,
                    "{name} loses primary text contrast: {}",
                    contrast_ratio(FG_TEXT, color)
                );
                for (syntax_name, foreground) in syntax_foregrounds() {
                    assert!(
                        contrast_ratio(foreground, color) >= 2.4,
                        "{name} loses {syntax_name} syntax contrast: {}",
                        contrast_ratio(foreground, color)
                    );
                }
            }
        }

        #[test]
        fn word_diff_backgrounds_stand_above_line_backgrounds() {
            assert!(contrast_ratio(BG_DIFF_ADD, BG_DIFF_ADD_WORD) >= 1.15);
            assert!(contrast_ratio(BG_DIFF_DEL, BG_DIFF_DEL_WORD) >= 1.15);
            assert!(contrast_ratio(BG_DIFF_ADD, BG_DIFF_DEL) >= 1.04);
        }
    }

    #[cfg(all(test, feature = "agents"))]
    mod tests {
        use super::*;

        #[test]
        fn agent_status_colors_are_distinct_and_high_contrast() {
            assert_ne!(BG_AGENT_STATUS, BG_CHROME);
            assert!(contrast_ratio(FG_AGENT_STATUS, BG_AGENT_STATUS) >= 7.0);
        }

        fn contrast_ratio(foreground: Color, background: Color) -> f64 {
            let lighter = relative_luminance(foreground);
            let darker = relative_luminance(background);
            (lighter.max(darker) + 0.05) / (lighter.min(darker) + 0.05)
        }

        fn relative_luminance(color: Color) -> f64 {
            let Color::Rgb(red, green, blue) = color else {
                panic!("agent status colors must be RGB");
            };
            let channel = |value: u8| {
                let value = f64::from(value) / 255.0;
                if value <= 0.04045 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
            };

            0.2126 * channel(red) + 0.7152 * channel(green) + 0.0722 * channel(blue)
        }
    }
}

pub(crate) mod syntax {
    use super::Color;

    pub(crate) const FG_COMMENT: Color = Color::Rgb(101, 115, 126);
    pub(crate) const FG_STRING: Color = Color::Rgb(195, 151, 66);
    pub(crate) const FG_NUMBER: Color = Color::Rgb(211, 120, 70);
    pub(crate) const FG_KEYWORD: Color = Color::Rgb(180, 142, 173);
    pub(crate) const FG_FUNCTION: Color = Color::Rgb(136, 192, 208);
    pub(crate) const FG_TYPE: Color = Color::Rgb(143, 188, 187);
    pub(crate) const FG_VARIABLE: Color = Color::Rgb(216, 222, 233);
    pub(crate) const FG_TAG_OPERATOR: Color = Color::Rgb(129, 161, 193);
    pub(crate) const FG_PUNCTUATION: Color = Color::Rgb(171, 178, 191);
    pub(crate) const FG_INVALID: Color = Color::Rgb(239, 83, 80);
    pub(crate) const FG_HEADING: Color = Color::Rgb(94, 129, 172);
}
