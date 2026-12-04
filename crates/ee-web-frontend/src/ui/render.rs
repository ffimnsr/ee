//! Pure DOM render pass driven by [`ViewState`] and [`UiPrefs`].
//!
//! All untrusted text is inserted through `set_text_content` (zero `innerHTML`).

use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{Document, Element, HtmlButtonElement, HtmlOptionElement, HtmlSelectElement};

use crate::client::Runtime;
use crate::model::{SelectOptionView, ViewLine, ViewState};

use super::layout::{clear, element, typed};

/// Renders the current view state. Called at most once per animation frame.
pub(crate) fn render(runtime: &Runtime) {
    runtime.render_handlers.borrow_mut().clear();
    let view = runtime.model.borrow().view();
    let prefs = runtime.prefs.borrow().clone();
    let Some(document) = web_sys::window().and_then(|window| window.document()) else {
        return;
    };

    render_auth_shell(runtime, &view, &prefs);
    render_header(runtime, &document, &view, &prefs);
    render_sidebar(runtime, &document, &view, &prefs);
    render_plan(runtime, &document, &view, &prefs);
    render_transcript(runtime, &document, &view, &prefs);
    render_approvals(runtime, &document, &view);
    render_composer(runtime, &document, &view);
}

fn render_auth_shell(runtime: &Runtime, view: &ViewState, prefs: &super::UiPrefs) {
    let show_auth = !view.is_connected || prefs.switching_token;
    set_hidden(&runtime.elements.auth_view, !show_auth);
    set_hidden(&runtime.elements.workspace, show_auth && !view.is_connected);

    let auth_class = if show_auth && view.is_connected { "auth-view overlay" } else { "auth-view" };
    runtime.elements.auth_view.set_class_name(auth_class);
    set_hidden(&runtime.elements.auth_cancel_button, !view.is_connected);

    runtime.elements.token_input.set_type(if prefs.token_visible { "text" } else { "password" });
    runtime.elements.token_toggle.set_text_content(Some(if prefs.token_visible {
        "Hide"
    } else {
        "Show"
    }));

    runtime.elements.connect_button.set_disabled(view.is_connecting);
    runtime.elements.connect_button.set_text_content(Some(if view.is_connecting {
        "Connecting…"
    } else {
        "Connect"
    }));

    let auth_message = if !view.is_connected {
        view.notice.as_deref().or(if view.connection.starts_with("failed:") {
            Some(view.connection.as_str())
        } else {
            None
        })
    } else {
        None
    };
    set_hidden(&runtime.elements.auth_notice, auth_message.is_none());
    runtime.elements.auth_notice.set_text_content(auth_message);
}

