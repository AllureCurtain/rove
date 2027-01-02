//! One session owns its transport task. Switching sessions drops the old reader.
mod reader;

use reader::{Reader, load_page};

use gpui::{App, AppContext, Context, Entity, EventEmitter, PathPromptOptions, Task, Window};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use tokio::runtime::Handle;
use tokio_util::context::TokioContext;
use uuid::Uuid;

use super::api::{Api, Attachment, Receipt};
use super::timeline::Timeline;
use crate::conversation::Conversation;
use crate::generated::{ProductSession, ProductSessionStatus};

const INVALID: &str = "会话记录暂时无法核对，请刷新重试。";

#[derive(Clone, Default)]
pub(super) struct Draft {
    text: String,
    pub attachments: Vec<Attachment>,
    retry: Option<Submission>,
    awaiting: Option<Receipt>,
}

impl Draft {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
            && self.attachments.is_empty()
            && self.retry.is_none()
            && self.awaiting.is_none()
    }
}

#[derive(Clone)]
struct Submission {
    key: String,
    text: String,
    attachments: Vec<Attachment>,
}

impl Draft {
    fn submit(&mut self, text: String) -> Submission {
        if let Some(last) = &self.retry
            && last.text == text
            && last.attachments == self.attachments
        {
            return last.clone();
        }
        let submission = Submission {
            key: Uuid::new_v4().to_string(),
            text,
            attachments: self.attachments.clone(),
        };
        self.retry = Some(submission.clone());
        submission
    }
}

pub(super) struct SessionChanged;
impl EventEmitter<SessionChanged> for Session {}

pub(super) struct Session {
    pub id: String,
    pub title: String,
    workspace: String,
    pub archived: bool,
    needs_recovery: bool,
    api: Api,
    runtime: Handle,
    reader: Option<Task<()>>,
    pub chat: Conversation,
    pub timeline: Entity<Timeline>,
    pub editor: Entity<TextareaState>,
    pub answer: Entity<InputState>,
    pub feedback: Entity<InputState>,
    pub draft: Draft,
    pub status: &'static str,
    pub warning: Option<&'static str>,
    pub connected: bool,
    pub older: bool,
    pub writing: bool,
    pub uploading: bool,
    pub navigating: bool,
}

