//! Bounded, immutable command hooks loaded by the trusted application host.

use rove_core::ToolError;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CommandHookConfig {
    pub pre_tool: Vec<CommandHook>,
    pub post_tool: Vec<CommandHook>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandHook {
    pub tools: Vec<String>,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl CommandHookConfig {
    pub fn validate(&self) -> Result<(), ToolError> {
        let invalid = || {
            ToolError::InvalidInput {
            reason: "hooks require at most 32 commands, each with 1–32 exact tool names (1–128 ASCII identifier bytes), a nonempty command of at most 32768 bytes without NUL, and an optional timeout of 1–3600000 ms".to_string(),
        }
        };
        if self.pre_tool.len().saturating_add(self.post_tool.len()) > 32 {
            return Err(invalid());
        }
        for hook in self.pre_tool.iter().chain(&self.post_tool) {
            if hook.tools.is_empty()
                || hook.tools.len() > 32
                || hook.tools.iter().any(|name| {
                    name.is_empty()
                        || name.len() > 128
                        || !name.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
                        })
                })
                || hook.command.trim().is_empty()
                || hook.command.len() > 32768
                || hook.command.contains('\0')
                || hook
                    .timeout_ms
                    .is_some_and(|timeout| !(1..=3_600_000).contains(&timeout))
            {
                return Err(invalid());
            }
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
                    post_tool: vec![]
                }
                .validate()
                .is_err()
            );
        }
        assert!(
            CommandHookConfig {
                pre_tool: vec![valid; 33],
                post_tool: vec![]
            }
            .validate()
            .is_err()
        );
        assert!(serde_json::from_value::<CommandHookConfig>(serde_json::json!({"pre_tool":[{"tools":["read_file"],"command":"echo hi","ignore_approval":true}]})).is_err());
    }
}
