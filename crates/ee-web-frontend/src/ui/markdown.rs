//! DOM mapping for parsed markdown.
//!
//! The parser in [`crate::markdown`] decides what is safe to show. This module
//! only creates elements and text nodes; it never uses `innerHTML`, so raw HTML
//! from an agent cannot execute.

use web_sys::{Document, Element};

use crate::markdown::{self, Align, Node};

use super::layout::element;

/// Guards against pathological nesting in untrusted agent output.
const MAX_DEPTH: usize = 64;

/// Renders untrusted markdown text into `container`.
pub(crate) fn append_markdown(document: &Document, container: &Element, text: &str) {
    append_children(document, container, &markdown::parse(text), 0);
}

fn append_children(document: &Document, container: &Element, nodes: &[Node], depth: usize) {
    for node in nodes {
        append_node(document, container, node, depth);
    }
}

fn append_node(document: &Document, container: &Element, node: &Node, depth: usize) {
    if depth > MAX_DEPTH {
        container.append_child(&document.create_text_node("…")).ok();
        return;
    }
    match node {
        Node::Paragraph(children) => {
            let paragraph = element(document, "p", "md-paragraph");
            append_children(document, &paragraph, children, depth + 1);
            container.append_child(&paragraph).ok();
        }
        Node::Heading { level, children } => {
            let heading = element(document, heading_tag(*level), "md-heading");
            append_children(document, &heading, children, depth + 1);
            container.append_child(&heading).ok();
        }
        Node::CodeBlock { language, code } => {
            append_code_block(document, container, language.as_deref(), code);
        }
        Node::BlockQuote(children) => {
            let quote = element(document, "blockquote", "md-quote");
            append_children(document, &quote, children, depth + 1);
            container.append_child(&quote).ok();
        }
        Node::List { ordered, start, items } => {
            let list = element(document, if *ordered { "ol" } else { "ul" }, "md-list");
            if *ordered && *start != 1 {
                list.set_attribute("start", &start.to_string()).ok();
            }
            for item in items {
                let list_item = element(document, "li", "md-list-item");
                append_children(document, &list_item, item, depth + 1);
                list.append_child(&list_item).ok();
            }
            container.append_child(&list).ok();
        }
        Node::Table { alignments, header, rows } => {
            append_table(document, container, alignments, header, rows, depth);
        }
        Node::Rule => {
            container.append_child(&element(document, "hr", "md-rule")).ok();
        }
        Node::Html(raw) => {
            let block = element(document, "div", "md-html");
            block.set_text_content(Some(raw));
            container.append_child(&block).ok();
        }
        Node::Text(value) => {
            container.append_child(&document.create_text_node(value)).ok();
        }
        Node::Code(value) => {
            let code = element(document, "code", "md-inline-code");
            code.set_text_content(Some(value));
            container.append_child(&code).ok();
        }
        Node::Emphasis(children) => {
            append_inline_container(document, container, "em", "md-emphasis", children, depth);
        }
        Node::Strong(children) => {
            append_inline_container(document, container, "strong", "md-strong", children, depth);
        }
        Node::Strikethrough(children) => {
            append_inline_container(document, container, "del", "md-strike", children, depth);
        }
        Node::Link { url: Some(url), children } => {
            let link = element(document, "a", "md-link");
            link.set_attribute("href", url).ok();
            link.set_attribute("target", "_blank").ok();
            link.set_attribute("rel", "noopener noreferrer").ok();
            append_children(document, &link, children, depth + 1);
            container.append_child(&link).ok();
        }
        Node::Link { url: None, children } => {
            append_children(document, container, children, depth + 1);
        }
        Node::Image { url, alt } => {
            let image = element(document, "span", "md-image");
            let icon = element(document, "span", "md-image-icon");
            icon.set_text_content(Some("🖼"));
            image.append_child(&icon).ok();
            append_children(document, &image, alt, depth + 1);
            if let Some(url) = url {
                image.set_attribute("title", url).ok();
            }
            container.append_child(&image).ok();
        }
        Node::SoftBreak | Node::HardBreak => {
            // Chat output treats single newlines as intentional line breaks.
            container.append_child(&element(document, "br", "")).ok();
        }
        Node::TaskMarker(checked) => {
            let marker = element(document, "span", "md-task");
            marker.set_text_content(Some(if *checked { "☑" } else { "☐" }));
            container.append_child(&marker).ok();
        }
    }
}

fn append_inline_container(
    document: &Document,
    container: &Element,
    tag: &str,
    class: &str,
    children: &[Node],
    depth: usize,
) {
    let wrapper = element(document, tag, class);
    append_children(document, &wrapper, children, depth + 1);
    container.append_child(&wrapper).ok();
}

fn append_table(
    document: &Document,
    container: &Element,
    alignments: &[Align],
    header: &[Vec<Node>],
    rows: &[Vec<Vec<Node>>],
    depth: usize,
) {
    let wrap = element(document, "div", "md-table-wrap");
    let table = element(document, "table", "md-table");
    if !header.is_empty() {
        let thead = element(document, "thead", "");
        let head_row = element(document, "tr", "");
        for (index, cell) in header.iter().enumerate() {
            let th = element(document, "th", "md-cell");
            apply_alignment(&th, alignments.get(index).copied());
            append_children(document, &th, cell, depth + 1);
            head_row.append_child(&th).ok();
        }
        thead.append_child(&head_row).ok();
        table.append_child(&thead).ok();
    }
    if !rows.is_empty() {
        let tbody = element(document, "tbody", "");
        for row in rows {
            let table_row = element(document, "tr", "");
            for (index, cell) in row.iter().enumerate() {
                let td = element(document, "td", "md-cell");
                apply_alignment(&td, alignments.get(index).copied());
                append_children(document, &td, cell, depth + 1);
                table_row.append_child(&td).ok();
            }
            tbody.append_child(&table_row).ok();
        }
        table.append_child(&tbody).ok();
    }
    wrap.append_child(&table).ok();
    container.append_child(&wrap).ok();
}

fn apply_alignment(cell: &Element, alignment: Option<Align>) {
    let value = match alignment {
        Some(Align::Left) => "left",
        Some(Align::Center) => "center",
        Some(Align::Right) => "right",
        Some(Align::None) | None => return,
    };
    cell.set_attribute("data-align", value).ok();
}

fn append_code_block(document: &Document, container: &Element, language: Option<&str>, code: &str) {
    let wrap = element(document, "div", "code-wrap");
    if let Some(language) = language {
        let header = element(document, "div", "code-lang");
        header.set_text_content(Some(language));
        wrap.append_child(&header).ok();
    }
    let pre = element(document, "pre", "code-block");
    let code_element = element(document, "code", "");
    code_element.set_text_content(Some(code));
    pre.append_child(&code_element).ok();
    wrap.append_child(&pre).ok();
    container.append_child(&wrap).ok();
}

fn heading_tag(level: u8) -> &'static str {
    match level {
        1 => "h1",
        2 => "h2",
        3 => "h3",
        4 => "h4",
        5 => "h5",
        _ => "h6",
    }
}
