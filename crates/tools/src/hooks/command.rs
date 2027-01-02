//! Bounded, immutable command hooks loaded by the trusted application host.

use rove_core::ToolError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CommandHookConfig {
    pub pre_tool: Vec<CommandHook>,
    pub post_tool: Vec<CommandHook>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop: Vec<CommandHook>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandHook {
    #[serde(default)]
    pub tools: Vec<String>,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl CommandHookConfig {
    pub fn validate(&self) -> Result<(), ToolError> {
        let invalid = || {
            ToolError::InvalidInput {
            reason: "hooks require at most 32 commands, each with 1–32 exact tool names (1–128 ASCII identifier bytes, optional for stop hooks), a nonempty command of at most 32768 bytes without NUL, and an optional timeout of 1–3600000 ms".to_string(),
        }
        };
        let total = self
            .pre_tool
            .len()
            .saturating_add(self.post_tool.len())
            .saturating_add(self.stop.len());
        if total > 32 {
            return Err(invalid());
        }
        if self
            .pre_tool
            .iter()
            .chain(&self.post_tool)
            .any(|hook| !is_valid_hook(hook, true))
            || self.stop.iter().any(|hook| !is_valid_hook(hook, false))
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub fn call_cost(&self, tool: &str) -> u32 {
        1u32.saturating_add(
            self.pre_tool
                .iter()
                .chain(&self.post_tool)
                .filter(|hook| hook.matches(tool))
                .count() as u32,
        )
    }
}

impl CommandHook {
    pub fn matches(&self, tool: &str) -> bool {
        self.tools.iter().any(|name| name == tool)
    }

    pub fn args(&self) -> serde_json::Value {
        let mut args = serde_json::json!({"command": self.command});
        if let Some(timeout) = self.timeout_ms {
            args["timeout_ms"] = timeout.into();
        }
        args
    }
}

fn is_valid_hook(hook: &CommandHook, require_tools: bool) -> bool {
    (!require_tools || !hook.tools.is_empty())
        && hook.tools.len() <= 32
        && hook.tools.iter().all(|name| {
            !name.is_empty()
                && name.len() <= 128
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        })
        && !hook.command.trim().is_empty()
        && hook.command.len() <= 32768
        && !hook.command.contains('\0')
        && hook
            .timeout_ms
            .is_none_or(|timeout| (1..=3_600_000).contains(&timeout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_hooks_reject_unsafe_or_unbounded_configuration() {
        let valid = CommandHook {
            tools: vec!["write_file".to_string()],
            command: "echo ok".to_string(),
            timeout_ms: Some(1000),
        };
        for invalid in [
            CommandHook {
                tools: vec![],
                ..valid.clone()
            },
            CommandHook {
                tools: vec!["*".to_string()],
                ..valid.clone()
            },
            CommandHook {
                tools: vec!["write_file".to_string(); 33],
                ..valid.clone()
            },
            CommandHook {
                command: " ".to_string(),
                ..valid.clone()
            },
            CommandHook {
                command: "a".repeat(32769),
                ..valid.clone()
            },
            CommandHook {
                command: "a\0b".to_string(),
                ..valid.clone()
            },
            CommandHook {
                timeout_ms: Some(0),
                ..valid.clone()
            },
            CommandHook {
                timeout_ms: Some(3600001),
                ..valid.clone()
            },
        ] {
            assert!(
                CommandHookConfig {
                    pre_tool: vec![invalid],
                    post_tool: vec![],
                    stop: vec![],
                }
                .validate()
                .is_err()
            );
        }
        assert!(
            CommandHookConfig {
                pre_tool: vec![valid; 33],
                post_tool: vec![],
                stop: vec![],
            }
            .validate()
            .is_err()
        );
        assert!(serde_json::from_value::<CommandHookConfig>(serde_json::json!({"pre_tool":[{"tools":["read_file"],"command":"echo hi","ignore_approval":true}]})).is_err());
    }

    #[test]
    fn stop_hooks_allow_empty_tools_and_enforce_bounds() {
        let decoded: CommandHookConfig = serde_json::from_value(serde_json::json!({
            "stop": [{"command": "cargo test --quiet", "timeout_ms": 5000}]
        }))
        .unwrap();
        assert_eq!(decoded.stop.len(), 1);
        assert!(decoded.stop[0].tools.is_empty());
        decoded.validate().unwrap();

        let invalid_stop = CommandHook {
            tools: vec![],
            command: "   ".to_string(),
            timeout_ms: None,
        };
        assert!(
            CommandHookConfig {
                pre_tool: vec![],
                post_tool: vec![],
                stop: vec![invalid_stop],
            }
            .validate()
            .is_err()
        );

        let tool_hook = CommandHook {
            tools: vec!["write_file".to_string()],
            command: "echo ok".to_string(),
            timeout_ms: None,
        };
        let stop_hook = CommandHook {
            tools: vec![],
            command: "echo stop".to_string(),
            timeout_ms: None,
        };
        assert!(
            CommandHookConfig {
                pre_tool: vec![tool_hook; 32],
                post_tool: vec![],
                stop: vec![stop_hook],
            }
            .validate()
            .is_err()
        );
    }
}
