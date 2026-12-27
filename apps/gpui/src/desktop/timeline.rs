//! The session owns the canonical conversation. Keep only cheap, shareable
//! presentation values here so virtual rows can be rendered by index.
use std::sync::Arc;

use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Context, Div, Entity, FontWeight, ImageSource, InteractiveElement,
    IntoElement, Overflow, ParentElement, Render, SharedString, Stateful, StyleRefinement, Styled,
    Window,
};
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::label::Label;
use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::component::text::{MarkdownExtensions, TextView, TextViewStyle};
use gpui_kit::component::{ActiveTheme, Sizable};

use crate::conversation::{Conversation, Role, Turn};

#[derive(PartialEq, Eq)]
struct Message {
    run: SharedString,
    index: usize,
    role: Role,
    text: SharedString,
}

impl Message {
    fn from_turn(turn: &Turn, first: usize) -> impl Iterator<Item = Self> + '_ {
        let run = SharedString::new(&turn.run);
        turn.rows
            .iter()
            .enumerate()
            .skip(first)
            .map(move |(index, row)| Self {
                run: run.clone(),
                index,
                role: row.role,
                text: SharedString::new(&row.text),
            })
    }

    fn answer(&self) -> TextView {
        let mut table = StyleRefinement::default();
        table.overflow.x = Some(Overflow::Scroll);
        let style = TextViewStyle::default()
            .table(table)
            .code_block(StyleRefinement::default().pt_9());
        // Model output may contain URLs or local paths. Keep Markdown inert,
        // including during measurement of images in offscreen rows.
        TextView::markdown("answer", self.text.clone())
            .style(style)
            .markdown_extensions(MarkdownExtensions::default().raw_html(false))
            .link(|_, _| None)
            .on_link_click(|_, _, _, _| {})
            .image_source(|_| ImageSource::Custom(Arc::new(|_, _| None)))
            .code_block_actions(|block, _, cx| {
                gpui::div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .when_some(block.lang(), |d, lang| {
                        d.child(gpui::div().max_w_32().truncate().child(lang))
                    })
                    .child(copy("copy-code", "复制代码", block.code()))
            })
            .selectable(true)
            .scrollable(false)
    }

    fn render(&self, cx: &App) -> Stateful<Div> {
        let (name, action) = match self.role {
            Role::User => ("你", "复制消息"),
            Role::Assistant => ("Rove", "复制回复"),
            Role::Notice => ("提示", "复制提示"),
        };
        let header = gpui::div()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .child(Label::new(name))
            .child(copy("copy-message", action, self.text.clone()));
        let body = match self.role {
            Role::User => gpui::div()
                .max_w(gpui::relative(0.85))
                .rounded_lg()
                .bg(cx.theme().muted)
                .px_4()
                .py_3()
                .child(Label::new(self.text.clone()))
                .into_any_element(),
            Role::Assistant => self.answer().into_any_element(),
            Role::Notice => gpui::div()
                .border_l_2()
                .border_color(cx.theme().border)
                .pl_3()
                .child(Label::new(self.text.clone()))
                .into_any_element(),
        };
        // The list index changes on prepend. Scope selection, clipboard and
        // the incremental Markdown parser to the original message instead.
        gpui::div()
            .id((self.run.clone(), self.index))
            .w_full()
            .flex()
            .justify_center()
            .child(
                gpui::div()
                    .w_full()
                    .max_w(gpui::px(840.))
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .when(self.role == Role::User, |d| d.items_end())
                    .child(header)
                    .child(body),
            )
    }
}

fn copy(id: &'static str, label: &'static str, text: SharedString) -> Clipboard {
    Clipboard::new(id)
        .accessibility_label(label)
        .tooltip(label)
        .value(text)
}

pub(super) struct Timeline {
    scroll: Entity<MessageScrollerState>,
    rows: Vec<Message>,
}

impl Timeline {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            scroll: cx.new(|cx| MessageScrollerState::new(0, cx)),
            rows: Vec::new(),
        }
    }

    pub(super) fn sync(&mut self, chat: &Conversation, _: &mut Window, cx: &mut Context<Self>) {
        let rows = chat
            .turns
            .iter()
            .flat_map(|turn| Message::from_turn(turn, 0));
        self.replace_from(0, rows.collect(), cx);
    }

    /// A stream event can append rows or correct the provisional last row.
    /// Avoid visiting completed turns on every token.
    pub(super) fn sync_tail(
        &mut self,
        chat: &Conversation,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(turn) = chat.turns.last() else {
            return;
        };
        let (start, first) = match self.rows.last() {
            Some(last) if last.run.as_str() == turn.run => (self.rows.len() - 1, last.index),
            _ => (self.rows.len(), 0),
        };
        self.replace_from(start, Message::from_turn(turn, first).collect(), cx);
    }

    fn replace_from(&mut self, start: usize, rows: Vec<Message>, cx: &mut Context<Self>) {
        if self.rows[start..] == rows {
            return;
        }
        let old = self.rows.len();
        let new = start + rows.len();
        let prepend = start == 0 && new > old && rows.ends_with(&self.rows);
        self.rows.truncate(start);
        self.rows.extend(rows);
        self.scroll.update(cx, |scroll, cx| {
            if prepend {
                scroll.prepend(new - old, cx);
                return;
            }
            let common = old.min(new);
            if old != new {
                scroll.splice(common..old, new - common, cx);
            }
            if start < common {
                scroll.remeasure_items(start..common, cx);
            }
        });
        cx.notify();
    }
}

impl Render for Timeline {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        MessageScroller::new("messages", self.scroll.clone(), move |index, _, cx| {
            view.read(cx).rows[index].render(cx)
        })
        .with_list_style(StyleRefinement::default().px_5().py_4())
        .with_jump_button_label("回到最新")
        .with_jump_button_renderer(|button| button.small().label("回到最新"))
        .with_bottom_fade(cx.theme().background)
        .flex_1()
        .min_h_0()
        .w_full()
    }
}
