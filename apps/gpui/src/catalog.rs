//! Workspace, session list and selected conversation.
use crate::chat::{self, Chat};
use crate::generated::{
    ApiErrorResponse, ProductEvent, ProductPreviewSession, ProductSession, ProductSessionStatus,
    ProductSessionsResponse, ProductWorkspace, ProductWorkspacesResponse,
};
use gpui::{prelude::*, *};
use gpui_kit::component::{
    ActiveTheme, Disableable,
    button::{Button, ButtonVariants},
    input::{Input, InputEvent, InputState},
};
use std::collections::HashMap;
use wasm_bindgen::prelude::*;

#[wasm_bindgen(raw_module = "./catalog.js")]
extern "C" {
    pub fn requested_catalog() -> bool;
    fn install_catalog(dispatch: JsValue);
    fn load_sessions(workspace: &str);
    fn preview(workspace: &str);
    fn show_preview(workspace: &str, id: &str, entry: &str, url: &str);
    fn update_catalog(workspaces: &str, selected: &str, sessions: &str);
    fn announce_catalog(message: &str, enabled: bool);
    fn visible_sessions(first: usize, end: usize);
}

struct Workspace {
    data: ProductWorkspace,
    focus: FocusHandle,
}

pub struct Catalog {
    chat: Option<Entity<Chat>>,
    drafts: HashMap<String, String>,
    session_focus: FocusHandle,
    focused_session: String,
    workspaces: Vec<Workspace>,
    selected: String,
    sessions: Vec<ProductSession>,
    loading: Vec<ProductSession>,
    search: Entity<InputState>,
    filtered: Vec<usize>,
    scroll: UniformListScrollHandle,
    message: &'static str,
    preview_focus: FocusHandle,
    preview_pending: bool,
}

fn status(session: &ProductSession) -> &'static str {
    match session.status {
        ProductSessionStatus::Idle => "空闲",
        ProductSessionStatus::Running => "进行中",
        ProductSessionStatus::Error => "出错",
        ProductSessionStatus::NeedsAttention => "待处理",
        ProductSessionStatus::Archived => "已归档",
    }
}