fn render_header(runtime: &Runtime, document: &Document, view: &ViewState, prefs: &super::UiPrefs) {
    // Breadcrumb: active session label + truncated cwd
    clear(&runtime.elements.breadcrumb);
    if let Some(label) = &view.active_session_label {
        let sep = element(document, "span", "breadcrumb-sep");
        sep.set_text_content(Some("/"));
        runtime.elements.breadcrumb.append_child(&sep).ok();

        let title = element(document, "span", "breadcrumb-session");
        title.set_text_content(Some(label));
        runtime.elements.breadcrumb.append_child(&title).ok();

        if let Some(cwd) = &view.active_session_cwd {
            let cwd_el = element(document, "span", "breadcrumb-cwd");
            cwd_el.set_text_content(Some(&compact_path(cwd)));
            cwd_el.set_attribute("title", cwd).ok();
            runtime.elements.breadcrumb.append_child(&cwd_el).ok();
        }
    }

    // Plan pill in header (only shown when plan exists)
    if view.plan_items.is_empty() {
        set_hidden(&runtime.elements.plan_toggle, true);
    } else {
        set_hidden(&runtime.elements.plan_toggle, false);
        let done = view.plan_items.iter().filter(|item| item.completed).count();
        let total = view.plan_items.len();
        let chevron = if prefs.plan_expanded { "▴" } else { "▾" };
        runtime
            .elements
            .plan_toggle
            .set_text_content(Some(&format!("Plan {done}/{total} {chevron}")));
        runtime
            .elements
            .plan_toggle
            .set_attribute("aria-expanded", if prefs.plan_expanded { "true" } else { "false" })
            .ok();
        runtime.elements.plan_toggle.set_class_name(if prefs.plan_expanded {
            "pill-btn active"
        } else {
            "pill-btn"
        });
    }

    // Connection status pill & popover
    let dot_class = if view.is_connected {
        "status-dot online"
    } else if view.is_connecting {
        "status-dot pending"
    } else {
        "status-dot offline"
    };
    runtime.elements.conn_dot.set_class_name(dot_class);
    let pill_label = match &view.permission_mode {
        Some(mode) if view.is_connected => format!("Connected · {mode}"),
        _ if view.is_connected => String::from("Connected"),
        _ => view.connection.clone(),
    };
    runtime.elements.conn_label.set_text_content(Some(&pill_label));
    runtime
        .elements
        .conn_pill
        .set_attribute("aria-expanded", if prefs.popover_open { "true" } else { "false" })
        .ok();
    set_hidden(&runtime.elements.conn_popover, !prefs.popover_open);

    let endpoint = runtime.endpoint_label();
    let meta = match &view.server_info {
        Some(info) => format!("{endpoint} · {info}"),
        None => endpoint,
    };
    runtime.elements.popover_meta.set_text_content(Some(&meta));
    let posture = view.permission_mode.as_deref().map_or_else(
        || String::from("Permission posture: default"),
        |mode| format!("Permission posture: {mode}"),
    );
    runtime.elements.popover_mode.set_text_content(Some(&posture));
}

fn render_sidebar(
    runtime: &Runtime,
    document: &Document,
    view: &ViewState,
    prefs: &super::UiPrefs,
) {
    runtime.elements.sidebar.set_class_name(if prefs.sidebar_open {
        "sidebar open"
    } else {
        "sidebar collapsed"
    });
    set_hidden(&runtime.elements.sidebar_backdrop, !prefs.sidebar_open);
    runtime.elements.new_session_button.set_disabled(!view.is_connected);
    runtime.elements.session_count.set_text_content(Some(&view.sessions.len().to_string()));

    clear(&runtime.elements.session_list);
    if view.sessions.is_empty() {
        let empty = element(document, "div", "sidebar-empty");
        empty.set_text_content(Some("No sessions yet"));
        runtime.elements.session_list.append_child(&empty).ok();
        return;
    }

    for session in &view.sessions {
        let row = element(
            document,
            "div",
            if session.active { "session-row active" } else { "session-row" },
        );

        let select_btn: HtmlButtonElement = typed(document, "button", "session-select");
        select_btn.set_type("button");

        let dot = element(
            document,
            "span",
            if session.running { "session-dot running" } else { "session-dot" },
        );
        select_btn.append_child(&dot).ok();

        let text_col = element(document, "span", "session-meta");
        let name = element(document, "span", "session-name");
        name.set_text_content(Some(&session.label));
        text_col.append_child(&name).ok();

        let mut sub_parts = Vec::new();
        if session.running {
            sub_parts.push(String::from("running"));
        }
        if !session.agent_id.is_empty() {
            sub_parts.push(session.agent_id.clone());
        }
        if let Some(cwd) = &session.cwd {
            sub_parts.push(compact_path(cwd));
        }
        if !sub_parts.is_empty() {
            let sub = element(document, "span", "session-sub");
            sub.set_text_content(Some(&sub_parts.join(" · ")));
            text_col.append_child(&sub).ok();
        }
        select_btn.append_child(&text_col).ok();

        {
            let click_runtime = runtime.clone();
            let session_id = session.id.clone();
            let click = Closure::<dyn FnMut()>::new(move || {
                click_runtime.model.borrow_mut().select_session(&session_id);
                {
                    let mut prefs = click_runtime.prefs.borrow_mut();
                    prefs.pinned_to_bottom = true;
                    prefs.open_thoughts.clear();
                }
                click_runtime.flush_outbound();
                click_runtime.schedule_render();
            });
            select_btn
                .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
                .expect("session select listener");
            runtime.render_handlers.borrow_mut().push(click);
        }
        row.append_child(&select_btn).ok();

        let close_btn: HtmlButtonElement = typed(document, "button", "session-close");
        close_btn.set_type("button");
        close_btn.set_attribute("aria-label", &format!("Close {}", session.label)).ok();
        close_btn.set_attribute("title", "Close session").ok();
        close_btn.set_text_content(Some("×"));
        {
            let click_runtime = runtime.clone();
            let session_id = session.id.clone();
            let click = Closure::<dyn FnMut()>::new(move || {
                click_runtime.model.borrow_mut().close_session(&session_id);
                click_runtime.flush_outbound();
                click_runtime.schedule_render();
            });
            close_btn
                .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
                .expect("session close listener");
            runtime.render_handlers.borrow_mut().push(click);
        }
        row.append_child(&close_btn).ok();

        runtime.elements.session_list.append_child(&row).ok();
    }
}

