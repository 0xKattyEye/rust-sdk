//! Tool name validation utilities according to SEP: Specify Format for Tool Names
//!
//! Tool names SHOULD be between 1 and 128 characters in length (inclusive).
//! Tool names are case-sensitive.
//! Allowed characters: uppercase and lowercase ASCII letters (A-Z, a-z), digits
//! (0-9), underscore (_), dash (-), and dot (.).
//! Tool names SHOULD NOT contain spaces, commas, or other special characters.

use std::collections::HashSet;

/// 128-bit ASCII lookup table derived at compile time from the exact SEP allowed character set.
const VALID_TOOL_NAME_MASK: [u64; 2] = {
    let mut mask = [0u64; 2];
    let allowed = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-";
    let mut i = 0;
    while i < allowed.len() {
        let b = allowed[i] as usize;
        mask[b >> 6] |= 1u64 << (b & 63);
        i += 1;
    }
    mask
};

#[inline]
fn is_valid_tool_name_byte(b: u8) -> bool {
    (b < 128) && ((VALID_TOOL_NAME_MASK[(b >> 6) as usize] >> (b & 63)) & 1 != 0)
}

#[inline]
fn is_valid_tool_name_chunk(chunk: [u8; 8]) -> bool {
    const HI_MASK: u64 = 0x8080_8080_8080_8080;

    let w = u64::from_ne_bytes(chunk);
    // High bit must be clear in every lane (pure ASCII), which also guarantees
    // the additions below never carry across byte lanes for lo >= 45.
    if (w & HI_MASK) != 0 {
        return false;
    }

    #[inline]
    fn in_range(w: u64, lo: u8, hi: u8) -> u64 {
        let ge_lo = w.wrapping_add((0x80 - lo as u64) * 0x0101_0101_0101_0101);
        let le_hi = !w.wrapping_add((0x7f - hi as u64) * 0x0101_0101_0101_0101);
        ge_lo & le_hi & HI_MASK
    }

    #[inline]
    fn eq_byte(w: u64, b: u8) -> u64 {
        let x = w ^ ((b as u64) * 0x0101_0101_0101_0101);
        x.wrapping_sub(0x0101_0101_0101_0101) & !x & HI_MASK
    }

    let valid = in_range(w, b'0', b'9')
        | in_range(w, b'A', b'Z')
        | in_range(w, b'a', b'z')
        | eq_byte(w, b'_')
        | eq_byte(w, b'-')
        | eq_byte(w, b'.');
    valid == HI_MASK
}

#[inline]
fn is_all_valid_tool_name_bytes(bytes: &[u8]) -> bool {
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        if !is_valid_tool_name_chunk(chunk.try_into().expect("8-byte chunk")) {
            return false;
        }
    }
    for &b in chunks.remainder() {
        if !is_valid_tool_name_byte(b) {
            return false;
        }
    }
    true
}

/// Result of tool name validation containing validation status and warnings.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolNameValidationResult {
    /// Whether the tool name is valid according to the specification
    is_valid: bool,
    /// Array of warning messages about non-conforming aspects of the tool name
    warnings: Vec<String>,
}

impl ToolNameValidationResult {
    /// Create a new validation result
    fn new(is_valid: bool, warnings: Vec<String>) -> Self {
        Self { is_valid, warnings }
    }
}

/// Validates a tool name according to the SEP specification.
fn validate_tool_name(name: &str) -> ToolNameValidationResult {
    // Check length
    if name.is_empty() {
        return ToolNameValidationResult::new(false, vec!["Tool name cannot be empty".to_string()]);
    }

    if name.len() > 128 {
        return ToolNameValidationResult::new(
            false,
            vec![format!(
                "Tool name exceeds maximum length of 128 characters (current: {})",
                name.len()
            )],
        );
    }

    // Fast path: 8-byte SWAR + tail ASCII bitmask check with zero heap allocations when
    // the name is valid and has no leading/trailing dash or dot warnings.
    let bytes = name.as_bytes();
    let all_valid = is_all_valid_tool_name_bytes(bytes);
    if all_valid
        && !matches!(bytes[0], b'-' | b'.')
        && !matches!(bytes[bytes.len() - 1], b'-' | b'.')
    {
        return ToolNameValidationResult::new(true, Vec::new());
    }

    let mut warnings = Vec::new();

    // Check for specific problematic patterns (these are warnings, not validation failures)
    if bytes.contains(&b' ') {
        warnings.push("Tool name contains spaces, which may cause parsing issues".to_string());
    }

    if bytes.contains(&b',') {
        warnings.push("Tool name contains commas, which may cause parsing issues".to_string());
    }

    // Check for potentially confusing patterns (leading/trailing dashes, dots, slashes)
    if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        warnings.push(
            "Tool name starts or ends with a dash, which may cause parsing issues in some contexts"
                .to_string(),
        );
    }

    if bytes[0] == b'.' || bytes[bytes.len() - 1] == b'.' {
        warnings.push(
            "Tool name starts or ends with a dot, which may cause parsing issues in some contexts"
                .to_string(),
        );
    }

    if !all_valid {
        let mut invalid_chars = HashSet::new();
        for ch in name.chars() {
            if !ch.is_ascii() || !is_valid_tool_name_byte(ch as u8) {
                invalid_chars.insert(ch);
            }
        }

        let invalid_chars_list: Vec<String> =
            invalid_chars.iter().map(|c| format!("\"{}\"", c)).collect();
        warnings.push(format!(
            "Tool name contains invalid characters: {}",
            invalid_chars_list.join(", ")
        ));
        warnings.push(
            "Allowed characters are: A-Z, a-z, 0-9, underscore (_), dash (-), and dot (.)"
                .to_string(),
        );

        return ToolNameValidationResult::new(false, warnings);
    }

    ToolNameValidationResult::new(true, warnings)
}

