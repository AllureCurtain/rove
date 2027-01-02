//! Per-execution prompt calibration. Samples only compare exact prefix extensions.
use rove_foundation::prompt_metadata::{
    estimate_messages_tokens, estimate_text_tokens, prompt_hash,
};
use rove_models::{Message, ModelToolSchema};

#[derive(Default)]
pub(crate) struct TurnWindow {
    pub goal_position: Option<usize>,
    pub compacted: usize,
    pub ratio: usize,
    schema_tokens: usize,
    sent: Option<SentPrompt>,
    anchor: Option<SentPrompt>,
    samples: Vec<usize>,
    lower_count: usize,
    last_response: Option<std::time::Instant>,
}

struct SentPrompt {
    len: usize,
    hash: String,
    raw: usize,
    actual: usize,
    trailing: Option<usize>,
}

impl TurnWindow {
    pub fn new(goal_position: Option<usize>, tools: &[ModelToolSchema]) -> Self {
        let schema_tokens = if tools.is_empty() {
            0
        } else {
            estimate_text_tokens(&serde_json::to_string(tools).unwrap_or_default())
        };
        Self {
            goal_position,
            schema_tokens,
            ratio: 100,
            ..Self::default()
        }
    }

    pub fn estimate(&self, messages: &[Message]) -> usize {
        let raw = estimate_messages_tokens(messages) + self.schema_tokens;
        if let Some(anchor) = self.prefix(messages) {
            let tail = raw.saturating_sub(anchor.raw);
            return anchor
                .actual
                .saturating_add(tail.saturating_mul(self.ratio).div_ceil(100));
        }
        raw
    }

    fn prefix(&self, messages: &[Message]) -> Option<&SentPrompt> {
        self.anchor.as_ref().filter(|last| {
            messages.len() >= last.len && prompt_hash(&messages[..last.len]) == last.hash
        })
    }

    pub fn sent(&mut self, messages: &[Message], hash: &str) {
        let raw = estimate_messages_tokens(messages) + self.schema_tokens;
        let trailing = self
            .prefix(messages)
            .map(|anchor| raw.saturating_sub(anchor.raw));
        self.sent = Some(SentPrompt {
            len: messages.len(),
            hash: hash.to_owned(),
            raw,
            actual: 0,
            trailing,
        });
    }

