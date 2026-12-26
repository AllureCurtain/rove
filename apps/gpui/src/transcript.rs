//! Shared draft, playback controls and transcript viewport.
use crate::rich::{self, Rich};
#[cfg(target_family = "wasm")]
use wasm_bindgen::prelude::*;

#[cfg(target_family = "wasm")]
#[wasm_bindgen(inline_js = "
export function viewportHeight() { return window.innerHeight; }
export function richMode() { return new URLSearchParams(location.search).has('rich'); }
export function richFrame(steps, first, offset, distance, tail, parsed, chars, mixedDraft) {
    const metrics = window.roveMeasurements;
    Object.assign(metrics, { steps, first, offset, distance, tail, parsed, chars, mixedDraft });
    metrics.onProjection?.(parsed);
}
export function ready() { window.dispatchEvent(new Event('rove-ready')); }
export function replayLimit() { return window.roveMeasurements?.limit ?? 0; }
export function appended(rows) {
    window.roveMeasurements?.onBatch?.(rows);
}
export function measuring() { return !!window.roveMeasurements; }
export function projected(rows, first, end, chars, mixedDraft) {
    Object.assign(window.roveMeasurements, { rows, first, end, chars, mixedDraft });
    window.roveMeasurements.onProjection?.(end);
}
")]
extern "C" {
    pub(super) fn ready();
    #[wasm_bindgen(js_name = viewportHeight)]
    fn viewport_height() -> f32;
    #[wasm_bindgen(js_name = richMode)]
    fn rich_mode() -> bool;
    #[wasm_bindgen(js_name = richFrame)]
    fn rich_frame(
        steps: usize,
        first: usize,
        offset: f32,
        distance: f32,
        tail: bool,
        parsed: usize,
        chars: usize,
        mixed_draft: bool,
    );
    #[wasm_bindgen(js_name = replayLimit)]
    fn replay_limit() -> usize;
    fn appended(rows: usize);
    fn measuring() -> bool;
    fn projected(rows: usize, first: usize, end: usize, chars: usize, mixed_draft: bool);
}

use gpui::{prelude::*, *};
use gpui_kit::component::{
    ActiveTheme,
    button::{Button, ButtonVariants},
    input::{Input, InputState},
    text::{TextView, TextViewState},
};
use std::time::Duration;

// Same initial content as apps/web/tests/e2e/transcript-scroll.spec.ts.
const INITIAL_ROWS: usize = 160;
const MAX_ROWS: usize = 20_000;
const BATCH: usize = 32;
const PERIOD: Duration = Duration::from_millis(16);

pub(super) enum Body {
    Plain {
        scroll: UniformListScrollHandle,
        summary: Entity<TextViewState>,
    },
    Rich(Rich),
}

pub(super) struct Transcript {
    pub latest_focus: FocusHandle,
    pub playback_focus: FocusHandle,
    pub draft: Entity<InputState>,
    pub body: Body,
    pub steps: usize,
    limit: usize,
    pub replay: Option<Task<()>>,
}

fn line(index: usize) -> String {
    format!("restored answer line {}", index + 1)
}

#[cfg(target_family = "wasm")]
fn lines(range: std::ops::Range<usize>) -> String {
    range.map(line).collect::<Vec<_>>().join("\n")
}

