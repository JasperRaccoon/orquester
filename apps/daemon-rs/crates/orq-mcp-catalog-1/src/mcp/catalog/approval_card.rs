//! The rows and sections of an `ApprovalPreview`, as the tools' cards write them. TypeScript writes them as object literals.
use orq_api_5::api_pkg::{ApprovalPreviewFieldRow, ApprovalPreviewFieldState, ApprovalPreviewSection, ApprovalPreviewWarningLevel};

pub fn row(label: impl Into<String>, value: impl Into<String>) -> ApprovalPreviewFieldRow {
    ApprovalPreviewFieldRow { label: label.into(), value: value.into(), state: None }
}

pub fn flagged_row(label: impl Into<String>, value: impl Into<String>) -> ApprovalPreviewFieldRow {
    ApprovalPreviewFieldRow { state: Some(ApprovalPreviewFieldState::Flagged), ..row(label, value) }
}

pub fn fields(title: impl Into<String>, rows: Vec<ApprovalPreviewFieldRow>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Fields { title: Some(title.into()), rows }
}

pub const fn untitled_fields(rows: Vec<ApprovalPreviewFieldRow>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Fields { title: None, rows }
}

pub fn text(text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Text { title: None, text: text.into(), partial: None }
}

pub fn titled_text(title: impl Into<String>, text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Text { title: Some(title.into()), text: text.into(), partial: None }
}

pub fn code(title: impl Into<String>, language: &str, text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Code { title: title.into(), language: Some(language.to_owned()), text: text.into(), partial: None, sha256: None }
}

pub fn diff(title: impl Into<String>, unified_diff: String) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Diff { title: title.into(), unified_diff, partial: None }
}

pub fn caution(text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Warning { level: ApprovalPreviewWarningLevel::Caution, text: text.into() }
}

pub fn danger(text: impl Into<String>) -> ApprovalPreviewSection {
    ApprovalPreviewSection::Warning { level: ApprovalPreviewWarningLevel::Danger, text: text.into() }
}