fn render_plan(runtime: &Runtime, document: &Document, view: &ViewState, prefs: &super::UiPrefs) {
    clear(&runtime.elements.plan_drawer);
    if view.plan_items.is_empty() {
        set_hidden(&runtime.elements.plan_drawer, true);
        return;
    }
    set_hidden(&runtime.elements.plan_drawer, false);

    let done = view.plan_items.iter().filter(|item| item.completed).count();
    let total = view.plan_items.len();

    let header_btn: HtmlButtonElement = typed(document, "button", "plan-header");
    header_btn.set_type("button");
    header_btn
        .set_attribute("aria-expanded", if prefs.plan_expanded { "true" } else { "false" })
        .ok();
    let title = element(document, "span", "plan-title");
    title.set_text_content(Some(&format!("Plan · {done} of {total} steps")));
    let chevron = element(document, "span", "plan-chevron");
    chevron.set_text_content(Some(if prefs.plan_expanded { "▴" } else { "▾" }));
    header_btn.append_child(&title).ok();
    header_btn.append_child(&chevron).ok();

    {
        let click_runtime = runtime.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            let mut prefs = click_runtime.prefs.borrow_mut();
            prefs.plan_expanded = !prefs.plan_expanded;
            drop(prefs);
            click_runtime.schedule_render();
        });
        header_btn
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("plan toggle listener");
        runtime.render_handlers.borrow_mut().push(click);
    }
    runtime.elements.plan_drawer.append_child(&header_btn).ok();

    if prefs.plan_expanded {
        let list = element(document, "ul", "plan-list");
        for item in &view.plan_items {
            let li =
                element(document, "li", &format!("plan-item {}", plan_status_class(&item.status)));
            let marker = element(document, "span", "plan-marker");
            marker.set_text_content(Some(plan_status_icon(&item.status)));
            let text = element(document, "span", "plan-text");
            text.set_text_content(Some(&item.content));
            li.append_child(&marker).ok();
            li.append_child(&text).ok();
            list.append_child(&li).ok();
        }
        runtime.elements.plan_drawer.append_child(&list).ok();
    }
}

