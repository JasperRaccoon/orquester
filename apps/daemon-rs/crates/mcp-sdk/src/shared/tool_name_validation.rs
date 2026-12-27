//! Port of `@modelcontextprotocol/sdk/shared/toolNameValidation.js`: tool names after SEP-986.
use rt::str16;

/// What [`validate_tool_name`] finds.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolNameValidation {
    pub is_valid: bool,
    pub warnings: Vec<String>,
}
/// Whether a tool may have this name, and what is odd about it.
pub fn validate_tool_name(name: &str) -> ToolNameValidation {
    let invalid = |warning: String| ToolNameValidation { is_valid: false, warnings: vec![warning] };
    if name.is_empty() {
        return invalid("Tool name cannot be empty".into());
    }
    let length = str16::len(name);
    if length > 128 {
        return invalid(format!("Tool name exceeds maximum length of 128 characters (current: {length})"));
    }
    let mut warnings: Vec<String> = vec![];
    let mut warn = |on: bool, text: &str| {
        if on {
            warnings.push(text.into());
        }
    };
    warn(name.contains(' '), "Tool name contains spaces, which may cause parsing issues");
    warn(name.contains(','), "Tool name contains commas, which may cause parsing issues");
    let edge = |c| name.starts_with(c) || name.ends_with(c);
    warn(edge('-'), "Tool name starts or ends with a dash, which may cause parsing issues in some contexts");
    warn(edge('.'), "Tool name starts or ends with a dot, which may cause parsing issues in some contexts");
    let mut bad: Vec<u16> = vec![];
    for unit in name.encode_utf16() {
        let ok = u8::try_from(unit).is_ok_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !ok && !bad.contains(&unit) {
            bad.push(unit);
        }
    }
    let is_valid = bad.is_empty();
    if !is_valid {
        // Halves of a pair are printed each on its own, as U+FFFD.
        let list: Vec<String> = bad.iter().map(|unit| format!("\"{}\"", str16::from_units(&[*unit]))).collect();
        warnings.push(format!("Tool name contains invalid characters: {}", list.join(", ")));
        warnings.push("Allowed characters are: A-Z, a-z, 0-9, underscore (_), dash (-), and dot (.)".into());
    }
    ToolNameValidation { is_valid, warnings }
}
/// Writes the warnings to stderr (`console.warn`).
pub fn issue_tool_name_warning(name: &str, warnings: &[String]) {
    if warnings.is_empty() {
        return;
    }
    eprintln!("Tool name validation warning for \"{name}\":");
    for warning in warnings {
        eprintln!("  - {warning}");
    }
    eprintln!("Tool registration will proceed, but this may cause compatibility issues.");
    eprintln!("Consider updating the tool name to conform to the MCP tool naming standard.");
    eprintln!(
        "See SEP: Specify Format for Tool Names (https://github.com/modelcontextprotocol/modelcontextprotocol/issues/986) for more details."
    );
}
/// Both; whether the name is valid.
pub fn validate_and_warn_tool_name(name: &str) -> bool {
    let result = validate_tool_name(name);
    issue_tool_name_warning(name, &result.warnings);
    result.is_valid
}
