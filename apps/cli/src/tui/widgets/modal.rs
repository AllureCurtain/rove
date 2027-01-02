use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use crate::tui::sanitize::{
    sanitize_display_text, sanitize_json_value, sanitize_tool_text, truncate_display_text,
};
use crate::tui::state::{InteractionKeyMode, InteractionModalView};
use crate::tui::state::{MAX_COMPOSER_BYTES, MAX_TOOL_DETAIL_TEXT_BYTES};

const MAX_MODAL_WIDTH: u16 = 88;
const MAX_APPROVAL_HEIGHT: u16 = 16;
const MAX_INPUT_HEIGHT: u16 = 14;
const MAX_PLAN_APPROVAL_HEIGHT: u16 = 22;
const NORMAL_MIN_WIDTH: u16 = 28;
const NORMAL_MIN_HEIGHT: u16 = 8;

pub(crate) fn render_modal(
    frame: &mut Frame<'_>,
    modal: &InteractionModalView,
    viewport: Rect,
    interaction_key_mode: InteractionKeyMode,
    approval_confirmation: bool,
) {
    let area = modal_area(viewport, modal);
    if area.width == 0 || area.height == 0 {
        return;
    }

    frame.render_widget(Clear, area);
    if area.width < NORMAL_MIN_WIDTH || area.height < NORMAL_MIN_HEIGHT {
        render_compact(
            frame,
            modal,
            area,
            interaction_key_mode,
            approval_confirmation,
        );
        return;
    }

    match modal {
        InteractionModalView::Approval {
            name,
            args,
            reason,
            supports_rules,
            feedback_mode,
            feedback_draft,
            ..
        } => render_approval(
            frame,
            area,
            name,
            args,
            &if *supports_rules {
                format!(
                    "{reason}\nF6: allow tool in session; F7: allow tool in project. Ctrl+F6/F7: current command prefix."
                )
            } else {
                reason.clone()
            },
            *feedback_mode,
            feedback_draft,
            interaction_key_mode,
            approval_confirmation,
        ),
        InteractionModalView::Input { prompt, draft, .. } => {
            render_input(frame, area, prompt, draft, interaction_key_mode);
        }
        InteractionModalView::PlanApproval {
            plan,
            offered_modes,
            actions,
            feedback_draft,
            editing_feedback,
            ..
        } => render_plan_approval(
            frame,
            area,
            plan,
            offered_modes,
            actions,
            feedback_draft,
            *editing_feedback,
        ),
    }
}

pub(crate) fn modal_area(viewport: Rect, modal: &InteractionModalView) -> Rect {
    if viewport.width == 0 || viewport.height == 0 {
        return Rect::new(viewport.x, viewport.y, 0, 0);
    }

    let horizontal_margin = if viewport.width >= 12 { 4 } else { 0 };
    let vertical_margin = if viewport.height >= 8 { 2 } else { 0 };
    let max_height = match modal {
        InteractionModalView::Approval { .. } => MAX_APPROVAL_HEIGHT,
        InteractionModalView::Input { .. } => MAX_INPUT_HEIGHT,
        InteractionModalView::PlanApproval { .. } => MAX_PLAN_APPROVAL_HEIGHT,
    };
    let width = viewport
        .width
        .saturating_sub(horizontal_margin)
        .min(MAX_MODAL_WIDTH);
    let height = viewport
        .height
        .saturating_sub(vertical_margin)
        .min(max_height);
    let x = viewport
        .x
        .saturating_add(viewport.width.saturating_sub(width) / 2);
    let y = viewport
        .y
        .saturating_add(viewport.height.saturating_sub(height) / 2);

    Rect::new(x, y, width, height)
}

