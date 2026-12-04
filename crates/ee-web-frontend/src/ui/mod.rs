//! DOM layer for the web client.
//!
//! Everything is built from text nodes and elements; there is no `innerHTML`,
//! no script injection, and no policy. Agent text is untrusted input and is
//! always inserted with `set_text_content` or `create_text_node`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{
    Event, HtmlButtonElement, HtmlElement, HtmlInputElement, HtmlSelectElement,
    HtmlTextAreaElement, KeyboardEvent, Node, Storage,
};

use crate::client::Runtime;
use crate::model::AppModel;

mod layout;
mod markdown;
mod render;

pub(crate) use render::render;

/// Pure client-side presentation preferences (never sent over the wire).
#[derive(Debug, Clone)]
pub(crate) struct UiPrefs {
    pub(crate) sidebar_open: bool,
    pub(crate) plan_expanded: bool,
    pub(crate) popover_open: bool,
    pub(crate) token_visible: bool,
    pub(crate) switching_token: bool,
    pub(crate) pinned_to_bottom: bool,
    pub(crate) open_thoughts: HashSet<usize>,
}

impl Default for UiPrefs {
    fn default() -> Self {
        let wide_viewport = web_sys::window()
            .and_then(|window| window.inner_width().ok())
            .and_then(|width| width.as_f64())
            .is_none_or(|width| width > 768.0);
        Self {
            sidebar_open: wide_viewport,
            plan_expanded: false,
            popover_open: false,
            token_visible: false,
            switching_token: false,
            pinned_to_bottom: true,
            open_thoughts: HashSet::new(),
        }
    }
}

/// Stable references to the rendered layout.
#[derive(Clone)]
pub(crate) struct Elements {
    pub(crate) auth_view: HtmlElement,
    pub(crate) auth_notice: HtmlElement,
    pub(crate) token_input: HtmlInputElement,
    pub(crate) token_toggle: HtmlButtonElement,
    pub(crate) connect_button: HtmlButtonElement,
    pub(crate) auth_cancel_button: HtmlButtonElement,
    pub(crate) workspace: HtmlElement,
    pub(crate) sidebar: HtmlElement,
    pub(crate) sidebar_backdrop: HtmlElement,
    pub(crate) sidebar_toggle: HtmlButtonElement,
    pub(crate) breadcrumb: HtmlElement,
    pub(crate) plan_toggle: HtmlButtonElement,
    pub(crate) conn_pill: HtmlButtonElement,
    pub(crate) conn_dot: HtmlElement,
    pub(crate) conn_label: HtmlElement,
    pub(crate) conn_popover: HtmlElement,
    pub(crate) popover_meta: HtmlElement,
    pub(crate) popover_mode: HtmlElement,
    pub(crate) switch_token_button: HtmlButtonElement,
    pub(crate) disconnect_button: HtmlButtonElement,
    pub(crate) new_session_button: HtmlButtonElement,
    pub(crate) session_count: HtmlElement,
    pub(crate) session_list: HtmlElement,
    pub(crate) plan_drawer: HtmlElement,
    pub(crate) transcript: HtmlElement,
    pub(crate) jump_latest_button: HtmlButtonElement,
    pub(crate) approvals: HtmlElement,
    pub(crate) composer: HtmlTextAreaElement,
    pub(crate) mode_select: HtmlSelectElement,
    pub(crate) model_select: HtmlSelectElement,
    pub(crate) notice: HtmlElement,
    pub(crate) action_button: HtmlButtonElement,
}

pub(crate) fn session_storage() -> Option<Storage> {
    web_sys::window()?.session_storage().ok().flatten()
}

/// Builds the layout once and wires event handlers.
pub(crate) fn start() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Some(document) = window.document() else {
        return;
    };
    let Some(app) = document.get_element_by_id("app") else {
        return;
    };
    layout::clear(&app);

    let elements = layout::build(&document, &app);
    let model = Rc::new(RefCell::new(AppModel::new()));
    let runtime = Runtime::new(model, elements.clone());

    let search = window.location().search().unwrap_or_default();
    let from_url = search
        .trim_start_matches('?')
        .split('&')
        .find_map(|pair| pair.strip_prefix("token="))
        .map(str::to_string);
    let stored =
        session_storage().and_then(|storage| storage.get_item("ee-web-token").ok().flatten());
    if let Some(token) = from_url.or(stored) {
        elements.token_input.set_value(&token);
    }

    wire_auth_handlers(&runtime);
    wire_header_and_sidebar_handlers(&runtime, &document);
    wire_composer_and_scroll_handlers(&runtime);

    render(&runtime);
}

