//! Opt-in native smoke run. Time GPUI callbacks, not compositor presentation.
use crate::{
    rich,
    transcript::{Body, Transcript},
};
use gpui::{
    App, Context, Entity, EntityInputHandler, Focusable, Keystroke, ListOffset, ScrollStrategy,
    Window,
};
use raw_window_handle::HasWindowHandle;
use std::time::Instant;

const SAMPLES: usize = 120;

pub(super) fn start(window: &mut Window, cx: &mut Context<Transcript>, start: Instant) {
    assert!(HasWindowHandle::window_handle(window).is_ok());
    let transcript = cx.entity();
    window.on_next_frame(move |window, cx| {
        println!(
            "startup_to_callback_ms={} scale={} bounds={:?}",
            start.elapsed().as_millis(),
            window.scale_factor(),
            window.viewport_size()
        );
        let view = transcript.read(cx);
        assert!(view.draft.read(cx).focus_handle(cx).is_focused(window));
        match &view.body {
            Body::Plain { scroll, .. } => assert_eq!(scroll.is_scrolled_to_end(), Some(true)),
            Body::Rich(rich) => assert!(rich.at_tail()),
        }
        sample(transcript, window, cx, Vec::with_capacity(SAMPLES), None);
    });
}

fn sample(
    transcript: Entity<Transcript>,
    window: &mut Window,
    cx: &mut App,
    mut times: Vec<u128>,
    mut anchor: Option<ListOffset>,
) {
    let streaming = transcript.read(cx).replay.is_some();
    if streaming && times.len() == SAMPLES / 2 {
        match &transcript.read(cx).body {
            Body::Plain { scroll, .. } => scroll.scroll_to_item(12, ScrollStrategy::Top),
            Body::Rich(rich) => rich.scroll.scroll_to(ListOffset {
                item_ix: 12,
                offset_in_item: gpui::px(8.),
            }),
        }
    }
    if streaming && times.len() == SAMPLES / 2 + 3 {
        anchor = Some(reading_position(&transcript.read(cx).body));
    }
    // Key dispatch can render the transcript synchronously. Hold no entity borrow here.
    let now = Instant::now();
    window.dispatch_keystroke(Keystroke::parse("a").expect("valid fixture keystroke"), cx);
    window.on_next_frame(move |window, cx| {
        times.push(now.elapsed().as_micros());
        if times.len() < SAMPLES {
            sample(transcript, window, cx, times, anchor);
            return;
        }
        let view = transcript.read(cx);
        assert_eq!(view.draft.read(cx).value().as_ref(), "a".repeat(SAMPLES));
        assert_eq!(view.steps > view.initial(), streaming);
        times.sort_unstable();
        println!(
            "streaming={streaming} draft_chars={SAMPLES} progress={} key_to_next_callback_us p50={} p95={}",
            view.steps,
            times[SAMPLES / 2 - 1],
            times[SAMPLES * 95 / 100 - 1]
        );
        let draft = view.draft.clone();
        if !streaming {
            draft.update(cx, |input, cx| {
                input.select_all(window, cx);
                input.replace_text_in_range(None, "", window, cx);
            });
            transcript.update(cx, |view, cx| view.toggle(cx));
            sample(transcript, window, cx, Vec::with_capacity(SAMPLES), None);
            return;
        }
        assert_eq!(Some(reading_position(&view.body)), anchor);
        let rich = matches!(view.body, Body::Rich(_));
        draft.update(cx, |input, cx| {
            input.select_all(window, cx);
            assert_eq!(input.selected_value().as_ref(), "a".repeat(SAMPLES));
            input.replace_and_mark_text_in_range(None, "zhong", Some(5..5), window, cx);
            assert_eq!(input.marked_text_range(window, cx), Some(0..5));
            input.replace_text_in_range(None, "中文草稿", window, cx);
            assert_eq!(input.value().as_ref(), "中文草稿");
            assert!(input.marked_text_range(window, cx).is_none());
        });
        println!("PASS selection and marked text replacement");
        if rich {
            transcript.update(cx, |view, cx| { view.latest(); cx.notify(); });
            finish_rich(transcript, window, Instant::now());
        } else {
            window.on_next_frame(|window, _| window.remove_window());
        }
    });
}

fn reading_position(body: &Body) -> ListOffset {
    match body {
        Body::Plain { scroll, .. } => {
            assert_eq!(scroll.is_scrolled_to_end(), Some(false));
            ListOffset {
                item_ix: 0,
                offset_in_item: scroll.0.borrow().base_handle.offset().y,
            }
        }
        Body::Rich(rich) => {
            assert!(!rich.scroll.is_following_tail());
            rich.scroll.logical_scroll_top()
        }
    }
}

fn finish_rich(transcript: Entity<Transcript>, window: &mut Window, start: Instant) {
    window.on_next_frame(move |window, cx| {
        assert!(start.elapsed().as_secs() < 15, "Markdown replay timed out");
        let view = transcript.read(cx);
        let Body::Rich(rich) = &view.body else {
            unreachable!("rich replay only")
        };
        if view.steps < rich::BLOCKS * rich::PARTS
            || rich.parsed_count(rich::BLOCKS, cx) < rich::BLOCKS
            || !rich.at_tail()
        {
            finish_rich(transcript, window, start);
            return;
        }
        assert_eq!(view.draft.read(cx).value().as_ref(), "中文草稿");
        println!("PASS refollow and {} Markdown blocks", rich::BLOCKS);
        window.remove_window();
    });
}