    /// Collapse only durable older payloads. Changing the in-memory view freezes
    /// the projection for every later turn while leaving canonical history intact.
    pub fn microcompact(
        &self,
        history: &mut [Message],
        prefix_tokens: usize,
        soft: usize,
    ) -> Option<&'static str> {
        let start = self.compacted.min(history.len());
        let history = &mut history[start..];
        let cold = self
            .last_response
            .is_none_or(|t| t.elapsed().as_secs() >= 300);
        let units = super::manager::replay_safe_history_suffix_units(history);
        let older = units.get(units.len().checked_sub(2)?)?.start;
        let mut candidates = Vec::new();
        let mut image_candidates = Vec::new();
        let mut saving = 0usize;
        for (i, msg) in history[..older].iter().enumerate() {
            if msg.role != rove_models::Role::Tool {
                continue;
            }
            let image_count = msg
                .content_blocks
                .iter()
                .filter(|b| matches!(b, rove_models::ContentBlock::Image { .. }))
                .count();
            if image_count > 0 {
                saving += image_count.saturating_mul(1_024);
                image_candidates.push(i);
            }
            if msg.content.len() < 4096 {
                continue;
            }
            let Some(
                name @ ("read_file" | "read_document" | "code_outline" | "run_shell"
                | "search_code" | "list_directory" | "glob_paths"),
            ) = msg.tool_name.as_deref()
            else {
                continue;
            };
            let Some(id) = msg.content_blocks.iter().find_map(|b| match b {
                rove_models::ContentBlock::RichReference {
                    kind, reference, ..
                } if kind == "tool_artifact" => Some(reference),
                _ => None,
            }) else {
                continue;
            };
            let text = format!(
                "[{name}: {} bytes retained as artifact_id={id}]",
                msg.content.len()
            );
            saving +=
                estimate_text_tokens(&msg.content).saturating_sub(estimate_text_tokens(&text));
            candidates.push((i, text));
        }
        let saving = saving.saturating_mul(self.ratio).div_ceil(100);
        let unanchored = prefix_tokens + estimate_messages_tokens(history) + self.schema_tokens;
        let pressure = self
            .anchor
            .as_ref()
            .map_or(unanchored, |a| a.actual.max(unanchored));
        if (candidates.is_empty() && image_candidates.is_empty())
            || (!cold
                && (pressure < soft.saturating_mul(9) / 10
                    || saving < 20_000.min(soft * 15 / 100)
                    || pressure.saturating_sub(saving) >= soft))
        {
            return None;
        }
        for i in image_candidates {
            history[i]
                .content_blocks
                .retain(|b| !matches!(b, rove_models::ContentBlock::Image { .. }));
        }
        for (i, text) in candidates {
            let msg = &mut history[i];
            msg.content = text;
            msg.content_blocks
                .retain(|b| matches!(b, rove_models::ContentBlock::RichReference { .. }));
            msg.content_blocks
                .insert(0, rove_models::ContentBlock::text(msg.content.clone()));
        }
        Some(if cold { "micro_cold" } else { "micro_hot" })
    }

    pub fn observe(&mut self, actual: u32) {
        self.last_response = Some(std::time::Instant::now());
        let Some(mut sent) = self.sent.take() else {
            return;
        };
        sent.actual = actual as usize;
        if actual == 0 || sent.actual > sent.raw.saturating_mul(8) {
            return;
        }
        if let (Some(previous), Some(tail)) = (&self.anchor, sent.trailing)
            && tail > 0
        {
            let growth = sent.actual.saturating_sub(previous.actual);
            let sample = growth.saturating_mul(100).div_ceil(tail);
            if !(25..=500).contains(&sample) {
                return;
            }
            self.samples.push(sample);
            if self.samples.len() > 5 {
                self.samples.remove(0);
            }
            if sample >= self.ratio {
                self.ratio = sample;
                self.lower_count = 0;
            } else {
                self.lower_count += 1;
                if self.lower_count >= 3 {
                    let mut sorted = self.samples.clone();
                    sorted.sort_unstable();
                    self.ratio = sorted[sorted.len() / 2].clamp(85, self.ratio);
                    self.lower_count = 0;
                }
            }
        }
        self.anchor = Some(sent);
    }
}

