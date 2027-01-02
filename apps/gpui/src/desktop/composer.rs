use gpui::prelude::FluentBuilder;
use gpui::{
    Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window,
};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::{ActiveTheme, Disableable, IconName, Sizable};

use super::session::{Decision, Session};

impl Session {
    fn controls(&self, cx: &Context<Self>) -> Div {
        let muted = cx.theme().muted_foreground;
        let live = self.chat.live();
        let status = gpui::div()
            .flex_1()
            .min_w_0()
            .truncate()
            .text_xs()
            .text_color(muted)
            .child(if self.status.is_empty() {
                "Shift + Enter 换行"
            } else {
                self.status
            });
        let row = gpui::div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                Button::new("attach")
                    .small()
                    .ghost()
                    .icon(IconName::File)
                    .label("添加附件")
                    .loading(self.uploading)
                    .disabled(self.busy() || self.navigating || self.draft.attachments.len() >= 32)
                    .on_click(cx.listener(|s, _, w, cx| s.attach(w, cx))),
            )
            .child(status);
        if let Some(turn) = live {
            let job = turn.job.clone();
            row.child(
                Button::new("stop")
                    .primary()
                    .icon(IconName::Square)
                    .label("停止")
                    .disabled(!self.connected || self.writing || self.navigating)
                    .on_click(
                        cx.listener(move |s, _, w, cx| s.act(&job, "", Decision::Stop, w, cx)),
                    ),
            )
        } else {
            row.child(
                Button::new("send")
                    .primary()
                    .icon(IconName::ArrowUp)
                    .label("发送")
                    .loading(self.writing)
                    .disabled(!self.can_send(cx))
                    .on_click(cx.listener(|s, _, w, cx| s.send(w, cx))),
            )
        }
    }

    fn decision(&self, cx: &Context<Self>) -> Option<Div> {
        let job = self.chat.live()?.job.clone();
        let feedback_composing = self.feedback.read(cx).is_composing();
        let disabled = self.writing || self.navigating || !self.connected;
        let panel = gpui::div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_lg()
            .bg(cx.theme().muted);
        let details = gpui::div()
            .id("request")
            .w_full()
            .max_h(gpui::px(148.))
            .overflow_y_scroll();
        let controls = gpui::div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .justify_end();
        if let Some(gate) = &self.chat.gate {
            let id = gate.id.clone();
            let gate_disabled = disabled || feedback_composing;
            let feedback_label = if gate.route == "plan-approvals" {
                "计划反馈（可选）"
            } else {
                "拒绝原因（可选）"
            };
            let controls = if gate.route == "plan-approvals" {
                let job_reject = job.clone();
                let id_reject = id.clone();
                let job_end = job.clone();
                let id_end = id.clone();
                let job_revise = job.clone();
                let id_revise = id.clone();
                let controls = controls
                    .when(gate.reject, |d| {
                        d.child(
                            Button::new("deny")
                                .label("拒绝")
                                .disabled(gate_disabled)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    let feedback = s.feedback_text(cx);
                                    s.act(
                                        &job_reject,
                                        &id_reject,
                                        Decision::Plan {
                                            action: "reject",
                                            mode: None,
                                            feedback,
                                        },
                                        w,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(gate.end_discussion, |d| {
                        d.child(
                            Button::new("end-discussion")
                                .label("结束讨论")
                                .disabled(gate_disabled)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    let feedback = s.feedback_text(cx);
                                    s.act(
                                        &job_end,
                                        &id_end,
                                        Decision::Plan {
                                            action: "end_discussion",
                                            mode: None,
                                            feedback,
                                        },
                                        w,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when(gate.revise, |d| {
                        d.child(
                            Button::new("revise")
                                .label("修改计划")
                                .disabled(gate_disabled)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    let feedback = s.feedback_text(cx);
                                    s.act(
                                        &job_revise,
                                        &id_revise,
                                        Decision::Plan {
                                            action: "revise",
                                            mode: None,
                                            feedback,
                                        },
                                        w,
                                        cx,
                                    );
                                })),
                        )
                    });
                controls.children(gate.offered_modes.iter().enumerate().map(|(idx, option)| {
                    let job = job.clone();
                    let id = id.clone();
                    let mode = option.mode;
                    let button_id = if idx == 0 {
                        SharedString::from("approve")
                    } else {
                        SharedString::from(format!("approve-{mode}"))
                    };
                    let button = Button::new(button_id)
                        .label(option.label)
                        .disabled(gate_disabled)
                        .on_click(cx.listener(move |s, _, w, cx| {
                            let feedback = s.feedback_text(cx);
                            s.act(
                                &job,
                                &id,
                                Decision::Plan {
                                    action: "approve",
                                    mode: Some(mode),
                                    feedback,
                                },
                                w,
                                cx,
                            );
                        }));
                    if idx == 0 { button.primary() } else { button }
                }))
            } else {
                let job_reject = job.clone();
                let id_reject = id.clone();
                controls
                    .when(gate.reject, |d| {
                        d.child(
                            Button::new("deny")
                                .label("拒绝")
                                .disabled(gate_disabled)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    let feedback = s.feedback_text(cx);
                                    s.act(
                                        &job_reject,
                                        &id_reject,
                                        Decision::RejectTool { feedback },
                                        w,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .when_some(gate.accept, |d, label| {
                        d.child(
                            Button::new("approve")
                                .primary()
                                .label(label)
                                .disabled(gate_disabled)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.act(&job, &id, Decision::ApproveTool, w, cx);
                                })),
                        )
                    })
            };
            return Some(
                panel
                    .child(details.child(gate.details.clone()))
                    .child(
                        Input::new(&self.feedback)
                            .id("gate-feedback")
                            .aria_label(feedback_label),
                    )
                    .child(controls),
            );
        }
        let input = self.chat.pending_input.as_ref()?;
        let id = input.input_id.clone();
        let options = input
            .options
            .as_ref()
            .and_then(|items| items.as_deref())
            .unwrap_or_default();
        let details = details
            .child(
                gpui::div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(input.prompt.clone()),
            )
            .children(options.iter().map(|option| {
                let answer = self.answer.clone();
                let label = option.label.clone();
                Button::new(SharedString::from(option.id.clone()))
                    .small()
                    .label(label.clone())
                    .disabled(disabled)
                    .when_some(option.description.clone().flatten(), |b, desc| {
                        b.tooltip(desc)
                    })
                    .on_click(move |_, window, cx| {
                        answer.update(cx, |a, cx| a.set_value(label.clone(), window, cx))
                    })
            }));
        let answer = self.answer.read(cx);
        Some(
            panel.child(details).child(
                controls
                    .child(
                        gpui::div().flex_1().child(
                            Input::new(&self.answer)
                                .id("answer-input")
                                .aria_label("回答问题"),
                        ),
                    )
                    .child(
                        Button::new("answer")
                            .primary()
                            .label("提交回答")
                            .disabled(
                                disabled
                                    || answer.value().trim().is_empty()
                                    || answer.is_composing(),
                            )
                            .on_click(cx.listener(move |s, _, w, cx| {
                                let answer = s.answer.read(cx);
                                if !answer.is_composing() {
                                    s.act(
                                        &job,
                                        &id,
                                        Decision::Answer(answer.value().to_string()),
                                        w,
                                        cx,
                                    );
                                }
                            })),
                    ),
            ),
        )
    }

    fn composer(&self, cx: &Context<Self>) -> Div {
        let files = &self.draft.attachments;
        let attachments = gpui::div()
            .id("attachments")
            .max_h_20()
            .overflow_y_scroll()
            .children(files.iter().map(|file| {
                let id = file.id.clone();
                let label = if file.warnings.is_empty() {
                    file.name.clone()
                } else {
                    format!("{} · 请核对敏感内容或文件类型", file.name)
                };
                Button::new(SharedString::from(id.clone()))
                    .small()
                    .icon(IconName::Close)
                    .label(label)
                    .tooltip("移除附件")
                    .disabled(self.writing)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.draft.attachments.retain(|file| file.id != id);
                        cx.notify();
                    }))
            }));
        gpui::div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .border_1()
            .rounded_xl()
            .border_color(cx.theme().border)
            .p_3()
            .when(!files.is_empty(), |d| d.child(attachments))
            .child(
                Textarea::new(&self.editor)
                    .appearance(false)
                    .aria_label("消息")
                    .accessibility_id("message"),
            )
            .child(self.controls(cx))
    }
}

impl Render for Session {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let empty = self.chat.turns.is_empty() && self.connected && !self.archived;
        let footer = gpui::div()
            .w_full()
            .max_w(gpui::px(880.))
            .px_5()
            .pb_5()
            .flex()
            .flex_col()
            .gap_2()
            .when_some(self.warning, |d, error| {
                d.child(gpui::div().text_color(theme.danger).child(error))
            })
            .when(!self.chat.partial.is_empty(), |d| {
                d.child(
                    gpui::div()
                        .text_color(theme.warning)
                        .child(self.chat.partial.clone()),
                )
            })
            .when_some(self.decision(cx), |d, panel| d.child(panel))
            .when(self.recovery_required(), |d| {
                d.child(
                    gpui::div()
                        .text_color(theme.warning)
                        .child("请在桌面正式版中处理这次任务，或新建会话继续。"),
                )
            })
            .when(!self.archived, |d| d.child(self.composer(cx)))
            .when(self.archived, |d| {
                d.child(
                    gpui::div()
                        .text_color(theme.muted_foreground)
                        .child(self.status),
                )
            });
        gpui::div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .items_center()
            .when(self.chat.before.is_some(), |d| {
                d.child(
                    Button::new("older")
                        .ghost()
                        .small()
                        .label("加载更早记录")
                        .loading(self.older)
                        .disabled(self.older)
                        .on_click(cx.listener(|view, _, w, cx| view.older_page(w, cx))),
                )
            })
            .when(empty, |d| {
                d.child(
                    gpui::div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .text_2xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("想在这个项目里做什么？"),
                )
            })
            .when(!empty, |d| d.child(self.timeline.clone()))
            .child(footer)
    }
}