impl Catalog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("搜索会话标题"));
        cx.subscribe(&search, |view, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                view.filter(cx);
                view.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            }
        })
        .detach();
        let mut context = window.to_async(cx);
        let view = cx.weak_entity();
        let callback = Closure::wrap(Box::new(move |action: String, data: String| {
            context
                .update(|window, cx| {
                    view.update(cx, |view, cx| {
                        let result = view.handle(&action, &data, window, cx);
                        cx.notify();
                        result.unwrap_or_default()
                    })
                    .unwrap_or_default()
                })
                .unwrap_or_default()
        }) as Box<dyn FnMut(String, String) -> String>);
        install_catalog(callback.into_js_value());
        Self {
            workspaces: Vec::new(),
            selected: chat::requested_workspace(),
            chat: None,
            drafts: HashMap::new(),
            focused_session: String::new(),
            session_focus: cx.focus_handle(),
            sessions: Vec::new(),
            loading: Vec::new(),
            search,
            filtered: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            message: "正在加载工作区…",
            preview_focus: cx.focus_handle(),
            preview_pending: false,
        }
    }

    fn select(&mut self, id: &str) {
        if !self.workspaces.iter().any(|w| w.data.id == id) {
            return;
        }
        if self.selected != id {
            self.close();
            self.selected = id.to_owned();
            self.sessions.clear();
            self.filtered.clear();
            self.scroll = UniformListScrollHandle::new();
            self.message = "正在加载会话…";
        }
        self.accessibility();
        self.loading.clear();
        load_sessions(id);
    }

    fn filter(&mut self, cx: &App) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        self.filtered = self
            .sessions
            .iter()
            .enumerate()
            .filter(|(_, session)| {
                query.is_empty() || session.title.to_lowercase().contains(&query)
            })
            .map(|(index, _)| index)
            .collect();
        if !self.selected.is_empty() {
            self.message = if self.sessions.is_empty() {
                "暂无会话"
            } else if self.filtered.is_empty() {
                "没有匹配的会话"
            } else {
                ""
            };
        }
        self.accessibility();
    }

    fn accessibility(&self) {
        let workspaces: Vec<_> = self
            .workspaces
            .iter()
            .map(|w| (&w.data.id, &w.data.display_name))
            .collect();
        let sessions: Vec<_> = self
            .filtered
            .iter()
            .map(|index| &self.sessions[*index])
            .map(|s| (&s.id, &s.title, status(s)))
            .collect();
        update_catalog(
            &serde_json::json!(workspaces).to_string(),
            &self.selected,
            &serde_json::json!(sessions).to_string(),
        );
    }

    fn close(&mut self) {
        if self.chat.take().is_some() {
            chat::close_chat();
        }
    }

    fn open(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat.is_some() {
            return;
        }
        if let Some(session) = self.sessions.iter().find(|item| item.id == id) {
            let draft = self.drafts.remove(id).unwrap_or_default();
            self.chat = Some(cx.new(|cx| Chat::new(session, draft, window, cx)));
        }
    }

    fn open_preview(&mut self) {
        if self.selected.is_empty() || self.preview_pending {
            return;
        }
        self.preview_pending = true;
        preview(&self.selected);
    }

    fn handle(
        &mut self,
        action: &str,
        data: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if let Some(key) = action.strip_prefix("chat-") {
            return self.chat.as_ref()?.update(cx, |chat, cx| {
                let result = chat.handle(key, data, window, cx);
                cx.notify();
                result
            });
        }
        match action {
            "open" => self.open(data, window, cx),
            "focus-session" => {
                let ix = self
                    .filtered
                    .iter()
                    .position(|ix| self.sessions[*ix].id == data)?;
                self.focused_session = data.to_owned();
                self.scroll.scroll_to_item(ix, ScrollStrategy::Top);
                self.session_focus.focus(window, cx);
            }
            "back" => {
                let chat = self.chat.as_ref()?.read(cx);
                let draft = chat.editor.read(cx).value();
                if !draft.is_empty() {
                    self.drafts.insert(chat.session.clone(), draft.to_string());
                }
                self.close();
            }
            "workspaces" => {
                let response = serde_json::from_str::<ProductWorkspacesResponse>(data).ok()?;
                self.workspaces = response
                    .workspaces
                    .into_iter()
                    .map(|data| Workspace {
                        data,
                        focus: cx.focus_handle(),
                    })
                    .collect();
                let current = self
                    .workspaces
                    .iter()
                    .find(|w| w.data.id == self.selected)
                    .or_else(|| self.workspaces.first());
                if let Some(w) = current {
                    self.select(&w.data.id.clone());
                } else {
                    self.clear("暂无工作区");
                }
            }
            "sessions" => {
                let page = serde_json::from_str::<ProductSessionsResponse>(data).ok()?;
                if page
                    .sessions
                    .iter()
                    .any(|s| s.workspace_id != self.selected)
                {
                    return None;
                }
                self.loading.extend(page.sessions);
                if let Some(cursor) = page.next_cursor.flatten() {
                    return Some(format!("next:{cursor}"));
                }
                self.sessions = std::mem::take(&mut self.loading);
                self.filter(cx);
                if let Some(chat) = &self.chat {
                    let id = &chat.read(cx).session;
                    if let Some(session) = self.sessions.iter().find(|s| &s.id == id) {
                        if let Some(Some(binding)) = &session.runtime_binding {
                            chat::update_binding(&binding.latest_job_id);
                        }
                    } else {
                        self.close();
                    }
                } else if self.selected == chat::requested_workspace() {
                    self.open(&chat::requested_session(), window, cx);
                }
            }
            "search" => self.search.update(cx, |input, cx| input.focus(window, cx)),
            "select" => self.select(data),
            "focus" => self
                .workspaces
                .iter()
                .find(|w| w.data.id == data)?
                .focus
                .focus(window, cx),
            "focus-preview" => self.preview_focus.focus(window, cx),
            "preview" => self.open_preview(),
            "created" => {
                let session = serde_json::from_str::<ProductPreviewSession>(data).ok()?;
                show_preview(
                    &session.workspace_id,
                    &session.preview_id,
                    &session.entry,
                    &session.url,
                );
            }
            "closed" => self.preview_pending = false,
            "preview-error" => {
                self.preview_pending = false;
                self.message = "无法打开或关闭预览，请检查 index.html 和连接。";
            }
            "fact" => {
                return Some(
                    serde_json::from_str::<ProductEvent>(data)
                        .ok()?
                        .seq
                        .to_string(),
                );
            }
            "error" => return Some(serde_json::from_str::<ApiErrorResponse>(data).ok()?.code),
            "retry" => self.clear("连接中断，正在重新加载…"),
            "login" => self.clear("登录已失效，请返回连接测试页重新登录。"),
            _ => self.clear("无法读取工作区，请刷新重试。"),
        }
        Some("ok".into())
    }

    fn clear(&mut self, message: &'static str) {
        self.close();
        self.drafts.clear();
        self.workspaces.clear();
        self.selected.clear();
        self.sessions.clear();
        self.filtered.clear();
        self.loading.clear();
        self.message = message;
        self.accessibility();
        load_sessions("");
    }
}