fn wire_auth_handlers(runtime: &Runtime) {
    {
        let rt = runtime.clone();
        let input = runtime.elements.token_input.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            rt.prefs.borrow_mut().switching_token = false;
            rt.connect(input.value());
        });
        runtime
            .elements
            .connect_button
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("connect listener");
        click.forget();
    }
    {
        let rt = runtime.clone();
        let input = runtime.elements.token_input.clone();
        let keydown = Closure::<dyn FnMut(KeyboardEvent)>::new(move |event: KeyboardEvent| {
            if event.key() == "Enter" {
                event.prevent_default();
                rt.prefs.borrow_mut().switching_token = false;
                rt.connect(input.value());
            }
        });
        runtime
            .elements
            .token_input
            .add_event_listener_with_callback("keydown", keydown.as_ref().unchecked_ref())
            .expect("token keydown listener");
        keydown.forget();
    }
    {
        let rt = runtime.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            let mut prefs = rt.prefs.borrow_mut();
            prefs.token_visible = !prefs.token_visible;
            drop(prefs);
            rt.schedule_render();
        });
        runtime
            .elements
            .token_toggle
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("token toggle listener");
        click.forget();
    }
    {
        let rt = runtime.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            rt.prefs.borrow_mut().switching_token = false;
            rt.schedule_render();
        });
        runtime
            .elements
            .auth_cancel_button
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("auth cancel listener");
        click.forget();
    }
}

fn wire_header_and_sidebar_handlers(runtime: &Runtime, document: &web_sys::Document) {
    {
        let rt = runtime.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            let mut prefs = rt.prefs.borrow_mut();
            prefs.sidebar_open = !prefs.sidebar_open;
            drop(prefs);
            rt.schedule_render();
        });
        runtime
            .elements
            .sidebar_toggle
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("sidebar toggle listener");
        click.forget();
    }
    {
        let rt = runtime.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            rt.prefs.borrow_mut().sidebar_open = false;
            rt.schedule_render();
        });
        runtime
            .elements
            .sidebar_backdrop
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("backdrop listener");
        click.forget();
    }
    {
        let rt = runtime.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            let mut prefs = rt.prefs.borrow_mut();
            prefs.plan_expanded = !prefs.plan_expanded;
            drop(prefs);
            rt.schedule_render();
        });
        runtime
            .elements
            .plan_toggle
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("header plan toggle listener");
        click.forget();
    }
    {
        let rt = runtime.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            let mut prefs = rt.prefs.borrow_mut();
            prefs.popover_open = !prefs.popover_open;
            drop(prefs);
            rt.schedule_render();
        });
        runtime
            .elements
            .conn_pill
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("conn pill listener");
        click.forget();
    }
    {
        let rt = runtime.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            {
                let mut prefs = rt.prefs.borrow_mut();
                prefs.popover_open = false;
                prefs.switching_token = true;
            }
            rt.schedule_render();
        });
        runtime
            .elements
            .switch_token_button
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("switch token listener");
        click.forget();
    }
    {
        let rt = runtime.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            rt.prefs.borrow_mut().switching_token = false;
            rt.disconnect();
        });
        runtime
            .elements
            .disconnect_button
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("disconnect listener");
        click.forget();
    }
    {
        let rt = runtime.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            rt.model.borrow_mut().new_session();
            {
                let mut prefs = rt.prefs.borrow_mut();
                prefs.pinned_to_bottom = true;
                prefs.open_thoughts.clear();
            }
            rt.flush_outbound();
            rt.schedule_render();
        });
        runtime
            .elements
            .new_session_button
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("new session listener");
        click.forget();
    }
    {
        let rt = runtime.clone();
        let popover = runtime.elements.conn_popover.clone();
        let pill = runtime.elements.conn_pill.clone();
        let click_away = Closure::<dyn FnMut(Event)>::new(move |event: Event| {
            if !rt.prefs.borrow().popover_open {
                return;
            }
            let target_node = event.target().and_then(|target| target.dyn_into::<Node>().ok());
            let inside_popover = popover.contains(target_node.as_ref());
            let inside_pill = pill.contains(target_node.as_ref());
            if !inside_popover && !inside_pill {
                rt.prefs.borrow_mut().popover_open = false;
                rt.schedule_render();
            }
        });
        document
            .add_event_listener_with_callback("click", click_away.as_ref().unchecked_ref())
            .expect("popover click-away listener");
        click_away.forget();
    }
    {
        let rt = runtime.clone();
        let keydown = Closure::<dyn FnMut(KeyboardEvent)>::new(move |event: KeyboardEvent| {
            if event.key() == "Escape" {
                let mut changed = false;
                {
                    let mut prefs = rt.prefs.borrow_mut();
                    if prefs.popover_open {
                        prefs.popover_open = false;
                        changed = true;
                    }
                    if prefs.switching_token && rt.model.borrow().view().is_connected {
                        prefs.switching_token = false;
                        changed = true;
                    }
                }
                if changed {
                    rt.schedule_render();
                }
            }
        });
        document
            .add_event_listener_with_callback("keydown", keydown.as_ref().unchecked_ref())
            .expect("escape listener");
        keydown.forget();
    }
}

