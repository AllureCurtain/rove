//! A conservative ECMA subset with equivalent behavior in the linear engine.
//!
//! The evaluator's translation is best-effort: native word boundaries and
//! extensions can otherwise silently weaken the advertised constraint. Reject
//! those constructs rather than interpreting them as Rust regex syntax.

pub(super) fn is_supported(pattern: &str) -> bool {
    if !jsonschema_regex::is_valid_ecma_regex(pattern) {
        return false;
    }
    let mut chars = pattern.chars().peekable();
    let mut in_class = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('d' | 'D' | 's' | 'S' | 'w' | 'W' | 't' | 'n' | 'r' | 'f' | 'v') => {}
                Some('u') => {
                    if !(0..4).all(|_| chars.next().is_some_and(|c| c.is_ascii_hexdigit())) {
                        return false;
                    }
                }
                Some('x') => {
                    if !(0..2).all(|_| chars.next().is_some_and(|c| c.is_ascii_hexdigit())) {
                        return false;
                    }
                }
                Some(
                    '.' | '^' | '$' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|'
                    | '/' | '\\',
                ) => {}
                Some('-') if in_class => {}
                _ => return false,
            },
            '[' if in_class => return false,
            '[' => in_class = true,
            ']' => in_class = false,
            '(' if !in_class && chars.peek() == Some(&'?') => {
                chars.next();
                if chars.next() != Some(':') {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}
