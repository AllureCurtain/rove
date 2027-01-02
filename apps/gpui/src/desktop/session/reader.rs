//! Reconnect through the transcript and job snapshot before accepting new events.
use std::time::Duration;

use gpui::{AsyncWindowContext, WeakEntity};

use super::{Api, Draft, INVALID, Session, SessionChanged};
use crate::conversation::Conversation;
use crate::desktop::api::Events;
use crate::generated::{ProductMessage, ProductMessageStatus, ProductSessionStatus};

// Parse and replay the transcript and full job snapshot on the blocking pool.
// Only the validated projection is installed on GPUI's foreground executor.
pub(super) async fn load_page(
    api: &Api,
    workspace: &str,
    session: &str,
    before: Option<u64>,
) -> Result<Conversation, &'static str> {
    let data = api.transcript(session, before).await?;
    let workspace = workspace.to_owned();
    let session = session.to_owned();
    let mut page =
        tokio::task::spawn_blocking(move || Conversation::parse(&workspace, &session, &data))
            .await
            .map_err(|_| INVALID)?
            .ok_or(INVALID)?;
    if before.is_none()
        && let Some(turn) = page.live()
    {
        let state = api.state(&turn.job).await?;
        return tokio::task::spawn_blocking(move || {
            // A terminal or lagging job snapshot needs a fresh transcript.
            match page.reconcile(&state) {
                Some(cursor) if cursor > 0 => Ok(page),
                _ => Err(INVALID),
            }
        })
        .await
        .map_err(|_| INVALID)?;
    }
    Ok(page)
}

impl Draft {
    fn reconcile(
        &mut self,
        chat: &Conversation,
        ledger: Option<ProductMessage>,
    ) -> Option<&'static str> {
        let receipt = self.awaiting.as_ref()?;
        if chat.claimed(&receipt.id) {
            self.awaiting = None;
            return None;
        }
        let message = ledger?;
        if message.id != receipt.id || message.seq != receipt.seq {
            return None;
        }
        let warning = match message.status {
            ProductMessageStatus::Queued | ProductMessageStatus::InterventionRequested => {
                return None;
            }
            ProductMessageStatus::NeedsAttention => {
                Some("消息需要手动恢复，请在桌面正式版中核对。")
            }
            ProductMessageStatus::Revoked => Some("消息已撤回。"),
            ProductMessageStatus::AppliedCurrentRun | ProductMessageStatus::ClaimedSuccessor => {
                let run = message
                    .successor_run_id
                    .flatten()
                    .or(message.run_id.flatten())?;
                if !chat.turns.iter().any(|turn| turn.run == run)
                    && (chat.before.is_none() || message.applied_at.flatten().is_none())
                {
                    return None;
                }
                None
            }
        };
        self.awaiting = None;
        warning
    }
}

pub(super) struct Reader {
    api: Api,
    workspace: String,
    id: String,
    this: WeakEntity<Session>,
    previous_input: Option<String>,
    previous_gate: Option<String>,
    attempts: u32,
    waiting: usize,
    product: Option<Events>,
    catalog_dirty: bool,
    starting: bool,
}

impl Reader {
    pub(super) fn new(
        api: Api,
        workspace: String,
        id: String,
        this: WeakEntity<Session>,
        previous_input: Option<String>,
        previous_gate: Option<String>,
    ) -> Self {
        Self {
            api,
            workspace,
            id,
            this,
            previous_input,
            previous_gate,
            attempts: 0,
            waiting: 0,
            product: None,
            catalog_dirty: false,
            starting: false,
        }
    }

    pub(super) async fn run(&mut self, cx: &mut AsyncWindowContext) {
        loop {
            match self.read(cx).await {
                Ok(()) => self.attempts = 0,
                Err(error) => {
                    self.product = None;
                    let exhausted = self.attempts >= 5;
                    let result = self.this.update(cx, |view, cx| {
                        view.connected = false;
                        view.status = if exhausted {
                            error
                        } else {
                            "正在重新连接…"
                        };
                        cx.notify();
                    });
                    if exhausted || result.is_err() {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(250 << self.attempts)).await;
                    self.attempts += 1;
                }
            }
        }
    }