impl Transcript {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let draft =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入草稿，测试中文与英文输入…"));
        draft.update(cx, |input, cx| input.focus(window, cx));
        #[cfg(not(target_family = "wasm"))]
        let rich = std::env::args_os().any(|arg| arg == "--rich");
        #[cfg(target_family = "wasm")]
        let rich = rich_mode();
        if rich {
            // The web platform creates its window at 0 × 0 before canvas layout.
            // ListState captures the overdraw just once, at construction.
            #[cfg(target_family = "wasm")]
            let height = px(viewport_height());
            #[cfg(not(target_family = "wasm"))]
            let height = window.viewport_size().height;
            return Self {
                latest_focus: cx.focus_handle(),
                playback_focus: cx.focus_handle(),
                draft,
                body: Body::Rich(Rich::new(height.max(crate::host::INITIAL_HEIGHT))),
                steps: 0,
                limit: rich::BLOCKS * rich::PARTS,
                replay: None,
            };
        }
        let instructions = "**Restored question**\n\n向上滚动阅读历史消息，或在回放时编辑草稿。最多加载 **20,000** 行模拟回复。";
        let summary = cx.new(|cx| TextViewState::markdown(instructions, cx).selectable(true));
        let scroll = UniformListScrollHandle::new();
        scroll.scroll_to_bottom();
        let limit = MAX_ROWS;
        #[cfg(target_family = "wasm")]
        let limit = match replay_limit() {
            n if n > INITIAL_ROWS && n < MAX_ROWS => n,
            _ => limit,
        };
        #[cfg(target_family = "wasm")]
        {
            crate::accessibility::restore(instructions, false);
            crate::accessibility::restore(&lines(0..INITIAL_ROWS), false);
        }
        Self {
            latest_focus: cx.focus_handle(),
            playback_focus: cx.focus_handle(),
            draft,
            body: Body::Plain { scroll, summary },
            steps: INITIAL_ROWS,
            limit,
            replay: None,
        }
    }

    pub fn latest(&self) {
        match &self.body {
            Body::Plain { scroll, .. } => scroll.scroll_to_bottom(),
            Body::Rich(rich) => rich.scroll.set_follow_mode(FollowMode::Tail),
        }
    }

    pub fn initial(&self) -> usize {
        match self.body {
            Body::Plain { .. } => INITIAL_ROWS,
            Body::Rich(_) => 0,
        }
    }

    fn advance(&mut self, ticks: usize, cx: &mut App) {
        match &mut self.body {
            Body::Plain { scroll, .. } => {
                let end = (self.steps + ticks * BATCH).min(self.limit);
                #[cfg(target_family = "wasm")]
                crate::accessibility::append(&lines(self.steps..end));
                self.steps = end;
                #[cfg(target_family = "wasm")]
                appended(end);
                if scroll.is_scrolled_to_end().unwrap_or(true) {
                    scroll.scroll_to_bottom();
                }
            }
            Body::Rich(rich) => {
                let end = (self.steps + ticks).min(self.limit);
                // Include Markdown parsing and accessibility updates in the sample.
                #[cfg(target_family = "wasm")]
                appended(end);
                rich.append(self.steps..end, cx);
                self.steps = end;
            }
        }
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.replay.take().is_some() {
            cx.notify();
            return;
        }
        if self.steps == self.limit {
            self.steps = self.initial();
            #[cfg(target_family = "wasm")]
            crate::accessibility::restart();
            if let Body::Rich(rich) = &mut self.body {
                rich.reset();
            }
            self.latest();
        }
        self.replay = Some(cx.spawn(async move |view, cx| {
            // Keep timer wakeup and rendering overhead out of the fixture's cadence.
            let mut deadline = cx.background_executor().now();
            loop {
                deadline += PERIOD;
                let executor = cx.background_executor();
                executor
                    .timer(deadline.saturating_duration_since(executor.now()))
                    .await;
                let late = executor.now().saturating_duration_since(deadline);
                let missed =
                    (late.as_millis() / PERIOD.as_millis()).min((MAX_ROWS / BATCH) as u128) as u32;
                deadline += PERIOD * missed;
                let running = view.update(cx, |view, cx| {
                    view.advance(1 + missed as usize, cx);
                    cx.notify();
                    view.steps < view.limit
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        }));
        cx.notify();
    }
}

impl Render for Transcript {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.steps == self.limit {
            self.replay = None;
        }
        let action = match (self.replay.is_some(), self.steps) {
            (true, _) => "暂停",
            (_, rows) if rows == self.limit => "重新回放",
            (_, steps) if steps == self.initial() => "回放",
            _ => "继续",
        };
        #[cfg(target_family = "wasm")]
        crate::accessibility::show_action(action);
        let (status, viewport) = match &self.body {
            Body::Plain { scroll, summary } => {
                let rows = self.steps;
                #[cfg(target_family = "wasm")]
                let draft = self.draft.clone();
                let foreground = cx.theme().foreground;
                let viewport = div()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .flex_1()
                    .child(div().px_5().py_3().child(TextView::new(summary)))
                    .child(
                        uniform_list("transcript", rows, move |range, _, _cx| {
                            #[cfg(target_family = "wasm")]
                            if range.end > 1 && measuring() {
                                let value = draft.read(_cx).value();
                                projected(
                                    rows,
                                    range.start,
                                    range.end,
                                    value.chars().count(),
                                    value.as_ref() == "Rove 中文草稿",
                                );
                            }
                            range
                                .map(|index| {
                                    div()
                                        .px_5()
                                        .h_8()
                                        .flex()
                                        .items_center()
                                        .text_color(foreground)
                                        .child(line(index))
                                })
                                .collect()
                        })
                        .on_scroll(cx.listener(|view, event: &ScrollEvent, window, _| {
                            // A replay tick may have queued a bottom jump since the last layout.
                            // Give the reader's newer upward gesture priority over that request.
                            if event.delta.pixel_delta(window.line_height()).y > px(0.)
                                && let Body::Plain { scroll, .. } = &view.body
                            {
                                scroll.0.borrow_mut().deferred_scroll_to_item = None;
                            }
                        }))
                        .track_scroll(scroll)
                        .flex_1()
                        .min_h_0()
                        .w_full(),
                    )
                    .into_any_element();
                (format!("{rows} 行"), viewport)
            }
            Body::Rich(rich) => {
                let view = cx.entity();
                let viewport = list(rich.scroll.clone(), move |index, _, cx| {
                    let Body::Rich(rich) = &view.read(cx).body else {
                        unreachable!("the fixture is fixed at launch")
                    };
                    rich.item(index, cx)
                })
                .flex_1()
                .min_h_0()
                .w_full()
                .into_any_element();
                (
                    format!(
                        "{} 轮对话 · {} / {} 片段",
                        rich::RUNS,
                        self.steps,
                        self.limit
                    ),
                    viewport,
                )
            }
        };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let border = theme.border;
        let background = theme.background;
        let foreground = theme.foreground;
        let content = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(background)
            .text_color(foreground)
            .text_sm()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_5()
                    .py_3()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Rove  /  GPUI"),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(div().text_color(muted).child(status))
                            .child(
                                Button::new("latest")
                                    .track_focus(&self.latest_focus)
                                    .label("回到最新")
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.latest();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("replay")
                                    .track_focus(&self.playback_focus)
                                    .primary()
                                    .label(action)
                                    .on_click(cx.listener(|view, _, _, cx| view.toggle(cx))),
                            ),
                    ),
            )
            .child(viewport)
            .child(
                div()
                    .px_5()
                    .py_4()
                    .border_t_1()
                    .border_color(border)
                    .child(Input::new(&self.draft)),
            );
        #[cfg(target_family = "wasm")]
        if matches!(self.body, Body::Rich(_)) && measuring() {
            let view = cx.entity();
            return content.child(
                canvas(
                    |_, _, _| (),
                    move |_, _, _, cx| {
                        let view = view.read(cx);
                        let Body::Rich(rich) = &view.body else { return };
                        let top = rich.scroll.logical_scroll_top();
                        let draft = view.draft.read(cx).value();
                        let parsed = rich.parsed_count(view.steps / rich::PARTS, cx);
                        rich_frame(
                            view.steps,
                            top.item_ix,
                            top.offset_in_item.into(),
                            (rich.scroll.max_offset_for_scrollbar().y
                                + rich.scroll.scroll_px_offset_for_scrollbar().y)
                                .into(),
                            rich.at_tail(),
                            parsed,
                            draft.chars().count(),
                            draft.as_ref() == "Rove 中文草稿",
                        );
                    },
                )
                .absolute()
                .size_full(),
            );
        }
        content
    }
}