fn render_transcript(
    runtime: &Runtime,
    document: &Document,
    view: &ViewState,
    prefs: &super::UiPrefs,
) {
    let previous_scroll = runtime.elements.transcript.scroll_top();
    clear(&runtime.elements.transcript);

    let column = element(document, "div", "transcript-column");
    runtime.elements.transcript.append_child(&column).ok();

    if view.active_session_label.is_none() {
        let empty = element(document, "div", "empty-state");
        let heading = element(document, "h2", "empty-title");
        heading.set_text_content(Some("No session selected"));
        let desc = element(document, "p", "empty-desc");
        desc.set_text_content(Some(
            "Create a new session or select an existing session from the sidebar.",
        ));
        let cta: HtmlButtonElement = typed(document, "button", "btn btn-primary");
        cta.set_type("button");
        cta.set_text_content(Some("+ Start a new session"));
        cta.set_disabled(!view.is_connected);
        let click_runtime = runtime.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            click_runtime.model.borrow_mut().new_session();
            click_runtime.flush_outbound();
            click_runtime.schedule_render();
        });
        cta.add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("empty cta listener");
        runtime.render_handlers.borrow_mut().push(click);
        empty.append_child(&heading).ok();
        empty.append_child(&desc).ok();
        empty.append_child(&cta).ok();
        column.append_child(&empty).ok();
        set_hidden(&runtime.elements.jump_latest_button, true);
        return;
    }

    if view.lines.is_empty() {
        let empty = element(document, "div", "empty-state");
        let heading = element(document, "h2", "empty-title");
        heading.set_text_content(Some("Session ready"));
        let desc = element(document, "p", "empty-desc");
        desc.set_text_content(Some("Send a task below to start working with the agent."));
        empty.append_child(&heading).ok();
        empty.append_child(&desc).ok();
        column.append_child(&empty).ok();
        set_hidden(&runtime.elements.jump_latest_button, true);
        return;
    }

    let mut index = 0;
    while index < view.lines.len() {
        match &view.lines[index] {
            ViewLine::Tool(_, _) => {
                // Group consecutive tool calls into a compact horizontal chip strip.
                let strip = element(document, "div", "tool-strip");
                while let Some(ViewLine::Tool(title, status)) = view.lines.get(index) {
                    let chip = element(
                        document,
                        "span",
                        &format!("tool-chip {}", tool_status_class(status)),
                    );
                    let icon = element(document, "span", "tool-icon");
                    icon.set_text_content(Some(tool_status_icon(status)));
                    let name = element(document, "span", "tool-name");
                    name.set_text_content(Some(title));
                    let state = element(document, "span", "tool-state");
                    state.set_text_content(Some(status));
                    chip.append_child(&icon).ok();
                    chip.append_child(&name).ok();
                    chip.append_child(&state).ok();
                    strip.append_child(&chip).ok();
                    index += 1;
                }
                column.append_child(&strip).ok();
            }
            ViewLine::User(text) => {
                let msg = element(document, "article", "msg msg-user");
                let role = element(document, "div", "msg-role");
                role.set_text_content(Some("You"));
                let body = element(document, "div", "msg-body");
                body.set_text_content(Some(text));
                msg.append_child(&role).ok();
                msg.append_child(&body).ok();
                column.append_child(&msg).ok();
                index += 1;
            }
            ViewLine::Assistant(text) => {
                let msg = element(document, "article", "msg msg-assistant");
                let role = element(document, "div", "msg-role");
                role.set_text_content(Some("Assistant"));
                let body = element(document, "div", "msg-body");
                append_structured_text(document, &body, text);
                msg.append_child(&role).ok();
                msg.append_child(&body).ok();
                column.append_child(&msg).ok();
                index += 1;
            }
            ViewLine::Thought(text) => {
                let details = element(document, "details", "thought-disclosure");
                let thought_idx = index;
                if prefs.open_thoughts.contains(&thought_idx) {
                    details.set_attribute("open", "").ok();
                }
                let summary = element(document, "summary", "thought-summary");
                let summary_label = if view.is_running && index + 1 == view.lines.len() {
                    "Thinking…"
                } else {
                    "Thought process"
                };
                summary.set_text_content(Some(summary_label));
                let body = element(document, "div", "thought-body");
                body.set_text_content(Some(text));
                details.append_child(&summary).ok();
                details.append_child(&body).ok();

                let toggle_runtime = runtime.clone();
                let details_clone = details.clone();
                let on_toggle = Closure::<dyn FnMut()>::new(move || {
                    let mut prefs = toggle_runtime.prefs.borrow_mut();
                    if details_clone.has_attribute("open") {
                        prefs.open_thoughts.insert(thought_idx);
                    } else {
                        prefs.open_thoughts.remove(&thought_idx);
                    }
                });
                details
                    .add_event_listener_with_callback("toggle", on_toggle.as_ref().unchecked_ref())
                    .expect("thought toggle listener");
                runtime.render_handlers.borrow_mut().push(on_toggle);

                column.append_child(&details).ok();
                index += 1;
            }
            ViewLine::Notice(text) => {
                let row = element(document, "div", "msg-notice");
                row.set_text_content(Some(text));
                column.append_child(&row).ok();
                index += 1;
            }
        }
    }

    if prefs.pinned_to_bottom {
        runtime.elements.transcript.set_scroll_top(runtime.elements.transcript.scroll_height());
        set_hidden(&runtime.elements.jump_latest_button, true);
    } else {
        runtime.elements.transcript.set_scroll_top(previous_scroll);
        let overflow = runtime.elements.transcript.scroll_height()
            - runtime.elements.transcript.client_height()
            - previous_scroll;
        set_hidden(&runtime.elements.jump_latest_button, overflow <= 64);
    }
}