    async fn read(&mut self, cx: &mut AsyncWindowContext) -> Result<(), &'static str> {
        // Subscribe before reading the transcript so another client cannot
        // start a run in the gap between the snapshot and the idle listener.
        if self.product.is_none() {
            self.product = Some(self.api.product_events().await?);
            self.catalog_dirty = true;
        }
        let page = load_page(&self.api, &self.workspace, &self.id, None).await?;
        let live = page.live().map(|turn| (turn.job.clone(), turn.cursor));
        let catalog_changed = std::mem::take(&mut self.catalog_dirty);
        if catalog_changed && live.is_none() {
            // The catalog marks the session running when the turn is claimed.
            // Its runtime binding and the first transcript events arrive later.
            self.starting = self
                .api
                .sessions(&self.workspace)
                .await?
                .iter()
                .any(|session| {
                    session.id == self.id && matches!(session.status, ProductSessionStatus::Running)
                });
        }
        // A competing live job must remain actionable even if the ledger is
        // unavailable. Check delivery separately when the transcript goes idle.
        let receipt = self
            .this
            .update(cx, |view, _| view.draft.awaiting.clone())
            .map_err(|_| INVALID)?;
        let ledger = match receipt {
            Some(receipt) if live.is_none() && !page.claimed(&receipt.id) => {
                Some(self.api.message(&self.id, &receipt).await?)
            }
            _ => None,
        };
        let waiting = self
            .this
            .update_in(cx, |view, window, cx| {
                view.connected = false;
                view.chat.merge(page, false).ok_or(INVALID)?;
                if let Some(message) = view.draft.reconcile(&view.chat, ledger) {
                    view.warning = Some(message);
                }
                let input = view.chat.pending_input.as_ref().map(|q| q.input_id.clone());
                if self.previous_input != input {
                    view.answer
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    self.previous_input = input;
                }
                let gate = view.chat.gate.as_ref().map(|g| g.id.clone());
                if self.previous_gate != gate {
                    view.feedback
                        .update(cx, |input, cx| input.set_value("", window, cx));
                    self.previous_gate = gate;
                }
                view.sync(window, cx);
                if live.is_some() {
                    self.waiting = 0;
                    return Ok::<_, &'static str>(false);
                }
                if view.draft.awaiting.is_some() {
                    self.waiting += 1;
                    view.status = if self.waiting > 16 {
                        "消息已接收，等待执行。请刷新核对。"
                    } else {
                        "已入队，等待执行…"
                    };
                    return Ok(self.waiting <= 16);
                }
                view.connected = true;
                view.status = if view.archived {
                    "会话已归档"
                } else if self.starting {
                    "正在启动…"
                } else {
                    view.chat.turns.last().map_or("", |turn| turn.status)
                };
                if catalog_changed || self.waiting > 0 {
                    self.waiting = 0;
                    cx.emit(SessionChanged);
                }
                Ok(false)
            })
            .map_err(|_| INVALID)??;
        let Some((job, cursor)) = live else {
            let change = self
                .product
                .as_mut()
                .ok_or(INVALID)?
                .session_changed(&self.id);
            tokio::select! {
                result = change => {
                    result?;
                    self.catalog_dirty = true;
                }
                () = tokio::time::sleep(Duration::from_millis(300)), if waiting || self.starting => {}
            }
            return Ok(());
        };
        self.product = None;
        let mut events = self.api.events(&job, cursor).await?;
        self.this
            .update(cx, |view, cx| {
                view.connected = true;
                view.status = if view.chat.gate.is_some() {
                    "等待审批"
                } else if view.chat.pending_input.is_some() {
                    "等待回答"
                } else {
                    "正在回复…"
                };
                cx.notify();
            })
            .map_err(|_| INVALID)?;
        loop {
            let (seq, data) = events.next().await?;
            let refresh = self
                .this
                .update_in(cx, |view, window, cx| {
                    let action = view.chat.event(seq, &data).ok_or(INVALID)?;
                    if matches!(action, "refresh" | "state") {
                        view.connected = false;
                        view.status = "正在同步…";
                        if action == "refresh" {
                            cx.emit(SessionChanged);
                        }
                        cx.notify();
                        return Ok::<_, &'static str>(true);
                    }
                    if matches!(action, "chunk" | "message") {
                        view.timeline
                            .update(cx, |list, cx| list.sync_tail(&view.chat, window, cx));
                    }
                    if view.chat.gate.is_none()
                        && view.chat.pending_input.is_none()
                        && view.status != "正在回复…"
                    {
                        view.status = "正在回复…";
                        cx.notify();
                    }
                    Ok(false)
                })
                .map_err(|_| INVALID)??;
            self.attempts = 0;
            if refresh {
                return Ok(());
            }
        }
    }
}
