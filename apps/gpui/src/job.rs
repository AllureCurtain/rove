use crate::approval::ApprovalState;
use gpui::{prelude::*, *};
use gpui_kit::component::{
    ActiveTheme,
    button::{Button, ButtonVariants},
};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(raw_module = "./job.js")]
extern "C" {
    #[wasm_bindgen(js_name = requestedJob)]
    pub fn requested_job() -> Option<String>;
    fn connect(job: &str, dispatch: JsValue);
    fn display(message: &str, description: &str, pending: bool);
    fn submit(call: &str, decision: &str);
}

pub struct JobView {
    state: ApprovalState,
    approve: FocusHandle,
    reject: FocusHandle,
}

impl JobView {
    pub fn new(job: String, window: &Window, cx: &mut Context<Self>) -> Self {
        let mut context = window.to_async(cx);
        let view = cx.weak_entity();
        let dispatch = Closure::wrap(Box::new(move |action: String, data: String| {
            context
                .update(|window, cx| {
                    view.update(cx, |view, cx| {
                        let response = view.handle(&action, &data, window, cx);
                        cx.notify();
                        response
                    })
                    .unwrap_or_default()
                })
                .unwrap_or_default()
        }) as Box<dyn FnMut(String, String) -> String>);
        connect(&job, dispatch.into_js_value());
        Self {
            state: ApprovalState::new(job),
            approve: cx.focus_handle(),
            reject: cx.focus_handle(),
        }
    }

    fn decide(&mut self, decision: &str, cx: &mut Context<Self>) {
        if let Some(call) = self.state.begin_decision() {
            submit(&call, decision);
            cx.notify();
        }
    }

    fn handle(
        &mut self,
        action: &str,
        data: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        match action {
            "focus-approve" => self.approve.focus(window, cx),
            "focus-reject" => self.reject.focus(window, cx),
            "approve" | "reject" => self.decide(action, cx),
            _ => return self.state.update(action, data),
        }
        String::new()
    }
}

impl Render for JobView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        display(
            self.state.message,
            &self.state.description,
            self.state.can_decide(),
        );
        let theme = cx.theme();
        div()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .flex()
            .justify_center()
            .items_center()
            .p_5()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .p_5()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("工具审批"))
                    .child(self.state.message)
                    .when(!self.state.description.is_empty(), |card| {
                        card.child(div().text_sm().child(self.state.description.clone()))
                    })
                    .when(self.state.can_decide(), |card| {
                        card.child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_3()
                                .child(
                                    Button::new("reject")
                                        .label("拒绝")
                                        .track_focus(&self.reject)
                                        .on_click(
                                            cx.listener(|view, _, _, cx| view.decide("reject", cx)),
                                        ),
                                )
                                .child(
                                    Button::new("approve")
                                        .primary()
                                        .label("允许一次")
                                        .track_focus(&self.approve)
                                        .on_click(
                                            cx.listener(|view, _, _, cx| {
                                                view.decide("approve", cx)
                                            }),
                                        ),
                                ),
                        )
                    }),
            )
    }
}