#[allow(clippy::too_many_arguments)]
fn render_approval(
    frame: &mut Frame<'_>,
    area: Rect,
    name: &str,
    args: &serde_json::Value,
    reason: &str,
    feedback_mode: bool,
    feedback_draft: &str,
    interaction_key_mode: InteractionKeyMode,
    approval_confirmation: bool,
) {
    let safe_name = sanitize_tool_text(name, MAX_TOOL_DETAIL_TEXT_BYTES);
    let safe_reason = sanitize_tool_text(reason, MAX_TOOL_DETAIL_TEXT_BYTES);
    let safe_arguments = bounded_arguments(args);
    let accent = Style::default()
        .fg(Color::Yellow)
        .add_modifier(Modifier::BOLD);
    let block = modal_block(" Approval required ", accent);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let (body, actions) = split_actions(inner);
    let tool_height = wrapped_height(&labeled_text("Tool", &safe_name, accent), body.width)
        .min(2)
        .min(body.height.saturating_sub(2))
        .max(1);
    let tool_area = take_top(body, tool_height);
    let after_tool = trim_top(body, tool_height);
    let reason_height = wrapped_height(&labeled_text("Reason", &safe_reason, accent), body.width)
        .min(3)
        .min(after_tool.height.saturating_sub(1))
        .max(1);
    let reason_area = take_top(after_tool, reason_height);
    let remaining_area = trim_top(after_tool, reason_height);

    frame.render_widget(
        Paragraph::new(labeled_text("Tool", &safe_name, accent)).wrap(Wrap { trim: false }),
        tool_area,
    );
    frame.render_widget(
        Paragraph::new(labeled_text("Reason", &safe_reason, accent)).wrap(Wrap { trim: false }),
        reason_area,
    );

    if feedback_mode && remaining_area.height >= 2 {
        let note_label = take_top(remaining_area, 1);
        let note_draft = trim_top(remaining_area, 1);
        frame.render_widget(
            Paragraph::new(Span::styled("Rejection note", accent)),
            note_label,
        );
        frame.render_widget(draft_paragraph(feedback_draft, note_draft), note_draft);
    } else {
        frame.render_widget(
            Paragraph::new(labeled_text("Arguments", &safe_arguments, accent))
                .wrap(Wrap { trim: false }),
            remaining_area,
        );
    }
    frame.render_widget(
        approval_actions(
            actions.width,
            interaction_key_mode,
            approval_confirmation,
            feedback_mode,
        ),
        actions,
    );
}

fn render_input(
    frame: &mut Frame<'_>,
    area: Rect,
    prompt: &str,
    draft: &str,
    interaction_key_mode: InteractionKeyMode,
) {
    let safe_prompt = sanitize_tool_text(prompt, MAX_TOOL_DETAIL_TEXT_BYTES);
    let accent = Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD);
    let block = modal_block(" Input required ", accent);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let (body, actions) = split_actions(inner);
    let prompt_height = wrapped_height(&labeled_text("Prompt", &safe_prompt, accent), body.width)
        .min(3)
        .min(body.height.saturating_sub(2))
        .max(1);
    let prompt_area = take_top(body, prompt_height);
    let after_prompt = trim_top(body, prompt_height);
    let response_label = take_top(after_prompt, 1);
    let draft_area = trim_top(after_prompt, 1);

    frame.render_widget(
        Paragraph::new(labeled_text("Prompt", &safe_prompt, accent)).wrap(Wrap { trim: false }),
        prompt_area,
    );
    frame.render_widget(
        Paragraph::new(Span::styled("Response", accent)),
        response_label,
    );
    frame.render_widget(draft_paragraph(draft, draft_area), draft_area);
    frame.render_widget(input_actions(actions.width, interaction_key_mode), actions);
}

