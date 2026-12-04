//! Safe CommonMark parsing for web transcript messages.
//!
//! The parser is DOM-free so it can be tested on the host. It keeps the
//! rendered tree deliberately small: [`Node`] covers the block and inline
//! constructs the transcript can safely display. Raw HTML becomes literal
//! text, and links are restricted to `http`, `https`, and `mailto` so agent
//! output cannot smuggle script URLs into the DOM.

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag};

/// Table column alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Align {
    None,
    Left,
    Center,
    Right,
}

impl From<Alignment> for Align {
    fn from(value: Alignment) -> Self {
        match value {
            Alignment::None => Self::None,
            Alignment::Left => Self::Left,
            Alignment::Center => Self::Center,
            Alignment::Right => Self::Right,
        }
    }
}

/// One node in the parsed markdown tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Node {
    Paragraph(Vec<Node>),
    Heading {
        level: u8,
        children: Vec<Node>,
    },
    CodeBlock {
        language: Option<String>,
        code: String,
    },
    BlockQuote(Vec<Node>),
    List {
        ordered: bool,
        start: u64,
        items: Vec<Vec<Node>>,
    },
    Table {
        alignments: Vec<Align>,
        header: Vec<Vec<Node>>,
        rows: Vec<Vec<Vec<Node>>>,
    },
    Rule,
    /// Raw HTML block, preserved as literal text.
    Html(String),
    Text(String),
    Code(String),
    Emphasis(Vec<Node>),
    Strong(Vec<Node>),
    Strikethrough(Vec<Node>),
    Link {
        url: Option<String>,
        children: Vec<Node>,
    },
    Image {
        url: Option<String>,
        alt: Vec<Node>,
    },
    SoftBreak,
    HardBreak,
    TaskMarker(bool),
}

/// Parses untrusted markdown into a safe render tree.
pub(crate) fn parse(markdown: &str) -> Vec<Node> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_TABLES);
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TASKLISTS);

    let mut frames = vec![Frame::Root { children: Vec::new() }];
    for event in Parser::new_ext(markdown, options) {
        match event {
            Event::Start(tag) => start_frame(&mut frames, tag),
            Event::End(_) => finish_frame(&mut frames),
            Event::Text(text) => append_text(&mut frames, &text),
            Event::Code(code) => append_node(&mut frames, Node::Code(code.into_string())),
            Event::InlineMath(math) | Event::DisplayMath(math) => {
                append_node(&mut frames, Node::Code(math.into_string()));
            }
            Event::Html(html) | Event::InlineHtml(html) => append_raw_html(&mut frames, &html),
            Event::FootnoteReference(label) => {
                append_node(&mut frames, Node::Text(format!("[^{label}]")));
            }
            Event::SoftBreak => append_node(&mut frames, Node::SoftBreak),
            Event::HardBreak => append_node(&mut frames, Node::HardBreak),
            Event::Rule => append_node(&mut frames, Node::Rule),
            Event::TaskListMarker(checked) => append_node(&mut frames, Node::TaskMarker(checked)),
        }
    }

    debug_assert_eq!(frames.len(), 1, "markdown parser left unbalanced frames");
    match frames.pop() {
        Some(Frame::Root { children }) => children,
        _ => Vec::new(),
    }
}

/// Returns a link destination only when it cannot execute script.
fn safe_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|character| character.is_control() || character.is_whitespace())
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let allowed = lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:");
    allowed.then(|| trimmed.to_string())
}

enum Container {
    Paragraph,
    Heading(u8),
    BlockQuote,
    Emphasis,
    Strong,
    Strikethrough,
    Link { url: Option<String> },
    Image { url: Option<String> },
}

enum Frame {
    Root { children: Vec<Node> },
    Container { kind: Container, children: Vec<Node> },
    List { ordered: bool, start: u64, items: Vec<Vec<Node>> },
    Item { children: Vec<Node> },
    CodeBlock { language: Option<String>, code: String },
    HtmlBlock { html: String },
    Table { alignments: Vec<Align>, header: Vec<Vec<Node>>, rows: Vec<Vec<Vec<Node>>> },
    TableHead { cells: Vec<Vec<Node>> },
    TableRow { cells: Vec<Vec<Node>> },
    TableCell { children: Vec<Node> },
    Transparent { children: Vec<Node> },
}

