use std::fmt::Write;
use std::path::{Path, PathBuf};

use crate::{ExportError, ExportMetadata, has_reference_section, write_atomic};

/// Renders UTF-8 Markdown, appending a `## 参考来源` appendix when
/// `meta.references` is non-empty and the draft does not already contain one.
pub(crate) fn render_markdown(draft_md: &str, meta: &ExportMetadata) -> String {
    let mut out = draft_md.to_string();

    if !meta.references.is_empty() && !has_reference_section(draft_md) {
        if !out.is_empty() {
            while out.ends_with('\n') {
                out.pop();
            }
            out.push_str("\n\n");
        }
        out.push_str("## 参考来源\n\n");
        for reference in &meta.references {
            if reference.locator.trim().is_empty() {
                let _ = writeln!(out, "- [{}] {}", reference.index, reference.label);
            } else {
                let _ = writeln!(
                    out,
                    "- [{}] {} — {}",
                    reference.index, reference.label, reference.locator
                );
            }
        }
    } else if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }

    out
}

/// Exports `draft_md` as UTF-8 Markdown atomically via temp sibling + rename.
pub fn export_markdown(
    draft_md: &str,
    meta: &ExportMetadata,
    output_path: &Path,
) -> Result<PathBuf, ExportError> {
    let rendered = render_markdown(draft_md, meta);
    write_atomic(output_path, rendered.as_bytes())
}