fn render_compact(
    frame: &mut Frame<'_>,
    modal: &InteractionModalView,
    area: Rect,
    interaction_key_mode: InteractionKeyMode,
    approval_confirmation: bool,
) {
    match modal {
        InteractionModalView::Approval {
            name,
            args,
            reason,
            feedback_mode,
            feedback_draft,
            ..
        } => render_compact_approval(
            frame,
            area,
            name,
            args,
            reason,
            *feedback_mode,
            feedback_draft,
            interaction_key_mode,
            approval_confirmation,
        ),
        InteractionModalView::Input { prompt, draft, .. } => {
            render_compact_input(frame, area, prompt, draft, interaction_key_mode);
        }
        InteractionModalView::PlanApproval {
            plan,
            offered_modes,
            actions,
            feedback_draft,
            editing_feedback,
            ..
        } => render_compact_plan_approval(
            frame,
            area,
            plan,
            offered_modes,
            actions,
            feedback_draft,
            *editing_feedback,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_compact_approval(
    frame: &mut Frame<'_>,
    area: Rect,
    name: &str,
    args: &serde_json::Value,
    reason: &str,
    feedback_mode: bool,
    feedback_draft: &str,
    interaction_key_mode: InteractionKeyMode,
    approval_confirmation: bool,
) {
    let safe_name = sanitize_tool_text(name, MAX_TOOL_DETAIL_TEXT_BYTES);
    let safe_reason = sanitize_tool_text(reason, MAX_TOOL_DETAIL_TEXT_BYTES);
    let safe_arguments = bounded_arguments(args);
    let (body, actions) = split_actions(area);
    let accent = Style::default()
        .fg(Color::Yellow)
        .add_modifier(Modifier::BOLD);

    if feedback_mode && body.height >= 2 {
        frame.render_widget(
            compact_line("Reject", &safe_name, accent),
            take_top(body, 1),
        );
        frame.render_widget(
            draft_paragraph(feedback_draft, trim_top(body, 1)),
            trim_top(body, 1),
        );
    } else if body.height >= 3 {
        frame.render_widget(
            compact_line("Approval", &safe_name, accent),
            take_top(body, 1),
        );
        let after_tool = trim_top(body, 1);
        frame.render_widget(
            compact_line("Reason", &safe_reason, accent),
            take_top(after_tool, 1),
        );
        frame.render_widget(
            Paragraph::new(labeled_text("Args", &safe_arguments, accent))
                .wrap(Wrap { trim: false }),
            trim_top(after_tool, 1),
        );
    } else if body.height > 0 {
        frame.render_widget(
            Paragraph::new(format!(
                "Approval: {safe_name} | Reason: {safe_reason} | Args: {safe_arguments}"
            ))
            .wrap(Wrap { trim: false }),
            body,
        );
    }

    frame.render_widget(
        approval_actions(
            actions.width,
            interaction_key_mode,
            approval_confirmation,
            feedback_mode,
        ),
        actions,
    );
}

fn render_compact_input(
    frame: &mut Frame<'_>,
    area: Rect,
    prompt: &str,
    draft: &str,
    interaction_key_mode: InteractionKeyMode,
) {
    let safe_prompt = sanitize_tool_text(prompt, MAX_TOOL_DETAIL_TEXT_BYTES);
    let (body, actions) = split_actions(area);
    let accent = Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD);

    if body.height >= 2 {
        frame.render_widget(
            compact_line("Input", &safe_prompt, accent),
            take_top(body, 1),
        );
        let draft_area = trim_top(body, 1);
        frame.render_widget(draft_paragraph(draft, draft_area), draft_area);
    } else if body.height == 1 {
        frame.render_widget(draft_paragraph(draft, body), body);
    }

    frame.render_widget(input_actions(actions.width, interaction_key_mode), actions);
}

fn modal_block(title: &'static str, accent: Style) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(accent)
        .style(Style::default().bg(Color::Black))
        .title(title)
}

fn labeled_text(label: &'static str, value: &str, label_style: Style) -> Text<'static> {
    let mut parts = value.split('\n');
    let first = parts.next().unwrap_or_default();
    let mut lines = vec![Line::from(vec![
        Span::styled(format!("{label}  "), label_style),
        Span::raw(first.to_string()),
    ])];
    let indent = " ".repeat(label.len() + 2);
    lines.extend(
        parts.map(|part| Line::from(vec![Span::raw(indent.clone()), Span::raw(part.to_string())])),
    );
    Text::from(lines)
}

fn draft_paragraph(draft: &str, area: Rect) -> Paragraph<'static> {
    let safe_draft = sanitize_display_text(draft, MAX_COMPOSER_BYTES);
    let safe_draft = truncate_display_text(&safe_draft, MAX_COMPOSER_BYTES);
    let mut lines = safe_draft
        .split('\n')
        .map(|line| Line::raw(line.to_string()))
        .collect::<Vec<_>>();
    if let Some(last_line) = lines.last_mut() {
        last_line.spans.push(Span::styled(
            " ",
            Style::default().fg(Color::Black).bg(Color::Cyan),
        ));
    }
    let paragraph = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false });
    let scroll = if area.width == 0 || area.height == 0 {
        0
    } else {
        paragraph
            .line_count(area.width)
            .saturating_sub(usize::from(area.height))
    };
    paragraph.scroll((u16::try_from(scroll).unwrap_or(u16::MAX), 0))
}

fn bounded_arguments(args: &serde_json::Value) -> String {
    let safe = sanitize_json_value(args, 0);
    let rendered = serde_json::to_string_pretty(&safe).unwrap_or_else(|_| safe.to_string());
    truncate_display_text(&rendered, MAX_TOOL_DETAIL_TEXT_BYTES)
}

