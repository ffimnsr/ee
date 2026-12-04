//! Static DOM skeleton builder for the web client.
//!
//! All elements are created via `document.create_element` and text nodes only
//! (never `innerHTML`).

use wasm_bindgen::JsCast;
use web_sys::{
    Document, Element, HtmlButtonElement, HtmlElement, HtmlInputElement, HtmlSelectElement,
    HtmlTextAreaElement,
};

use super::Elements;

pub(crate) fn build(document: &Document, app: &Element) -> Elements {
    let root = html(document, "div", "app-root");
    app.append_child(&root).expect("root");

    // --- Auth overlay / disconnected view ---
    let auth_view = html(document, "div", "auth-view");
    root.append_child(&auth_view).expect("auth view");

    let auth_card = element(document, "section", "auth-card");
    auth_card.set_attribute("aria-label", "Connect to ee agent").ok();
    auth_view.append_child(&auth_card).expect("auth card");

    let auth_brand = element(document, "h1", "auth-title");
    auth_brand.set_text_content(Some("ee agent"));
    auth_card.append_child(&auth_brand).expect("auth title");

    let auth_subtitle = element(document, "p", "auth-subtitle");
    auth_subtitle.set_text_content(Some("Connect to remote host"));
    auth_card.append_child(&auth_subtitle).expect("auth subtitle");

    let auth_notice = html(document, "div", "auth-notice");
    auth_notice.set_attribute("role", "status").ok();
    auth_notice.set_attribute("hidden", "").ok();
    auth_card.append_child(&auth_notice).expect("auth notice");

    let token_label = element(document, "label", "field-label");
    token_label.set_attribute("for", "ee-token-input").ok();
    token_label.set_text_content(Some("Bearer token"));
    auth_card.append_child(&token_label).expect("token label");

    let token_group = element(document, "div", "token-group");
    auth_card.append_child(&token_group).expect("token group");

    let token_input: HtmlInputElement = typed(document, "input", "token-input");
    token_input.set_id("ee-token-input");
    token_input.set_type("password");
    token_input.set_placeholder("Paste server bearer token");
    token_input.set_autocomplete("off");
    token_group.append_child(&token_input).expect("token input");

    let token_toggle: HtmlButtonElement = typed(document, "button", "icon-btn token-toggle");
    token_toggle.set_type("button");
    token_toggle.set_attribute("aria-label", "Show or hide token").ok();
    token_toggle.set_text_content(Some("Show"));
    token_group.append_child(&token_toggle).expect("token toggle");

    let auth_actions = element(document, "div", "auth-actions");
    auth_card.append_child(&auth_actions).expect("auth actions");

    let connect_button: HtmlButtonElement = typed(document, "button", "btn btn-primary btn-block");
    connect_button.set_type("button");
    connect_button.set_text_content(Some("Connect"));
    auth_actions.append_child(&connect_button).expect("connect button");

    let auth_cancel_button: HtmlButtonElement =
        typed(document, "button", "btn btn-secondary btn-block");
    auth_cancel_button.set_type("button");
    auth_cancel_button.set_attribute("hidden", "").ok();
    auth_cancel_button.set_text_content(Some("Cancel"));
    auth_actions.append_child(&auth_cancel_button).expect("cancel button");

    // --- Connected workspace shell ---
    let workspace = html(document, "div", "workspace");
    workspace.set_attribute("hidden", "").ok();
    root.append_child(&workspace).expect("workspace");

    // Top 48px single-row header
    let header = element(document, "header", "topbar");
    workspace.append_child(&header).expect("topbar");

    let topbar_left = element(document, "div", "topbar-left");
    header.append_child(&topbar_left).expect("topbar left");

    let sidebar_toggle: HtmlButtonElement = typed(document, "button", "corner-btn");
    sidebar_toggle.set_type("button");
    sidebar_toggle.set_attribute("aria-label", "Toggle sessions sidebar").ok();
    sidebar_toggle.set_attribute("title", "Toggle sidebar").ok();
    sidebar_toggle.set_text_content(Some("☰"));
    topbar_left.append_child(&sidebar_toggle).expect("sidebar toggle");

    let brand = element(document, "span", "brand");
    brand.set_text_content(Some("ee agent"));
    topbar_left.append_child(&brand).expect("brand");

    let breadcrumb = html(document, "div", "breadcrumb");
    topbar_left.append_child(&breadcrumb).expect("breadcrumb");

    let topbar_right = element(document, "div", "topbar-right");
    header.append_child(&topbar_right).expect("topbar right");

    let plan_toggle: HtmlButtonElement = typed(document, "button", "pill-btn");
    plan_toggle.set_type("button");
    plan_toggle.set_attribute("hidden", "").ok();
    plan_toggle.set_attribute("aria-expanded", "false").ok();
    topbar_right.append_child(&plan_toggle).expect("plan toggle");

    let conn_wrap = element(document, "div", "popover-anchor");
    topbar_right.append_child(&conn_wrap).expect("conn wrap");

    let conn_pill: HtmlButtonElement = typed(document, "button", "pill-btn conn-pill");
    conn_pill.set_type("button");
    conn_pill.set_attribute("aria-haspopup", "true").ok();
    conn_pill.set_attribute("aria-expanded", "false").ok();
    let conn_dot = html(document, "span", "status-dot");
    let conn_label = html(document, "span", "conn-label");
    let conn_caret = element(document, "span", "pill-caret");
    conn_caret.set_text_content(Some("▾"));
    conn_pill.append_child(&conn_dot).expect("conn dot");
    conn_pill.append_child(&conn_label).expect("conn label");
    conn_pill.append_child(&conn_caret).expect("conn caret");
    conn_wrap.append_child(&conn_pill).expect("conn pill");

    let conn_popover = html(document, "div", "popover");
    conn_popover.set_attribute("hidden", "").ok();
    conn_popover.set_attribute("role", "dialog").ok();
    conn_popover.set_attribute("aria-label", "Connection details").ok();
    conn_wrap.append_child(&conn_popover).expect("conn popover");

    let popover_heading = element(document, "div", "popover-heading");
    popover_heading.set_text_content(Some("Connection"));
    conn_popover.append_child(&popover_heading).expect("popover heading");

    let popover_meta = html(document, "div", "popover-meta");
    conn_popover.append_child(&popover_meta).expect("popover meta");

    let popover_mode = html(document, "div", "popover-submeta");
    conn_popover.append_child(&popover_mode).expect("popover mode");

    let switch_token_button: HtmlButtonElement =
        typed(document, "button", "btn btn-secondary btn-block");
    switch_token_button.set_type("button");
    switch_token_button.set_text_content(Some("Switch token"));
    conn_popover.append_child(&switch_token_button).expect("switch token");

    let popover_divider = element(document, "div", "popover-divider");
    conn_popover.append_child(&popover_divider).expect("popover divider");

    let disconnect_button: HtmlButtonElement =
        typed(document, "button", "btn btn-danger btn-block");
    disconnect_button.set_type("button");
    disconnect_button.set_text_content(Some("Disconnect"));
    conn_popover.append_child(&disconnect_button).expect("disconnect button");

    // --- Body (sidebar + main) ---
    let body = element(document, "div", "workspace-body");
    workspace.append_child(&body).expect("workspace body");

    let sidebar_backdrop = html(document, "div", "sidebar-backdrop");
    sidebar_backdrop.set_attribute("hidden", "").ok();
    body.append_child(&sidebar_backdrop).expect("sidebar backdrop");

    let sidebar = html(document, "aside", "sidebar");
    sidebar.set_attribute("aria-label", "Sessions").ok();
    body.append_child(&sidebar).expect("sidebar");

    let new_session_button: HtmlButtonElement =
        typed(document, "button", "btn btn-primary btn-block new-session-btn");
    new_session_button.set_type("button");
    new_session_button.set_text_content(Some("+ New session"));
    sidebar.append_child(&new_session_button).expect("new session");

    let sidebar_header = element(document, "div", "sidebar-section-header");
    let sidebar_label = element(document, "span", "sidebar-section-label");
    sidebar_label.set_text_content(Some("Sessions"));
    let session_count = html(document, "span", "session-count");
    sidebar_header.append_child(&sidebar_label).expect("sidebar label");
    sidebar_header.append_child(&session_count).expect("session count");
    sidebar.append_child(&sidebar_header).expect("sidebar header");

    let session_list = html(document, "div", "sessions");
    sidebar.append_child(&session_list).expect("sessions");

    // Main column
    let main = element(document, "main", "main");
    body.append_child(&main).expect("main");

    let plan_drawer = html(document, "section", "plan-drawer");
    plan_drawer.set_attribute("hidden", "").ok();
    plan_drawer.set_attribute("aria-label", "Session plan").ok();
    main.append_child(&plan_drawer).expect("plan drawer");

    let transcript_wrap = element(document, "div", "transcript-wrap");
    main.append_child(&transcript_wrap).expect("transcript wrap");

    let transcript = html(document, "div", "transcript");
    transcript.set_attribute("role", "log").ok();
    transcript.set_attribute("aria-live", "polite").ok();
    transcript_wrap.append_child(&transcript).expect("transcript");

    let jump_latest_button: HtmlButtonElement = typed(document, "button", "jump-pill");
    jump_latest_button.set_type("button");
    jump_latest_button.set_attribute("hidden", "").ok();
    jump_latest_button.set_text_content(Some("↓ Jump to latest"));
    transcript_wrap.append_child(&jump_latest_button).expect("jump pill");

    let dock_column = element(document, "div", "dock-column");
    main.append_child(&dock_column).expect("dock column");

    let approvals = html(document, "div", "approvals");
    approvals.set_attribute("hidden", "").ok();
    dock_column.append_child(&approvals).expect("approvals");

    let composer_card = element(document, "div", "composer-card");
    dock_column.append_child(&composer_card).expect("composer card");

    let composer: HtmlTextAreaElement = typed(document, "textarea", "composer");
    composer.set_placeholder("Send a task… (Enter sends, Shift+Enter adds a newline)");
    composer.set_rows(2);
    composer.set_attribute("aria-label", "Task prompt").ok();
    composer_card.append_child(&composer).expect("composer");

    let composer_toolbar = element(document, "div", "composer-toolbar");
    composer_card.append_child(&composer_toolbar).expect("composer toolbar");

    let toolbar_left = element(document, "div", "toolbar-left");
    composer_toolbar.append_child(&toolbar_left).expect("toolbar left");

    let mode_select: HtmlSelectElement = typed(document, "select", "select-pill");
    mode_select.set_attribute("hidden", "").ok();
    mode_select.set_attribute("aria-label", "Session mode").ok();
    toolbar_left.append_child(&mode_select).expect("mode select");

    let model_select: HtmlSelectElement = typed(document, "select", "select-pill");
    model_select.set_attribute("hidden", "").ok();
    model_select.set_attribute("aria-label", "Session model").ok();
    toolbar_left.append_child(&model_select).expect("model select");

    let notice = html(document, "span", "composer-status");
    notice.set_attribute("role", "status").ok();
    toolbar_left.append_child(&notice).expect("notice");

    let action_button: HtmlButtonElement = typed(document, "button", "btn btn-primary action-cta");
    action_button.set_type("button");
    action_button.set_text_content(Some("Send ↵"));
    composer_toolbar.append_child(&action_button).expect("action button");

    Elements {
        auth_view,
        auth_notice,
        token_input,
        token_toggle,
        connect_button,
        auth_cancel_button,
        workspace,
        sidebar,
        sidebar_backdrop,
        sidebar_toggle,
        breadcrumb,
        plan_toggle,
        conn_pill,
        conn_dot,
        conn_label,
        conn_popover,
        popover_meta,
        popover_mode,
        switch_token_button,
        disconnect_button,
        new_session_button,
        session_count,
        session_list,
        plan_drawer,
        transcript,
        jump_latest_button,
        approvals,
        composer,
        mode_select,
        model_select,
        notice,
        action_button,
    }
}

pub(crate) fn element(document: &Document, tag: &str, class: &str) -> Element {
    let element = document.create_element(tag).expect("create element");
    element.set_class_name(class);
    element
}

pub(crate) fn html(document: &Document, tag: &str, class: &str) -> HtmlElement {
    typed(document, tag, class)
}

pub(crate) fn typed<T: JsCast>(document: &Document, tag: &str, class: &str) -> T {
    let element = document.create_element(tag).expect("create element");
    element.set_class_name(class);
    element.dyn_into::<T>().expect("typed element")
}

pub(crate) fn clear(element: &Element) {
    while let Some(child) = element.first_child() {
        let _ = element.remove_child(&child);
    }
}