fn start_frame(frames: &mut Vec<Frame>, tag: Tag<'_>) {
    match tag {
        Tag::Paragraph => push_container(frames, Container::Paragraph),
        Tag::Heading { level, .. } => {
            push_container(frames, Container::Heading(heading_level(level)))
        }
        Tag::BlockQuote(_) => push_container(frames, Container::BlockQuote),
        Tag::CodeBlock(kind) => {
            frames.push(Frame::CodeBlock { language: code_language(kind), code: String::new() })
        }
        Tag::HtmlBlock => frames.push(Frame::HtmlBlock { html: String::new() }),
        Tag::List(start) => frames.push(Frame::List {
            ordered: start.is_some(),
            start: start.unwrap_or(1),
            items: Vec::new(),
        }),
        Tag::Item => frames.push(Frame::Item { children: Vec::new() }),
        Tag::Table(alignments) => frames.push(Frame::Table {
            alignments: alignments.into_iter().map(Align::from).collect(),
            header: Vec::new(),
            rows: Vec::new(),
        }),
        Tag::TableHead => frames.push(Frame::TableHead { cells: Vec::new() }),
        Tag::TableRow => frames.push(Frame::TableRow { cells: Vec::new() }),
        Tag::TableCell => frames.push(Frame::TableCell { children: Vec::new() }),
        Tag::Emphasis => push_container(frames, Container::Emphasis),
        Tag::Strong => push_container(frames, Container::Strong),
        Tag::Strikethrough => push_container(frames, Container::Strikethrough),
        Tag::Link { dest_url, .. } => {
            push_container(frames, Container::Link { url: safe_url(&dest_url) });
        }
        Tag::Image { dest_url, .. } => {
            push_container(frames, Container::Image { url: safe_url(&dest_url) });
        }
        // Unsupported constructs keep their children instead of dropping text.
        _ => frames.push(Frame::Transparent { children: Vec::new() }),
    }
}

fn push_container(frames: &mut Vec<Frame>, kind: Container) {
    frames.push(Frame::Container { kind, children: Vec::new() });
}

fn finish_frame(frames: &mut Vec<Frame>) {
    if matches!(frames.last(), Some(Frame::Root { .. })) {
        return;
    }
    let Some(frame) = frames.pop() else {
        return;
    };
    match frame {
        Frame::Container { kind, children } => {
            let node = match kind {
                Container::Paragraph => Node::Paragraph(children),
                Container::Heading(level) => Node::Heading { level, children },
                Container::BlockQuote => Node::BlockQuote(children),
                Container::Emphasis => Node::Emphasis(children),
                Container::Strong => Node::Strong(children),
                Container::Strikethrough => Node::Strikethrough(children),
                Container::Link { url } => Node::Link { url, children },
                Container::Image { url } => Node::Image { url, alt: children },
            };
            append_node(frames, node);
        }
        Frame::List { ordered, start, items } => {
            append_node(frames, Node::List { ordered, start, items });
        }
        Frame::Item { children } => attach_item(frames, children),
        Frame::CodeBlock { language, code } => {
            append_node(frames, Node::CodeBlock { language, code });
        }
        Frame::HtmlBlock { html } => append_node(frames, Node::Html(html)),
        Frame::Table { alignments, header, rows } => {
            append_node(frames, Node::Table { alignments, header, rows });
        }
        Frame::TableHead { cells } => attach_table_head(frames, cells),
        Frame::TableRow { cells } => attach_table_row(frames, cells),
        Frame::TableCell { children } => attach_table_cell(frames, children),
        Frame::Transparent { children } => append_nodes(frames, children),
        Frame::Root { .. } => debug_assert!(false, "root frame cannot close"),
    }
}

fn append_node(frames: &mut [Frame], node: Node) {
    let Some(frame) = frames.last_mut() else {
        return;
    };
    match frame {
        Frame::Root { children }
        | Frame::Container { children, .. }
        | Frame::Item { children }
        | Frame::TableCell { children }
        | Frame::Transparent { children } => children.push(node),
        Frame::CodeBlock { code, .. } => push_node_text(code, node),
        Frame::HtmlBlock { html } => push_node_text(html, node),
        Frame::List { .. }
        | Frame::Table { .. }
        | Frame::TableHead { .. }
        | Frame::TableRow { .. } => {}
    }
}

fn push_node_text(buffer: &mut String, node: Node) {
    if let Node::Text(text) = node {
        buffer.push_str(&text);
    }
}

fn append_text(frames: &mut [Frame], text: &str) {
    let Some(frame) = frames.last_mut() else {
        return;
    };
    match frame {
        Frame::CodeBlock { code, .. } => code.push_str(text),
        Frame::HtmlBlock { html } => html.push_str(text),
        _ => append_node(frames, Node::Text(text.to_string())),
    }
}

fn append_raw_html(frames: &mut [Frame], html: &str) {
    let Some(frame) = frames.last_mut() else {
        return;
    };
    match frame {
        Frame::HtmlBlock { html: block } => block.push_str(html),
        _ => append_node(frames, Node::Text(html.to_string())),
    }
}

fn append_nodes(frames: &mut [Frame], nodes: Vec<Node>) {
    for node in nodes {
        append_node(frames, node);
    }
}

fn attach_item(frames: &mut [Frame], children: Vec<Node>) {
    match frames.last_mut() {
        Some(Frame::List { items, .. }) => items.push(children),
        _ => append_node(frames, Node::Paragraph(children)),
    }
}

fn attach_table_cell(frames: &mut [Frame], children: Vec<Node>) {
    match frames.last_mut() {
        Some(Frame::TableRow { cells }) | Some(Frame::TableHead { cells }) => {
            cells.push(children);
        }
        _ => {}
    }
}