fn compact_line(label: &'static str, value: &str, accent: Style) -> Paragraph<'static> {
    Paragraph::new(Line::from(vec![
        Span::styled(format!("{label}: "), accent),
        Span::raw(value.to_string()),
    ]))
}

fn approval_actions(
    width: u16,
    interaction_key_mode: InteractionKeyMode,
    approval_confirmation: bool,
    feedback_mode: bool,
) -> Paragraph<'static> {
    let text = match interaction_key_mode {
        InteractionKeyMode::Direct => {
            if feedback_mode {
                if width >= 36 {
                    "[Enter] Reject with note   [Esc] Back"
                } else {
                    "Enter reject | Esc back"
                }
            } else if width >= 62 {
                "[Y] Approve once   [R] Reject note   [N / Esc] Reject once"
            } else if width >= 46 {
                "[Y] Approve once   [N / Esc] Reject once"
            } else if width >= 24 {
                "Y approve | N/Esc reject"
            } else if width >= 18 {
                "Y approve N/Esc no"
            } else if width >= 13 {
                "Y ok N/Esc no"
            } else {
                "Y/N"
            }
        }
        InteractionKeyMode::ConfirmWithFunctionKey => {
            if feedback_mode {
                "[F8] Reject with note   [Esc] Back"
            } else if approval_confirmation {
                "[F8] Confirm approve   [N / Esc] Reject"
            } else if width >= 24 {
                "Y select | F8 confirm | N/Esc reject"
            } else {
                "Y then F8; N/Esc no"
            }
        }
        InteractionKeyMode::Unavailable => "interaction unavailable",
    };
    Paragraph::new(text).style(
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )
}

