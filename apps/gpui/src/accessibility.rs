//! Browser semantics for the single GPUI probe window.
use crate::transcript::Transcript;
use gpui::{Context, Window};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(raw_module = "./accessibility.js")]
extern "C" {
    fn install(dispatch: JsValue);
    #[wasm_bindgen(js_name = showAction)]
    pub fn show_action(action: &str);
    pub fn restore(text: &str, question: bool);
    pub fn append(text: &str);
    pub fn restart();
}

pub fn connect(window: &Window, cx: &Context<Transcript>) {
    let mut context = window.to_async(cx);
    let view = cx.weak_entity();
    let dispatch = Closure::wrap(Box::new(move |command: String| {
        let _ = context.update(|window, cx| {
            let _ = view.update(cx, |view, cx| match command.as_str() {
                "focus-latest" => view.latest_focus.focus(window, cx),
                "focus-playback" => view.playback_focus.focus(window, cx),
                "draft" => view.draft.update(cx, |input, cx| input.focus(window, cx)),
                "latest" => {
                    view.latest();
                    cx.notify();
                }
                "playback" => view.toggle(cx),
                _ => {}
            });
        });
    }) as Box<dyn FnMut(String)>);
    install(dispatch.into_js_value());
}