/// Issues warnings for non-conforming tool names.
fn issue_tool_name_warning(name: &str, warnings: &[String]) {
    tracing::warn!("Tool name validation warning for \"{}\":", name);
    for warning in warnings {
        tracing::warn!("  - {}", warning);
    }
    tracing::warn!("Tool registration will proceed, but this may cause compatibility issues.");
    tracing::warn!("Consider updating the tool name to conform to the MCP tool naming standard.");
    tracing::warn!(
        "See SEP: Specify Format for Tool Names (https://github.com/modelcontextprotocol/modelcontextprotocol/issues/986) for more details."
    );
}

/// Validates a tool name and issues warnings for non-conforming names.
pub fn validate_and_warn_tool_name(name: &str) -> bool {
    let result = validate_tool_name(name);

    if !result.warnings.is_empty() {
        issue_tool_name_warning(name, &result.warnings);
    }

    result.is_valid
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_valid_tool_names() {
        let max_length_name = "a".repeat(128);
        let valid_names = vec![
            "my_tool",
            "MyTool",
            "my-tool",
            "my.tool",
            "tool123",
            "a",
            max_length_name.as_str(), // Maximum length
        ];

        for name in valid_names {
            let result = validate_tool_name(name);
            assert!(result.is_valid, "Tool name '{}' should be valid", name);
        }
    }

    #[test]
    fn test_empty_tool_name() {
        let result = validate_tool_name("");
        assert!(!result.is_valid);
        assert!(
            result
                .warnings
                .contains(&"Tool name cannot be empty".to_string())
        );
    }

    #[test]
    fn test_too_long_tool_name() {
        let name = "a".repeat(129);
        let result = validate_tool_name(&name);
        assert!(!result.is_valid);
        assert!(result.warnings[0].contains("exceeds maximum length"));
    }

    #[test]
    fn test_tool_name_with_spaces() {
        let result = validate_tool_name("my tool");
        assert!(!result.is_valid);
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.contains("contains spaces"))
        );
    }

    #[test]
    fn test_tool_name_with_commas() {
        let result = validate_tool_name("my,tool");
        assert!(!result.is_valid);
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.contains("contains commas"))
        );
    }

    #[test]
    fn test_tool_name_starting_with_dash() {
        let result = validate_tool_name("-tool");
        assert!(result.is_valid); // Still valid, but has warning
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.contains("starts or ends with a dash"))
        );
    }

    #[test]
    fn test_tool_name_ending_with_dot() {
        let result = validate_tool_name("tool.");
        assert!(result.is_valid); // Still valid, but has warning
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.contains("starts or ends with a dot"))
        );
    }

    #[test]
    fn test_tool_name_with_invalid_characters() {
        let result = validate_tool_name("my@tool");
        assert!(!result.is_valid);
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.contains("contains invalid characters"))
        );
    }

    #[test]
    fn test_tool_name_all_special_characters_allowed() {
        let valid_chars = vec!['_', '-', '.'];
        for ch in valid_chars {
            let name = format!("tool{}", ch);
            let result = validate_tool_name(&name);
            assert!(
                result.is_valid,
                "Tool name with character '{}' should be valid",
                ch
            );
        }
    }

    #[test]
    fn test_minimum_length() {
        let result = validate_tool_name("a");
        assert!(result.is_valid);
    }

    #[test]
    fn test_maximum_length() {
        let name = "a".repeat(128);
        let result = validate_tool_name(&name);
        assert!(result.is_valid);
    }

    #[test]
    fn test_ascii_and_utf8_validation_exhaustive() {
        let allowed = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-";
        for byte in 0u8..=255 {
            for lane in 0..8usize {
                let mut chunk = *b"aaaaaaaa";
                chunk[lane] = byte;
                assert_eq!(
                    is_all_valid_tool_name_bytes(&chunk),
                    is_valid_tool_name_byte(byte),
                    "SWAR mismatch for byte {byte:#04x} at lane {lane}"
                );
            }
        }
        for byte in 0u8..=127 {
            let ch = byte as char;
            let name = format!("a{ch}b");
            let result = validate_tool_name(&name);
            let expected_valid = allowed.contains(ch);
            assert_eq!(
                result.is_valid, expected_valid,
                "ASCII byte {byte} ({ch:?}) mismatch"
            );
            if expected_valid {
                assert!(result.warnings.is_empty());
            } else {
                assert!(
                    result
                        .warnings
                        .iter()
                        .any(|w| w.contains("contains invalid characters"))
                );
            }
        }

        // Non-ASCII multi-byte characters must be rejected and reported.
        let unicode = validate_tool_name("tool-名称");
        assert!(!unicode.is_valid);
        assert!(
            unicode
                .warnings
                .iter()
                .any(|w| w.contains("\"名\"") && w.contains("\"称\""))
        );

        // Leading and trailing warnings apply to both single-char and multi-char names.
        let both = validate_tool_name("-.");
        assert!(both.is_valid);
        assert!(
            both.warnings
                .iter()
                .any(|w| w.contains("starts or ends with a dash"))
        );
        assert!(
            both.warnings
                .iter()
                .any(|w| w.contains("starts or ends with a dot"))
        );
        for (name, expected) in [
            ("-", "starts or ends with a dash"),
            (".", "starts or ends with a dot"),
        ] {
            let res = validate_tool_name(name);
            assert!(res.is_valid);
            assert!(res.warnings.iter().any(|w| w.contains(expected)));
        }
    }
}
