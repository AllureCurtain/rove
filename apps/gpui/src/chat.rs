use crate::conversation::{Conversation, Role, Row};
use crate::generated::{ProductMessage, ProductSession, ProductSessionStatus};
use gpui::{prelude::*, *};
use gpui_kit::component::text::TextView;
use gpui_kit::component::{
    ActiveTheme, Disableable,
    button::{Button, ButtonVariants},
    input::{InputEvent, Textarea, TextareaState},
};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(raw_module = "./chat.js")]
extern "C" {
    pub fn requested_workspace() -> String;
    pub fn requested_session() -> String;
    pub fn close_chat();
    pub fn update_binding(job: &str);
    fn open_chat(workspace: &str, session: &str, title: &str);
    fn back_to_catalog();
    fn is_composing() -> bool;
    fn send_message(content: &str);
    fn submit_action(job: &str, route: &str, id: &str, action: &str, mode: &str, feedback: &str);
    fn load_older(before: &str);
    fn show_rows(data: &str, start: usize);
    fn show_chat(
        status: &str,
        details: &str,
        gate: &str,
        stop: bool,
        older: bool,
        send: bool,
        accept: &str,
        revise: bool,
        end_discussion: bool,
        reject: bool,
        busy: bool,
    );
}

const ACTIONS: [&str; 9] = [
    "back",
    "older",
    "latest",
    "reject",
    "end-discussion",
    "revise",
    "accept",
    "stop",
    "send",
];

pub struct Chat {
    pub session: String,
    workspace: String,
    title: String,
    archived: bool,
    history: Conversation,
    scroll: ListState,
    pub editor: Entity<TextareaState>,
    focus: Vec<FocusHandle>,
    message: &'static str,
    warning: &'static str,
    sending: Option<String>,
    submitted: Option<String>,
    decision: Option<String>,
    ready: bool,
    connected: bool,
    older_pending: bool,
}

fn label(row: &Row) -> &'static str {
    match row.role {
        Role::User => "你",
        Role::Assistant => "Rove",
        Role::Notice => "提示",
    }
}