impl Render for Catalog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(chat) = &self.chat {
            return div().size_full().child(chat.clone());
        }
        let enabled = !self.selected.is_empty() && !self.preview_pending;
        announce_catalog(self.message, enabled);
        let theme = cx.theme();
        let border = theme.border;
        let hover = theme.muted;
        let muted = theme.muted_foreground;
        let rail = div()
            .id("workspaces")
            .flex()
            .flex_col()
            .gap_2()
            .h_full()
            .w(px(275.))
            .p_4()
            .bg(theme.muted)
            .overflow_y_scroll()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .py_2()
                    .child("工作区"),
            )
            .children(self.workspaces.iter().map(|workspace| {
                let id = workspace.data.id.clone();
                Button::new(SharedString::from(id.clone()))
                    .label(workspace.data.display_name.clone())
                    .w_full()
                    .track_focus(&workspace.focus)
                    .when(id == self.selected, |button| button.primary())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.select(&id);
                        cx.notify();
                    }))
            }));
        let view = cx.entity();
        let sessions = uniform_list("sessions", self.filtered.len(), move |range, _, cx| {
            let catalog = view.read(cx);
            if range.end > 1 {
                visible_sessions(range.start, range.end);
            }
            range
                .map(|ix| {
                    let session = &catalog.sessions[catalog.filtered[ix]];
                    let id = session.id.clone();
                    let view = view.clone();
                    div()
                        .id(SharedString::from(id.clone()))
                        .cursor_pointer()
                        .hover(|d| d.bg(hover))
                        .when(catalog.focused_session == id, |d| {
                            d.track_focus(&catalog.session_focus).focus(|d| d.bg(hover))
                        })
                        .on_click(move |_, window, cx| {
                            view.update(cx, |catalog, cx| {
                                catalog.open(&id, window, cx);
                                cx.notify();
                            })
                        })
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .h_12()
                        .border_b_1()
                        .border_color(border)
                        .child(div().flex_1().truncate().child(session.title.clone()))
                        .child(div().text_sm().text_color(muted).child(status(session)))
                })
                .collect()
        })
        .track_scroll(&self.scroll)
        .w_full()
        .flex_1()
        .min_h_0();
        div()
            .size_full()
            .flex()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_sm()
            .child(rail)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .p_5()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("会话 · {}", self.filtered.len())),
                            )
                            .when(!self.selected.is_empty(), |header| {
                                header.child(
                                    Button::new("preview")
                                        .track_focus(&self.preview_focus)
                                        .label(if enabled {
                                            "预览 index.html"
                                        } else {
                                            "正在预览…"
                                        })
                                        .disabled(!enabled)
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.open_preview();
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(Input::new(&self.search))
                    .when(!self.message.is_empty(), |body| body.child(self.message))
                    .child(sessions),
            )
    }
}