fn wire_composer_and_scroll_handlers(runtime: &Runtime) {
    {
        let rt = runtime.clone();
        let composer = runtime.elements.composer.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            let is_running = rt.model.borrow().view().is_running;
            if is_running {
                rt.model.borrow_mut().interrupt();
            } else {
                let text = composer.value();
                rt.model.borrow_mut().send_task(&text);
                composer.set_value("");
                rt.prefs.borrow_mut().pinned_to_bottom = true;
            }
            rt.flush_outbound();
            rt.schedule_render();
        });
        runtime
            .elements
            .action_button
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("action cta listener");
        click.forget();
    }
    {
        let rt = runtime.clone();
        let composer = runtime.elements.composer.clone();
        let keydown = Closure::<dyn FnMut(KeyboardEvent)>::new(move |event: KeyboardEvent| {
            if event.key() == "Enter" && !event.shift_key() {
                event.prevent_default();
                let text = composer.value();
                rt.model.borrow_mut().send_task(&text);
                composer.set_value("");
                rt.prefs.borrow_mut().pinned_to_bottom = true;
                rt.flush_outbound();
                rt.schedule_render();
            }
        });
        runtime
            .elements
            .composer
            .add_event_listener_with_callback("keydown", keydown.as_ref().unchecked_ref())
            .expect("composer keydown listener");
        keydown.forget();
    }
    {
        let rt = runtime.clone();
        let select = runtime.elements.mode_select.clone();
        let change = Closure::<dyn FnMut()>::new(move || {
            let mode_id = select.value();
            if !mode_id.is_empty() {
                rt.model.borrow_mut().set_mode(&mode_id);
                rt.flush_outbound();
                rt.schedule_render();
            }
        });
        runtime
            .elements
            .mode_select
            .add_event_listener_with_callback("change", change.as_ref().unchecked_ref())
            .expect("mode select listener");
        change.forget();
    }
    {
        let rt = runtime.clone();
        let select = runtime.elements.model_select.clone();
        let change = Closure::<dyn FnMut()>::new(move || {
            let model_id = select.value();
            if !model_id.is_empty() {
                rt.model.borrow_mut().set_model(&model_id);
                rt.flush_outbound();
                rt.schedule_render();
            }
        });
        runtime
            .elements
            .model_select
            .add_event_listener_with_callback("change", change.as_ref().unchecked_ref())
            .expect("model select listener");
        change.forget();
    }
    {
        let rt = runtime.clone();
        let transcript = runtime.elements.transcript.clone();
        let scroll = Closure::<dyn FnMut()>::new(move || {
            let distance =
                transcript.scroll_height() - transcript.client_height() - transcript.scroll_top();
            let pinned = distance <= 64;
            let changed = {
                let mut prefs = rt.prefs.borrow_mut();
                if prefs.pinned_to_bottom != pinned {
                    prefs.pinned_to_bottom = pinned;
                    true
                } else {
                    false
                }
            };
            if changed {
                if pinned {
                    let _ = rt.elements.jump_latest_button.set_attribute("hidden", "");
                } else {
                    let _ = rt.elements.jump_latest_button.remove_attribute("hidden");
                }
            }
        });
        runtime
            .elements
            .transcript
            .add_event_listener_with_callback("scroll", scroll.as_ref().unchecked_ref())
            .expect("transcript scroll listener");
        scroll.forget();
    }
    {
        let rt = runtime.clone();
        let click = Closure::<dyn FnMut()>::new(move || {
            rt.prefs.borrow_mut().pinned_to_bottom = true;
            rt.elements.transcript.set_scroll_top(rt.elements.transcript.scroll_height());
            let _ = rt.elements.jump_latest_button.set_attribute("hidden", "");
        });
        runtime
            .elements
            .jump_latest_button
            .add_event_listener_with_callback("click", click.as_ref().unchecked_ref())
            .expect("jump latest listener");
        click.forget();
    }
}
