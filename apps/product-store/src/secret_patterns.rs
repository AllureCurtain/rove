//! Compatibility path for the shared foundation secret-pattern table.

pub use rove_foundation::secret_patterns::{
    SECRET_PATTERN_MARKER, SECRET_PREFIXES, SecretPrefix, contains_secret_pattern,
    find_ascii_case_insensitive, redact_secret_patterns, truncate_utf8,
};