/// Preserve all system guidance, the active user request and native tool pairing.
pub(crate) fn shrink_rejected_prompt(messages: &mut Vec<Message>) -> bool {
    use rove_models::Role;
    let first = messages
        .iter()
        .take_while(|m| m.role == Role::System)
        .count();
    let last_user = messages
        .iter()
        .rposition(|m| m.role == Role::User)
        .unwrap_or(first);
    if last_user > first {
        let units = super::manager::replay_safe_history_suffix_units(&messages[first..last_user]);
        if let Some(unit) = units.get(units.len().div_ceil(5).saturating_sub(1)) {
            messages.drain(first..first + unit.end);
            return true;
        }
    }
    let Some(tool) = messages
        .iter_mut()
        .filter(|m| m.role == Role::Tool && m.content.len() > 1024)
        .max_by_key(|m| m.content.len())
    else {
        return false;
    };
    tool.content
        .truncate(tool.content.floor_char_boundary(tool.content.len() / 2));
    tool.content
        .push_str(" [output truncated after context limit]");
    tool.content_blocks
        .retain(|b| matches!(b, rove_models::ContentBlock::RichReference { .. }));
    if !tool.content_blocks.is_empty() {
        tool.content_blocks
            .insert(0, rove_models::ContentBlock::text(tool.content.clone()));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microcompaction_protects_recent_results_and_needs_a_durable_reference() {
        let mut old = Message::tool_with_status(
            "x".repeat(12_000),
            None,
            None,
            Some("read_file".into()),
            rove_models::ToolResultStatus::Ok,
        );
        old.content_blocks
            .push(rove_models::ContentBlock::RichReference {
                kind: "tool_artifact".into(),
                reference: "artifact-1".into(),
                mime_type: None,
                title: None,
            });
        let mut messages = vec![old.clone(), Message::assistant("recent"), old.clone()];
        let mut window = TurnWindow::new(Some(0), &[]);
        window.last_response = Some(std::time::Instant::now());
        assert_eq!(window.microcompact(&mut messages, 0, 100_000), None);
        assert_eq!(
            window.microcompact(&mut messages, 0, 6500),
            Some("micro_hot")
        );
        assert_eq!(messages[2], old);
        assert!(messages[0].content.contains("artifact-1"));
        messages[0] = old;
        window.last_response = None;
        assert_eq!(
            window.microcompact(&mut messages, 0, 100_000),
            Some("micro_cold")
        );
        assert_eq!(window.microcompact(&mut messages, 0, 100_000), None);
    }

    #[test]
    fn microcompaction_includes_prefix_tokens_and_scales_saving_by_ratio() {
        let mut old = Message::tool_with_status(
            "x".repeat(8_000),
            None,
            None,
            Some("read_file".into()),
            rove_models::ToolResultStatus::Ok,
        );
        old.content_blocks
            .push(rove_models::ContentBlock::RichReference {
                kind: "tool_artifact".into(),
                reference: "artifact-2".into(),
                mime_type: None,
                title: None,
            });
        let mut messages = vec![old.clone(), Message::assistant("recent"), old.clone()];
        let mut window = TurnWindow::new(Some(0), &[]);
        window.last_response = Some(std::time::Instant::now());
        // History alone (~4,000 tokens) is below 90% of soft=10,000 (9,000),
        // but prefix_tokens=6,000 pushes pressure to ~10,000 >= 9,000 and the
        // saving (~2,000 tokens >= 1,500) drops pressure below soft=10,000.
        assert_eq!(window.microcompact(&mut messages, 0, 10_000), None);
        assert_eq!(
            window.microcompact(&mut messages, 6_000, 10_000),
            Some("micro_hot")
        );

        // Reset and check ratio scaling: with ratio=200, saving doubles so
        // pressure=12,000 drops below soft=10,000 even when raw saving (~2,000)
        // would leave pressure >= 10,000.
        messages[0] = old;
        window.ratio = 200;
        assert_eq!(
            window.microcompact(&mut messages, 8_000, 10_000),
            Some("micro_hot")
        );
    }

    #[test]
    fn emergency_shrink_removes_a_complete_transaction() {
        let mut history = vec![
            Message::system("rules"),
            Message::assistant_with_tool_calls(
                "",
                vec![rove_models::ToolCallRef {
                    id: "call".into(),
                    name: "echo".into(),
                    args: serde_json::json!({}),
                }],
            ),
            Message::tool_with_status(
                "result",
                Some("call".into()),
                None,
                Some("echo".into()),
                rove_models::ToolResultStatus::Ok,
            ),
            Message::user("goal"),
        ];
        assert!(shrink_rejected_prompt(&mut history));
        assert_eq!(
            history,
            vec![Message::system("rules"), Message::user("goal")]
        );
        assert!(!shrink_rejected_prompt(&mut history));
    }

    #[test]
    fn calibration_uses_exact_extensions_and_reacts_asymmetrically() {
        let mut window = TurnWindow::new(Some(0), &[]);
        let mut messages = vec![Message::user("中文注释".repeat(10))];
        assert_eq!(window.estimate(&messages), 44);
        let mut actual = 50;
        for ratio in [100, 200, 200, 200, 85] {
            window.sent(&messages, &prompt_hash(&messages));
            window.observe(actual);
            assert_eq!(window.ratio, ratio);
            messages.push(Message::user("汉".repeat(96)));
            assert_eq!(window.estimate(&messages), actual as usize + ratio);
            actual += if messages.len() == 2 { 200 } else { 70 };
        }
        messages[0] = Message::user("replacement");
        assert_eq!(
            window.estimate(&messages),
            estimate_messages_tokens(&messages)
        );
    }
}