fn render_approvals(runtime: &Runtime, document: &Document, view: &ViewState) {
    clear(&runtime.elements.approvals);
    if view.approvals.is_empty() {
        set_hidden(&runtime.elements.approvals, true);
        return;
    }
    set_hidden(&runtime.elements.approvals, false);

    for approval in &view.approvals {
        let card = element(document, "section", "approval-card");
        card.set_attribute("role", "alertdialog").ok();

        let header = element(document, "div", "approval-header");
        let badge = element(document, "span", "approval-badge");
        badge.set_text_content(Some("Approval required"));
        header.append_child(&badge).ok();
        card.append_child(&header).ok();

        let summary = element(document, "div", "approval-summary");
        summary.set_text_content(Some(&approval.summary));
        card.append_child(&summary).ok();

        // Spatial separation (Fitts's Law): Deny actions on far left, Allow actions on right.
        let options_row = element(document, "div", "approval-options");
        let deny_group = element(document, "div", "approval-group approval-group-deny");
        let allow_group = element(document, "div", "approval-group approval-group-allow");

        for option in &approval.options {
            let class = match option.decision {
                "allow" => "btn btn-primary approval-btn",
                "allow_always" => "btn btn-secondary approval-btn",
                _ => "btn btn-danger-ghost approval-btn",
            };
            let button: HtmlButtonElement = typed(document, "button", class);
            button.set_type("button");
            button.set_text_content(Some(&option.label));
            let click_runtime = runtime.clone();
            let request_id = approval.request_id;
            let index = option.index;
            let click = Closure::<dyn FnMut()>::new(move || {
                click_runtime.model.borrow_mut().answer_approval(request_id, index);
                click_runtime.flush_outbound();
                click_runtime.schedule_render();
            });
            button
                .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
                .expect("approval listener");
            runtime.render_handlers.borrow_mut().push(click);

            if option.decision == "deny" {
                deny_group.append_child(&button).ok();
            } else {
                allow_group.append_child(&button).ok();
            }
        }

        options_row.append_child(&deny_group).ok();
        options_row.append_child(&allow_group).ok();
        card.append_child(&options_row).ok();
        runtime.elements.approvals.append_child(&card).ok();
    }
}

fn render_composer(runtime: &Runtime, document: &Document, view: &ViewState) {
    sync_select(
        document,
        &runtime.elements.mode_select,
        "Mode",
        &view.available_modes,
        view.current_mode.as_deref(),
        view.is_running || !view.is_connected,
    );
    sync_select(
        document,
        &runtime.elements.model_select,
        "Model",
        &view.available_models,
        view.current_model.as_deref(),
        view.is_running || !view.is_connected,
    );

    runtime.elements.notice.set_text_content(view.notice.as_deref());
    runtime
        .elements
        .composer
        .set_disabled(!view.is_connected || view.active_session_label.is_none());

    // Single morphing primary CTA: Send (idle) ↔ Stop (running).
    if view.is_running {
        runtime.elements.action_button.set_class_name("btn btn-danger action-cta");
        runtime.elements.action_button.set_text_content(Some("Stop ■"));
        runtime.elements.action_button.set_disabled(false);
        runtime.elements.action_button.set_attribute("aria-label", "Stop running turn").ok();
    } else {
        runtime.elements.action_button.set_class_name("btn btn-primary action-cta");
        runtime.elements.action_button.set_text_content(Some("Send ↵"));
        runtime.elements.action_button.set_disabled(!view.can_send);
        runtime.elements.action_button.set_attribute("aria-label", "Send task").ok();
    }
}