impl Session {
    pub fn new(
        api: Api,
        runtime: Handle,
        session: &ProductSession,
        mut draft: Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 5)
                .submit_on_enter(true)
                .default_value(std::mem::take(&mut draft.text))
                .placeholder("描述你想完成的任务…")
        });
        cx.subscribe_in(&editor, window, |view, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                view.send(window, cx);
            }
            cx.notify();
        })
        .detach();
        let answer = cx.new(|cx| InputState::new(window, cx).placeholder("输入回答"));
        cx.subscribe(&answer, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let feedback =
            cx.new(|cx| InputState::new(window, cx).placeholder("可选：补充修改意见或拒绝原因…"));
        cx.subscribe(&feedback, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let mut view = Self {
            api,
            runtime,
            id: session.id.clone(),
            workspace: session.workspace_id.clone(),
            title: session.title.clone(),
            archived: matches!(session.status, ProductSessionStatus::Archived),
            needs_recovery: matches!(
                session.status,
                ProductSessionStatus::Error | ProductSessionStatus::NeedsAttention
            ),
            reader: None,
            chat: Conversation::default(),
            timeline: cx.new(Timeline::new),
            editor,
            answer,
            feedback,
            draft,
            status: "",
            warning: None,
            connected: false,
            older: false,
            writing: false,
            uploading: false,
            navigating: false,
        };
        view.focus(window, cx);
        view.refresh(window, cx);
        view
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if !self.archived {
            self.editor
                .update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    pub fn metadata(&mut self, session: &ProductSession, cx: &mut Context<Self>) {
        self.archived = matches!(session.status, ProductSessionStatus::Archived);
        self.needs_recovery = matches!(
            session.status,
            ProductSessionStatus::Error | ProductSessionStatus::NeedsAttention
        );
        self.title = session.title.clone();
        cx.notify();
    }

    pub fn recovery_required(&self) -> bool {
        self.needs_recovery && self.connected && self.chat.live().is_none()
    }

    pub fn busy(&self) -> bool {
        self.writing || self.uploading
    }

    pub fn draft(&self, cx: &App) -> Draft {
        Draft {
            text: self.editor.read(cx).value().to_string(),
            ..self.draft.clone()
        }
    }

    pub fn can_send(&self, cx: &App) -> bool {
        let editor = self.editor.read(cx);
        self.connected
            && !self.archived
            && !self.needs_recovery
            && !self.busy()
            && !self.navigating
            && self.chat.live().is_none()
            && !editor.is_composing()
            && !editor.value().trim().is_empty()
    }

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_send(cx) {
            return;
        }
        let text = self.editor.read(cx).value().to_string();
        let submission = self.draft.submit(text);
        self.reader = None;
        self.writing = true;
        self.connected = false;
        self.warning = None;
        self.status = "正在发送…";
        cx.notify();
        let api = self.api.clone();
        let id = self.id.clone();
        let task = self.runtime.spawn(async move {
            api.send(
                &id,
                submission.text.trim(),
                &submission.key,
                &submission.attachments,
            )
            .await
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await.unwrap_or(Err(INVALID));
            let _ = this.update_in(cx, |view, window, cx| {
                view.writing = false;
                match result {
                    Ok(receipt) => {
                        view.draft.awaiting = Some(receipt);
                        if let Some(sent) = view.draft.retry.take() {
                            if view.editor.read(cx).value().as_ref() == sent.text {
                                view.editor
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                            }
                            view.draft
                                .attachments
                                .retain(|a| !sent.attachments.contains(a));
                        }
                        cx.emit(SessionChanged);
                    }
                    Err(message) => view.warning = Some(message),
                }
                view.refresh(window, cx);
            });
        })
        .detach();
    }

    pub fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy() || self.navigating || self.archived || self.draft.attachments.len() >= 32 {
            return;
        }
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("添加附件".into()),
        });
        self.uploading = true;
        self.warning = None;
        cx.notify();
        let api = self.api.clone();
        let session = self.id.clone();
        let runtime = self.runtime.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = match picker.await {
                Ok(Ok(Some(mut paths))) if !paths.is_empty() => {
                    let path = paths.remove(0);
                    runtime
                        .spawn(async move { api.upload(&session, &path).await })
                        .await
                        .unwrap_or(Err(INVALID))
                        .map(Some)
                }
                Ok(Ok(_)) => Ok(None),
                _ => Err("无法打开文件选择器。"),
            };
            let _ = this.update(cx, |view, cx| {
                view.uploading = false;
                match result {
                    Ok(Some(attachment)) => view.draft.attachments.push(attachment),
                    Ok(None) => {}
                    Err(message) => view.warning = Some(message),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn feedback_text(&self, cx: &App) -> Option<String> {
        let text = self.feedback.read(cx).value().trim().to_string();
        (!text.is_empty()).then_some(text)
    }

    pub fn act(
        &mut self,
        job: &str,
        id: &str,
        action: Decision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.writing
            || self.navigating
            || !self.connected
            || self.chat.live().is_none_or(|turn| turn.job != job)
        {
            return;
        }
        match &action {
            Decision::Stop => {}
            Decision::ApproveTool => {
                let Some(gate) = &self.chat.gate else {
                    return;
                };
                if gate.id != id || gate.route != "approvals" || gate.accept.is_none() {
                    return;
                }
            }
            Decision::RejectTool { .. } => {
                let Some(gate) = &self.chat.gate else {
                    return;
                };
                if gate.id != id || gate.route != "approvals" || !gate.reject {
                    return;
                }
            }
            Decision::Plan { action, mode, .. } => {
                let Some(gate) = &self.chat.gate else {
                    return;
                };
                if gate.id != id || gate.route != "plan-approvals" {
                    return;
                }
                match *action {
                    "approve" => {
                        let Some(chosen) = mode else {
                            return;
                        };
                        if !gate.offered_modes.iter().any(|item| item.mode == *chosen) {
                            return;
                        }
                    }
                    "revise" if gate.revise => {}
                    "end_discussion" if gate.end_discussion => {}
                    "reject" if gate.reject => {}
                    _ => return,
                }
            }
            Decision::Answer(text) => {
                if text.trim().is_empty()
                    || self
                        .chat
                        .pending_input
                        .as_ref()
                        .is_none_or(|q| q.input_id != id)
                {
                    return;
                }
            }
        }
        self.reader = None;
        self.connected = false;
        self.writing = true;
        self.status = "正在提交…";
        self.warning = None;
        cx.notify();
        let api = self.api.clone();
        let job = job.to_owned();
        let id = id.to_owned();
        let request = self.runtime.spawn(async move {
            match action {
                Decision::Stop => api.cancel(&job).await,
                Decision::ApproveTool => api.decide_tool(&job, &id, true, None).await,
                Decision::RejectTool { feedback } => {
                    api.decide_tool(&job, &id, false, feedback.as_deref()).await
                }
                Decision::Plan {
                    action,
                    mode,
                    feedback,
                } => {
                    api.decide_plan(&job, &id, action, mode, feedback.as_deref())
                        .await
                }
                Decision::Answer(text) => api.answer(&job, &id, text.trim()).await,
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await.unwrap_or(Err(INVALID));
            let _ = this.update_in(cx, |view, window, cx| {
                view.writing = false;
                view.warning = result.err();
                view.refresh(window, cx);
            });
        })
        .detach();
    }

    pub fn older_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(before) = self.chat.before else {
            return;
        };
        if self.older {
            return;
        }
        self.older = true;
        cx.notify();
        let api = self.api.clone();
        let id = self.id.clone();
        let workspace = self.workspace.clone();
        let request = self
            .runtime
            .spawn(async move { load_page(&api, &workspace, &id, Some(before)).await });
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await.unwrap_or(Err(INVALID));
            let _ = this.update_in(cx, |view, window, cx| {
                view.older = false;
                if view.chat.before == Some(before) {
                    let restored =
                        result.and_then(|page| view.chat.merge(page, true).ok_or(INVALID));
                    if let Err(error) = restored {
                        view.warning = Some(error);
                    } else {
                        view.sync(window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn sync(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.timeline
            .update(cx, |list, cx| list.sync(&self.chat, window, cx));
        cx.notify();
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.writing {
            return;
        }
        self.connected = false;
        self.status = if self.draft.awaiting.is_some() {
            "已入队，等待执行…"
        } else {
            "正在同步…"
        };
        cx.notify();
        let api = self.api.clone();
        let id = self.id.clone();
        let handle = self.runtime.clone();
        let workspace = self.workspace.clone();
        let previous_input = self.chat.pending_input.as_ref().map(|q| q.input_id.clone());
        let previous_gate = self.chat.gate.as_ref().map(|g| g.id.clone());
        self.reader = Some(cx.spawn_in(window, async move |this, cx| {
            let mut stream = Reader::new(api, workspace, id, this, previous_input, previous_gate);
            TokioContext::new(stream.run(cx), handle).await;
        }));
    }
}

pub(super) enum Decision {
    ApproveTool,
    RejectTool {
        feedback: Option<String>,
    },
    Plan {
        action: &'static str,
        mode: Option<&'static str>,
        feedback: Option<String>,
    },
    Answer(String),
    Stop,
}