impl Chat {
    pub fn new(
        session: &ProductSession,
        draft: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .default_value(draft)
                .submit_on_enter(true)
                .placeholder("输入消息…")
        });
        cx.subscribe(&editor, |view, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                view.send(cx);
            }
            cx.notify();
        })
        .detach();
        let scroll = ListState::new(0, ListAlignment::Top, window.viewport_size().height);
        scroll.set_follow_mode(FollowMode::Tail);
        open_chat(&session.workspace_id, &session.id, &session.title);
        Self {
            session: session.id.clone(),
            workspace: session.workspace_id.clone(),
            title: session.title.clone(),
            archived: matches!(session.status, ProductSessionStatus::Archived),
            history: Conversation::default(),
            scroll,
            editor,
            focus: ACTIONS.iter().map(|_| cx.focus_handle()).collect(),
            message: "正在读取对话…",
            warning: "",
            sending: None,
            submitted: None,
            decision: None,
            ready: false,
            connected: false,
            older_pending: false,
        }
    }

    fn can_send(&self, cx: &App) -> bool {
        self.ready
            && !self.archived
            && self.sending.is_none()
            && !self.editor.read(cx).value().trim().is_empty()
    }

    fn send(&mut self, cx: &App) {
        if !self.can_send(cx) || is_composing() {
            return;
        }
        let draft = self.editor.read(cx).value().to_string();
        self.ready = false;
        self.warning = "";
        self.message = "正在发送…";
        self.sending = Some(draft.clone());
        send_message(draft.trim());
    }

    fn act(&mut self, action: &str, id: &str, mode: Option<&str>) -> Option<()> {
        if !self.connected || self.decision.is_some() {
            return None;
        }
        let turn = self.history.live()?;
        let (route, action_name, chosen_mode) = if action == "stop" {
            ("cancel", "cancel", "")
        } else {
            let gate = self.history.gate.as_ref()?;
            if id != gate.id {
                return None;
            }
            match action {
                "accept" => {
                    let _ = gate.accept?;
                    let chosen = mode.or(gate.accept_mode).unwrap_or("");
                    if gate.route == "plan-approvals"
                        && !gate.offered_modes.iter().any(|item| item.mode == chosen)
                    {
                        return None;
                    }
                    (gate.route, "approve", chosen)
                }
                "revise" if gate.revise => (gate.route, "revise", ""),
                "end-discussion" if gate.end_discussion => (gate.route, "end_discussion", ""),
                "reject" if gate.reject => (gate.route, "reject", ""),
                _ => return None,
            }
        };
        self.decision = Some(id.into());
        self.message = "正在核对执行结果…";
        submit_action(&turn.job, route, id, action_name, chosen_mode, "");
        Some(())
    }

    fn update_rows(&self, older: bool, incremental: bool) {
        let old = self.scroll.item_count();
        let count = self.history.rows().count();
        let start = if incremental {
            old.saturating_sub(1)
        } else {
            0
        };
        if older && count > old {
            self.scroll.splice(0..0, count - old);
        } else {
            if old != count {
                self.scroll
                    .splice(old.min(count)..old, count.saturating_sub(old));
            }
            if start < count.min(old) {
                self.scroll.remeasure_items(start..count.min(old));
            }
        }
        let rows = self
            .history
            .rows()
            .skip(start)
            .map(|row| (label(row), &row.text))
            .collect::<Vec<_>>();
        show_rows(&serde_json::json!(rows).to_string(), start);
    }

    fn disconnect(&mut self) {
        self.connected = false;
        self.decision = None;
        self.ready = false;
    }
    pub fn handle(
        &mut self,
        action: &str,
        data: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        match action {
            "editor" => self
                .editor
                .update(cx, |editor, cx| editor.focus(window, cx)),
            "focus" => {
                let key = data.strip_prefix("chat-")?;
                self.focus[ACTIONS.iter().position(|item| *item == key)?].focus(window, cx);
            }
            "send" => self.send(cx),
            "back" if self.sending.is_none() => back_to_catalog(),
            "accept" | "revise" | "end-discussion" | "reject" | "stop" => {
                self.act(action, data, None)?
            }
            "action-pending" => {
                self.older_pending = false;
                if self.decision.as_deref() != Some(data) {
                    return None;
                }
                self.disconnect();
            }
            "latest" => self.scroll.set_follow_mode(FollowMode::Tail),
            "older" if !self.older_pending => {
                load_older(&self.history.before?.to_string());
                self.older_pending = true;
            }
            "older-page" => {
                self.older_pending = false;
                self.history
                    .restore(&self.workspace, &self.session, data, true)?;
                self.update_rows(true, false);
            }
            "older-failed" => {
                self.older_pending = false;
                self.warning = "无法读取更早记录，请重试。";
            }
            "history" => {
                self.disconnect();
                self.history
                    .restore(&self.workspace, &self.session, data, false)?;
                self.update_rows(false, false);
                let job = self.history.turns.last().map(|turn| &turn.job);
                return Some(
                    serde_json::json!({"job": job, "live": self.history.live().is_some(),
                    "claimed": self.submitted.as_ref().is_some_and(|id| self.history.claimed(id))})
                    .to_string(),
                );
            }
            "ready" => {
                self.ready = true;
                self.message = if self.archived {
                    "会话已归档"
                } else {
                    self.history
                        .turns
                        .last()
                        .map_or("还没有消息", |turn| turn.status)
                };
            }
            "accepted" => {
                let response: ProductMessage = serde_json::from_str(data).ok()?;
                if response.product_session_id != self.session {
                    return None;
                }
                self.submitted = Some(response.id);
                self.message = "已入队，正在等待执行…";
                if self.sending.take().as_deref() == Some(self.editor.read(cx).value().as_ref()) {
                    self.editor
                        .update(cx, |editor, cx| editor.set_value("", window, cx));
                }
                self.scroll.set_follow_mode(FollowMode::Tail);
            }
            "waiting" => self.message = "消息已接收，等待关联任务。请刷新核对。",
            "unknown" => {
                self.sending = None;
                self.warning = "发送结果待核对，请先查看记录。";
            }
            "state" => {
                let cursor = self.history.reconcile(data)?;
                self.update_rows(false, false);
                return Some(cursor.to_string());
            }
            "connected" => {
                self.connected = true;
                self.message = if self.history.gate.is_some() {
                    "等待审批"
                } else if self.history.pending_input.is_some() {
                    "等待输入，请在 Rove 中回答。"
                } else {
                    "正在回复…"
                };
            }
            "retry" | "unavailable" => {
                self.disconnect();
                self.message = if action == "retry" {
                    "连接中断，正在恢复对话…"
                } else {
                    "无法核对会话，请刷新重试。"
                };
            }
            _ => {
                let seq = action.strip_prefix("event-")?.parse().ok()?;
                let next = self.history.event(seq, data)?;
                if matches!(next, "refresh" | "state") {
                    self.disconnect();
                    self.message = "正在核对任务状态…";
                } else if self.history.gate.is_none() && self.history.pending_input.is_none() {
                    self.decision = None;
                    self.message = "正在回复…";
                }
                if matches!(next, "chunk" | "message" | "refresh") {
                    self.update_rows(false, true);
                }
                return Some(next.into());
            }
        }
        Some("ok".into())
    }

    fn button(&self, action: &'static str, title: &'static str, cx: &Context<Self>) -> Button {
        let index = ACTIONS.iter().position(|item| *item == action).unwrap();
        let id = self
            .history
            .gate
            .as_ref()
            .filter(|_| matches!(action, "accept" | "revise" | "end-discussion" | "reject"))
            .map(|gate| gate.id.clone())
            .unwrap_or_default();
        Button::new(action)
            .label(title)
            .track_focus(&self.focus[index])
            .on_click(cx.listener(move |view, _, window, cx| {
                view.handle(action, &id, window, cx);
                cx.notify();
            }))
    }

    fn row(&self, index: usize, cx: &App) -> AnyElement {
        let Some(row) = self.history.rows().nth(index) else {
            return div().into_any_element();
        };
        let user = row.role == Role::User;
        let body = if row.role == Role::Assistant && !self.history.streaming_row(index) {
            // Keep incomplete deltas as plain text. Only parse settled Markdown.
            TextView::markdown(("answer", index), row.text.clone())
                .markdown_extensions(
                    gpui_kit::component::text::MarkdownExtensions::default().raw_html(false),
                )
                .link(|_, _| None)
                .on_link_click(|_, _, _, _| {})
                .image_source(|_| ImageSource::Custom(std::sync::Arc::new(|_, _| None)))
                .selectable(true)
                .scrollable(false)
                .into_any_element()
        } else {
            div()
                .max_w_full()
                .when(user, |d| d.px_4().py_3().rounded_lg().bg(cx.theme().muted))
                .child(row.text.clone())
                .into_any_element()
        };
        div()
            .w_full()
            .py_3()
            .flex()
            .flex_col()
            .gap_2()
            .when(user, |d| d.items_end())
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(label(row)),
            )
            .child(body)
            .into_any_element()
    }
}
impl Render for Chat {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self.connected && self.decision.is_none();
        let gate = self.history.gate.as_ref().filter(|_| enabled);
        let older = self.history.before.is_some() && !self.older_pending;
        let status = [self.history.partial.as_str(), self.warning, self.message]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("　");
        let send = self.can_send(cx);
        show_chat(
            &status,
            gate.map_or("", |g| &g.details),
            gate.map_or("", |g| &g.id),
            enabled,
            older,
            send,
            gate.and_then(|g| g.accept).unwrap_or_default(),
            gate.is_some_and(|g| g.revise),
            gate.is_some_and(|g| g.end_discussion),
            gate.is_some_and(|g| g.reject),
            self.sending.is_some(),
        );
        let view = cx.entity();
        let theme = cx.theme();
        let header = div()
            .w_full()
            .flex()
            .items_center()
            .gap_3()
            .border_b_1()
            .border_color(theme.border)
            .px_5()
            .py_3()
            .child(
                self.button("back", "返回会话", cx)
                    .disabled(self.sending.is_some()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.title.clone()),
            )
            .when(older, |d| d.child(self.button("older", "加载更早记录", cx)))
            .child(self.button("latest", "回到最新", cx));
        let panel = div()
            .w_full()
            .max_w(px(840.))
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_3()
            .px_5()
            .pb_4()
            .child(
                list(self.scroll.clone(), move |index, _, cx| {
                    view.read(cx).row(index, cx)
                })
                .flex_1()
                .min_h_0()
                .w_full(),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(status),
            )
            .when_some(gate, |d, gate| {
                d.child(
                    div()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .id("request")
                                .max_h_48()
                                .overflow_y_scroll()
                                .child(gate.details.clone()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_3()
                                .justify_end()
                                .when(gate.reject, |d| d.child(self.button("reject", "拒绝", cx)))
                                .when(gate.end_discussion, |d| {
                                    d.child(self.button("end-discussion", "结束讨论", cx))
                                })
                                .when(gate.revise, |d| {
                                    d.child(self.button("revise", "修改计划", cx))
                                })
                                .when_some(gate.accept, |d, title| {
                                    d.child(self.button("accept", title, cx).primary())
                                }),
                        ),
                )
            })
            .child(
                div()
                    .border_1()
                    .border_color(theme.border)
                    .rounded_lg()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(Textarea::new(&self.editor))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child("Enter 发送　Shift + Enter 换行"),
                            )
                            .when(enabled, |d| d.child(self.button("stop", "停止", cx)))
                            .when(!enabled, |d| {
                                d.child(self.button("send", "发送", cx).primary().disabled(!send))
                            }),
                    ),
            );
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_sm()
            .child(header)
            .child(panel)
    }
}