fn sync_select(
    document: &Document,
    select: &HtmlSelectElement,
    prefix: &str,
    options: &[SelectOptionView],
    current: Option<&str>,
    disabled: bool,
) {
    if options.is_empty() {
        set_hidden(select, true);
        return;
    }
    set_hidden(select, false);
    select.set_disabled(disabled);

    let signature: String =
        options.iter().map(|opt| format!("{}={};", opt.id, opt.label)).collect();
    let existing_sig = select.get_attribute("data-opts").unwrap_or_default();
    if existing_sig != signature {
        clear(select);
        for opt in options {
            let option_el: HtmlOptionElement = typed(document, "option", "");
            option_el.set_value(&opt.id);
            option_el.set_text_content(Some(&format!("{prefix}: {}", opt.label)));
            select.append_child(&option_el).ok();
        }
        select.set_attribute("data-opts", &signature).ok();
    }
    if let Some(current) = current
        && select.value() != current
    {
        select.set_value(current);
    }
}

/// Safely renders assistant text into paragraph and fenced-code blocks using
/// `set_text_content` only (never `innerHTML`).
fn append_structured_text(document: &Document, container: &Element, text: &str) {
    let mut in_code = false;
    let mut buffer = String::new();
    let mut lang = String::new();

    for line in text.split('\n') {
        if let Some(fence) = line.trim_start().strip_prefix("```") {
            if in_code {
                append_code_block(document, container, &lang, &buffer);
                buffer.clear();
                lang.clear();
                in_code = false;
            } else {
                append_prose_block(document, container, &buffer);
                buffer.clear();
                lang = fence.trim().to_string();
                in_code = true;
            }
            continue;
        }
        if !buffer.is_empty() {
            buffer.push('\n');
        }
        buffer.push_str(line);
    }

    if in_code {
        append_code_block(document, container, &lang, &buffer);
    } else {
        append_prose_block(document, container, &buffer);
    }
}

fn append_prose_block(document: &Document, container: &Element, text: &str) {
    if text.is_empty() {
        return;
    }
    let block = element(document, "div", "prose-block");
    block.set_text_content(Some(text));
    container.append_child(&block).ok();
}

fn append_code_block(document: &Document, container: &Element, lang: &str, code: &str) {
    let wrap = element(document, "div", "code-wrap");
    if !lang.is_empty() {
        let header = element(document, "div", "code-lang");
        header.set_text_content(Some(lang));
        wrap.append_child(&header).ok();
    }
    let pre = element(document, "pre", "code-block");
    let code_el = element(document, "code", "");
    code_el.set_text_content(Some(code));
    pre.append_child(&code_el).ok();
    wrap.append_child(&pre).ok();
    container.append_child(&wrap).ok();
}

fn compact_path(path: &str) -> String {
    let segments: Vec<&str> = path.split('/').filter(|segment| !segment.is_empty()).collect();
    if segments.len() <= 2 {
        return path.to_string();
    }
    format!("…/{}/{}", segments[segments.len() - 2], segments[segments.len() - 1])
}

fn plan_status_class(status: &str) -> &'static str {
    match status {
        "completed" => "done",
        "in_progress" => "active",
        _ => "pending",
    }
}

fn plan_status_icon(status: &str) -> &'static str {
    match status {
        "completed" => "✓",
        "in_progress" => "◐",
        _ => "○",
    }
}

fn tool_status_class(status: &str) -> &'static str {
    match status {
        "completed" | "done" | "ok" => "tool-ok",
        "failed" | "error" | "denied" => "tool-err",
        "in_progress" | "running" => "tool-run",
        _ => "tool-pending",
    }
}

fn tool_status_icon(status: &str) -> &'static str {
    match status {
        "completed" | "done" | "ok" => "✓",
        "failed" | "error" | "denied" => "✕",
        "in_progress" | "running" => "⟳",
        _ => "•",
    }
}

fn set_hidden(element: &Element, hidden: bool) {
    if hidden {
        let _ = element.set_attribute("hidden", "");
    } else {
        let _ = element.remove_attribute("hidden");
    }
}
