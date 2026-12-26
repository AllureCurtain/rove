//! Variable-height replay. Only the unfinished Markdown block receives more text.
use gpui::{prelude::*, *};
use gpui_kit::component::{
    ActiveTheme,
    text::{TextView, TextViewState},
};

use std::cell::Cell;

const TURN: &str = include_str!("../turn.md");
pub(super) const RUNS: usize = 40;
pub(super) const BLOCKS: usize = 60;
pub(super) const PARTS: usize = 4;

struct HistoryItem {
    question: bool,
    text: SharedString,
}

pub(super) struct Rich {
    pub scroll: ListState,
    history: Vec<HistoryItem>,
    chunks: Vec<String>,
    live: Vec<Entity<TextViewState>>,
    verified: Cell<usize>,
}

// Only the fixture uses blank lines exclusively between complete Markdown blocks.
// Chunk boundaries also fall inside table rows and open fences.
fn chunks(blocks: &[&str]) -> Vec<String> {
    let mut result = Vec::with_capacity(BLOCKS * PARTS);
    for index in 0..BLOCKS {
        let template = blocks[index % blocks.len()];
        let block = template.replace("{{id}}", &format!("live-{:03}", index + 1));
        let chars = block.chars().collect::<Vec<_>>();
        for part in 0..PARTS {
            let start = chars.len() * part / PARTS;
            let end = chars.len() * (part + 1) / PARTS;
            result.push(chars[start..end].iter().collect());
        }
    }
    result
}

impl Rich {
    pub fn new(viewport_height: Pixels) -> Self {
        let normalized = TURN.replace("\r\n", "\n");
        let (question, answer) = normalized
            .trim()
            .split_once("\n\n")
            .expect("turn includes a reply");
        let blocks = answer.split("\n\n").collect::<Vec<_>>();
        let mut history = Vec::new();
        for run in 1..=RUNS {
            history.push(HistoryItem {
                question: true,
                text: question.replace("{{run}}", &run.to_string()).into(),
            });
            for (i, block) in blocks.iter().enumerate() {
                history.push(HistoryItem {
                    question: false,
                    text: block
                        .replace("{{id}}", &format!("R{run:02}-{}", i + 1))
                        .into(),
                });
            }
        }
        #[cfg(target_family = "wasm")]
        for item in &history {
            crate::accessibility::restore(&item.text, item.question);
        }
        // Wheel offsets can only traverse measured rows. Keep one screen
        // measured above the reader even when the first visible block is tall.
        let scroll = ListState::new(history.len(), ListAlignment::Top, viewport_height);
        scroll.set_follow_mode(FollowMode::Tail);
        Self {
            scroll,
            history,
            chunks: chunks(&blocks),
            live: Vec::new(),
            verified: Cell::new(0),
        }
    }

    pub fn reset(&mut self) {
        self.live.clear();
        self.verified.set(0);
        self.scroll.reset(self.history.len());
        self.scroll.set_follow_mode(FollowMode::Tail);
    }

    pub fn append(&mut self, range: std::ops::Range<usize>, cx: &mut App) {
        let old = self.scroll.item_count();
        let changed = self.history.len() + range.start / PARTS;
        for step in range {
            let delta = &self.chunks[step];
            if step % PARTS == 0 {
                self.live
                    .push(cx.new(|cx| TextViewState::markdown(delta, cx).selectable(true)));
                continue;
            }
            let active = &mut self.live[step / PARTS];
            #[cfg(target_family = "wasm")]
            if (step + 1).is_multiple_of(PARTS) {
                let block = self.chunks[step + 1 - PARTS..=step].concat();
                crate::accessibility::append(&block);
                // Kit parses a new small document synchronously. Finish just this
                // block in the current frame, preserving any selection in flight.
                let state = active.read(cx);
                if block.len() <= 4096 && !state.is_selecting() && state.selected_text().is_empty()
                {
                    *active = cx.new(|cx| TextViewState::markdown(&block, cx).selectable(true));
                    continue;
                }
            }
            active.update(cx, |view, cx| view.push_str(delta, cx));
        }
        if changed < old {
            self.scroll.remeasure_items(changed..old);
        }
        let new = self.history.len() + self.live.len();
        if new > old {
            self.scroll.splice(old..old, new - old);
        }
    }

    pub fn item(&self, index: usize, cx: &App) -> AnyElement {
        let row = div().w_full().px_5().py_2();
        if let Some(item) = self.history.get(index) {
            if item.question {
                return row
                    .flex()
                    .justify_end()
                    .child(
                        div()
                            .px_4()
                            .py_2()
                            .bg(cx.theme().muted)
                            .rounded_lg()
                            .child(item.text.clone()),
                    )
                    .into_any_element();
            }
            return row
                .child(
                    TextView::markdown(("history", index), item.text.clone())
                        .selectable(true)
                        .scrollable(false),
                )
                .into_any_element();
        }
        row.child(TextView::new(&self.live[index - self.history.len()]).scrollable(false))
            .into_any_element()
    }

    // The last parse committed by the Markdown component can lag the source.
    pub fn parsed_count(&self, completed: usize, cx: &App) -> usize {
        let mut count = self.verified.get();
        while count < completed && self.parsed(count, cx) {
            count += 1;
        }
        self.verified.set(count);
        count
    }

    fn parsed(&self, index: usize, cx: &App) -> bool {
        self.live[index]
            .read(cx)
            .rendered_text()
            .as_str()
            .contains(&format!("live-{:03}", index + 1))
    }

    pub fn at_tail(&self) -> bool {
        let viewport = self.scroll.viewport_bounds();
        self.scroll
            .bounds_for_item(self.scroll.item_count() - 1)
            .is_some_and(|item| {
                item.bottom() > viewport.top() && item.bottom() <= viewport.bottom() + px(1.)
            })
    }
}