fn render_plan_approval(
    frame: &mut Frame<'_>,
    area: Rect,
    plan: &rove_foundation::types::TaskPlan,
    offered_modes: &[rove_foundation::types::ApprovalPolicy],
    actions_list: &[rove_foundation::types::PlanApprovalAction],
    feedback_draft: &str,
    editing_feedback: bool,
) {
    let accent = Style::default()
        .fg(Color::Magenta)
        .add_modifier(Modifier::BOLD);
    let block = modal_block(" Plan review ", accent);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let (body, actions) = split_actions(inner);
    let safe_goal = sanitize_tool_text(&plan.goal, MAX_TOOL_DETAIL_TEXT_BYTES);
    let goal_height = wrapped_height(&labeled_text("Goal", &safe_goal, accent), body.width)
        .min(2)
        .min(body.height.saturating_sub(2))
        .max(1);
    let goal_area = take_top(body, goal_height);
    let after_goal = trim_top(body, goal_height);
    frame.render_widget(
        Paragraph::new(labeled_text("Goal", &safe_goal, accent)).wrap(Wrap { trim: false }),
        goal_area,
    );

    let note_height = if editing_feedback || !feedback_draft.is_empty() {
        3.min(after_goal.height.saturating_sub(1))
    } else {
        1.min(after_goal.height)
    };
    let steps_height = after_goal.height.saturating_sub(note_height);
    let steps_area = take_top(after_goal, steps_height);
    let note_area = trim_top(after_goal, steps_height);

    let steps_lines = if plan.steps.is_empty() {
        "(no steps)".to_string()
    } else {
        plan.steps
            .iter()
            .enumerate()
            .map(|(index, step)| {
                let title = sanitize_tool_text(&step.title, MAX_TOOL_DETAIL_TEXT_BYTES);
                format!("{}. {}", index + 1, title)
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    frame.render_widget(
        Paragraph::new(labeled_text("Steps", &steps_lines, accent)).wrap(Wrap { trim: false }),
        steps_area,
    );

    if note_area.height > 0 {
        if editing_feedback {
            let label = take_top(note_area, 1);
            let draft_area = trim_top(note_area, 1);
            frame.render_widget(
                Paragraph::new(Span::styled("Note (editing)", accent)),
                label,
            );
            if draft_area.height > 0 {
                frame.render_widget(draft_paragraph(feedback_draft, draft_area), draft_area);
            }
        } else {
            let note_text = if feedback_draft.trim().is_empty() {
                "(optional note - press F to edit)".to_string()
            } else {
                sanitize_display_text(feedback_draft, MAX_COMPOSER_BYTES)
            };
            frame.render_widget(
                Paragraph::new(labeled_text("Note", &note_text, accent)).wrap(Wrap { trim: false }),
                note_area,
            );
        }
    }

    frame.render_widget(
        plan_approval_actions_bar(offered_modes, actions_list, editing_feedback),
        actions,
    );
}

fn render_compact_plan_approval(
    frame: &mut Frame<'_>,
    area: Rect,
    plan: &rove_foundation::types::TaskPlan,
    offered_modes: &[rove_foundation::types::ApprovalPolicy],
    actions_list: &[rove_foundation::types::PlanApprovalAction],
    feedback_draft: &str,
    editing_feedback: bool,
) {
    let accent = Style::default()
        .fg(Color::Magenta)
        .add_modifier(Modifier::BOLD);
    let (body, actions) = split_actions(area);
    let safe_goal = sanitize_tool_text(&plan.goal, MAX_TOOL_DETAIL_TEXT_BYTES);
    if editing_feedback && body.height >= 2 {
        frame.render_widget(compact_line("Plan", &safe_goal, accent), take_top(body, 1));
        frame.render_widget(
            draft_paragraph(feedback_draft, trim_top(body, 1)),
            trim_top(body, 1),
        );
    } else if body.height > 0 {
        frame.render_widget(
            Paragraph::new(format!("Plan ({} steps): {safe_goal}", plan.steps.len()))
                .wrap(Wrap { trim: false }),
            body,
        );
    }
    frame.render_widget(
        plan_approval_actions_bar(offered_modes, actions_list, editing_feedback),
        actions,
    );
}

fn plan_approval_actions_bar(
    offered_modes: &[rove_foundation::types::ApprovalPolicy],
    actions: &[rove_foundation::types::PlanApprovalAction],
    editing_feedback: bool,
) -> Paragraph<'static> {
    use rove_foundation::types::{ApprovalPolicy, PlanApprovalAction};

    let text = if editing_feedback {
        "[Enter / Tab / Esc] Done editing note".to_string()
    } else {
        let mut parts = Vec::new();
        if actions.contains(&PlanApprovalAction::Approve) {
            for (index, mode) in offered_modes.iter().enumerate() {
                let label = match mode {
                    ApprovalPolicy::Ask => "ask",
                    ApprovalPolicy::Auto => "auto",
                    ApprovalPolicy::Never => "never",
                };
                if index == 0 {
                    parts.push(format!("[1/A] Approve ({label})"));
                } else {
                    parts.push(format!("[{}] Approve ({label})", index + 1));
                }
            }
        }
        if actions.contains(&PlanApprovalAction::Revise) {
            parts.push("[R/V] Revise".to_string());
        }
        if actions.contains(&PlanApprovalAction::EndDiscussion) {
            parts.push("[E/Esc] End".to_string());
        } else if actions.contains(&PlanApprovalAction::Reject) {
            parts.push("[N/Esc] Reject".to_string());
        }
        parts.push("[F] Note".to_string());
        parts.join("  ")
    };
    Paragraph::new(text).style(
        Style::default()
            .fg(Color::Magenta)
            .add_modifier(Modifier::BOLD),
    )
}

fn input_actions(width: u16, interaction_key_mode: InteractionKeyMode) -> Paragraph<'static> {
    let text = match interaction_key_mode {
        InteractionKeyMode::Direct => {
            if width >= 24 {
                "[Enter] Submit response"
            } else {
                "Enter submit"
            }
        }
        InteractionKeyMode::ConfirmWithFunctionKey => {
            if width >= 24 {
                "[F8] Submit response"
            } else {
                "F8 submit"
            }
        }
        InteractionKeyMode::Unavailable => "interaction unavailable",
    };
    Paragraph::new(text).style(
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )
}

fn wrapped_height(text: &Text<'_>, width: u16) -> u16 {
    if width == 0 {
        return 0;
    }
    let lines = Paragraph::new(text.clone())
        .wrap(Wrap { trim: false })
        .line_count(width);
    u16::try_from(lines).unwrap_or(u16::MAX)
}

fn split_actions(area: Rect) -> (Rect, Rect) {
    if area.height == 0 {
        return (area, area);
    }
    let actions = Rect::new(
        area.x,
        area.y.saturating_add(area.height - 1),
        area.width,
        1,
    );
    let body = Rect::new(area.x, area.y, area.width, area.height - 1);
    (body, actions)
}

fn take_top(area: Rect, height: u16) -> Rect {
    Rect::new(area.x, area.y, area.width, height.min(area.height))
}

fn trim_top(area: Rect, height: u16) -> Rect {
    let removed = height.min(area.height);
    Rect::new(
        area.x,
        area.y.saturating_add(removed),
        area.width,
        area.height - removed,
    )
}