fn attach_table_row(frames: &mut [Frame], cells: Vec<Vec<Node>>) {
    if let Some(Frame::Table { rows, .. }) = frames.last_mut() {
        rows.push(cells);
    }
}

fn attach_table_head(frames: &mut [Frame], cells: Vec<Vec<Node>>) {
    if let Some(Frame::Table { header, .. }) = frames.last_mut() {
        *header = cells;
    }
}

fn heading_level(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn code_language(kind: CodeBlockKind<'_>) -> Option<String> {
    match kind {
        CodeBlockKind::Indented => None,
        CodeBlockKind::Fenced(info) => {
            info.split_whitespace().next().map(ToString::to_string).filter(|info| !info.is_empty())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Node {
        Node::Text(value.to_string())
    }

    #[test]
    fn headings_and_inline_formatting_parse() {
        let nodes = parse("# Title\n\nHello **world** and `code` with *emphasis* and ~~old~~.");
        assert_eq!(
            nodes,
            vec![
                Node::Heading { level: 1, children: vec![text("Title")] },
                Node::Paragraph(vec![
                    text("Hello "),
                    Node::Strong(vec![text("world")]),
                    text(" and "),
                    Node::Code("code".to_string()),
                    text(" with "),
                    Node::Emphasis(vec![text("emphasis")]),
                    text(" and "),
                    Node::Strikethrough(vec![text("old")]),
                    text("."),
                ]),
            ]
        );
    }

    #[test]
    fn lists_and_task_markers_parse() {
        let nodes = parse("- [x] done\n- [ ] todo\n");
        assert_eq!(
            nodes,
            vec![Node::List {
                ordered: false,
                start: 1,
                items: vec![
                    vec![Node::TaskMarker(true), text("done")],
                    vec![Node::TaskMarker(false), text("todo")],
                ],
            }]
        );
    }

    #[test]
    fn ordered_lists_keep_their_start_number() {
        let nodes = parse("3. third\n4. fourth\n");
        assert_eq!(
            nodes,
            vec![Node::List {
                ordered: true,
                start: 3,
                items: vec![vec![text("third")], vec![text("fourth")]],
            }]
        );
    }

    #[test]
    fn code_blocks_keep_language_and_content() {
        let nodes = parse("```rust\nfn main() {}\n```\n");
        assert_eq!(
            nodes,
            vec![Node::CodeBlock {
                language: Some("rust".to_string()),
                code: "fn main() {}\n".to_string(),
            }]
        );
    }

    #[test]
    fn links_are_limited_to_safe_schemes() {
        let nodes = parse("[ok](https://example.com) [bad](javascript:alert(1))");
        assert_eq!(
            nodes,
            vec![Node::Paragraph(vec![
                Node::Link {
                    url: Some("https://example.com".to_string()),
                    children: vec![text("ok")],
                },
                text(" "),
                Node::Link { url: None, children: vec![text("bad")] },
            ])]
        );
    }

    #[test]
    fn image_urls_are_kept_but_never_required_to_render() {
        let nodes = parse("![alt](https://example.com/image.png)");
        assert_eq!(
            nodes,
            vec![Node::Paragraph(vec![Node::Image {
                url: Some("https://example.com/image.png".to_string()),
                alt: vec![text("alt")],
            }])]
        );
    }

    #[test]
    fn raw_html_stays_literal_text() {
        let nodes = parse("<script>alert(1)</script>");
        assert!(
            matches!(&nodes[..], [Node::Html(html)] if html.contains("<script>alert(1)</script>")),
            "raw HTML must stay literal: {nodes:?}"
        );
        assert!(!nodes.iter().any(|node| matches!(node, Node::Link { .. })));
    }

    #[test]
    fn tables_parse_alignment_and_cells() {
        let nodes = parse("| left | right |\n| :--- | ---: |\n| one | two |\n");
        assert_eq!(
            nodes,
            vec![Node::Table {
                alignments: vec![Align::Left, Align::Right],
                header: vec![vec![text("left")], vec![text("right")]],
                rows: vec![vec![vec![text("one")], vec![text("two")]]],
            }]
        );
    }

    #[test]
    fn unsafe_link_schemes_are_rejected() {
        for raw in [
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "vbscript:msgbox(1)",
            "//example.com",
            "https://example.com/\nmalicious",
            "",
        ] {
            assert_eq!(safe_url(raw), None, "{raw:?} must not become a link");
        }
        assert_eq!(safe_url("https://example.com"), Some("https://example.com".to_string()));
        assert_eq!(safe_url("mailto:dev@example.com"), Some("mailto:dev@example.com".to_string()));
        assert_eq!(safe_url("HTTPS://EXAMPLE.COM"), Some("HTTPS://EXAMPLE.COM".to_string()));
    }

    #[test]
    fn unclosed_markers_remain_literal_while_streaming() {
        let nodes = parse("streaming **still text");
        assert_eq!(
            nodes,
            vec![Node::Paragraph(vec![
                text("streaming "),
                text("*"),
                text("*"),
                text("still text"),
            ])]
        );
    }
}
