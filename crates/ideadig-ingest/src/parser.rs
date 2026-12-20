use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::IngestError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DocFormat {
    Markdown,
    Text,
    Docx,
    Pdf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedDocument {
    pub path: PathBuf,
    pub sha256: String,
    pub format: DocFormat,
    pub title: String,
    pub extracted_text: String,
    pub word_count: usize,
    pub frontmatter_yaml: Option<String>,
}

pub fn parse_file(path: &Path) -> Result<ParsedDocument, IngestError> {
    let format = detect_format(path)
        .ok_or_else(|| IngestError::UnsupportedFormat(path.to_path_buf()))?;
    let bytes = std::fs::read(path).map_err(|source| IngestError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let sha256 = sha256_hex(&bytes);
    parse_bytes(path, format, &bytes, sha256)
}

pub(crate) fn detect_format(path: &Path) -> Option<DocFormat> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "md" | "markdown" => Some(DocFormat::Markdown),
        "txt" => Some(DocFormat::Text),
        "docx" => Some(DocFormat::Docx),
        "pdf" => Some(DocFormat::Pdf),
        _ => None,
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

pub(crate) fn parse_bytes(
    path: &Path,
    format: DocFormat,
    bytes: &[u8],
    sha256: String,
) -> Result<ParsedDocument, IngestError> {
    let (title, extracted_text, frontmatter_yaml) = match format {
        DocFormat::Markdown | DocFormat::Text => parse_text(path, bytes),
        DocFormat::Docx => {
            let (title, text) = parse_docx(path, bytes)?;
            (title, text, None)
        }
        DocFormat::Pdf => {
            let (title, text) = parse_pdf(path)?;
            (title, text, None)
        }
    };

    let word_count = count_words(&extracted_text);

    Ok(ParsedDocument {
        path: path.to_path_buf(),
        sha256,
        format,
        title,
        extracted_text,
        word_count,
        frontmatter_yaml,
    })
}

fn parse_text(path: &Path, bytes: &[u8]) -> (String, String, Option<String>) {
    let raw = String::from_utf8_lossy(bytes);
    let (frontmatter_yaml, body) = split_frontmatter(&raw);

    let title = frontmatter_yaml
        .as_deref()
        .and_then(extract_frontmatter_title)
        .or_else(|| extract_first_h1(body))
        .unwrap_or_else(|| file_stem_title(path));

    (title, body.trim().to_string(), frontmatter_yaml)
}

fn split_frontmatter(input: &str) -> (Option<String>, &str) {
    let stripped = input.strip_prefix('\u{feff}').unwrap_or(input);
    let after_open = if let Some(rest) = stripped.strip_prefix("---\n") {
        rest
    } else if let Some(rest) = stripped.strip_prefix("---\r\n") {
        rest
    } else {
        return (None, stripped);
    };

    let mut offset = 0;
    for line in after_open.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed == "---" || trimmed == "..." {
            let yaml = after_open[..offset].trim_end_matches(['\r', '\n']);
            let body = &after_open[offset + line.len()..];
            return (Some(yaml.to_string()), body);
        }
        offset += line.len();
    }

    (None, stripped)
}

fn extract_frontmatter_title(yaml: &str) -> Option<String> {
    for line in yaml.lines() {
        if let Some(rest) = line.strip_prefix("title:") {
            let trimmed = rest.trim();
            let unquoted = trimmed
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| trimmed.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(trimmed)
                .trim();
            if !unquoted.is_empty() {
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

fn extract_first_h1(body: &str) -> Option<String> {
    let mut in_code_fence = false;
    for line in body.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("# ") {
            let heading = rest.trim().trim_end_matches('#').trim();
            if !heading.is_empty() {
                return Some(heading.to_string());
            }
        }
    }
    None
}

fn file_stem_title(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Untitled")
        .to_string()
}

fn parse_docx(path: &Path, bytes: &[u8]) -> Result<(String, String), IngestError> {
    let docx = docx_rs::read_docx(bytes).map_err(|err| IngestError::DocxParse {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;

    let mut blocks = Vec::new();
    let mut heading_title = None;

    for child in &docx.document.children {
        match child {
            docx_rs::DocumentChild::Paragraph(para) => {
                let text = extract_paragraph_text(para);
                if !text.is_empty() {
                    if heading_title.is_none() && is_heading_paragraph(para) {
                        heading_title = Some(text.clone());
                    }
                    blocks.push(text);
                }
            }
            docx_rs::DocumentChild::Table(table) => {
                extract_table_text(table, &mut blocks);
            }
            _ => {}
        }
    }

    let extracted_text = blocks.join("\n\n");
    let title = heading_title.unwrap_or_else(|| file_stem_title(path));
    Ok((title, extracted_text))
}

fn is_heading_paragraph(para: &docx_rs::Paragraph) -> bool {
    para.property.style.as_ref().is_some_and(|style| {
        let lower = style.val.to_ascii_lowercase();
        lower.starts_with("heading") || lower == "title"
    })
}

fn extract_paragraph_text(para: &docx_rs::Paragraph) -> String {
    let mut out = String::new();
    for child in &para.children {
        if let docx_rs::ParagraphChild::Run(run) = child {
            extract_run_text(run, &mut out);
        }
    }
    out.trim().to_string()
}

fn extract_run_text(run: &docx_rs::Run, out: &mut String) {
    for child in &run.children {
        match child {
            docx_rs::RunChild::Text(t) => out.push_str(&t.text),
            docx_rs::RunChild::Tab(_) => out.push('\t'),
            docx_rs::RunChild::Break(_) => out.push('\n'),
            _ => {}
        }
    }
}

fn extract_table_text(table: &docx_rs::Table, blocks: &mut Vec<String>) {
    let mut row_lines = Vec::new();
    for row_child in &table.rows {
        let docx_rs::TableChild::TableRow(row) = row_child;
        let mut cells_text = Vec::new();
        for cell_child in &row.cells {
            let docx_rs::TableRowChild::TableCell(cell) = cell_child;
            let mut cell_parts = Vec::new();
            for content in &cell.children {
                match content {
                    docx_rs::TableCellContent::Paragraph(para) => {
                        let text = extract_paragraph_text(para);
                        if !text.is_empty() {
                            cell_parts.push(text);
                        }
                    }
                    docx_rs::TableCellContent::Table(nested) => {
                        extract_table_text(nested, &mut cell_parts);
                    }
                    _ => {}
                }
            }
            cells_text.push(cell_parts.join(" "));
        }
        let line = cells_text.join(" | ");
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            row_lines.push(trimmed.to_string());
        }
    }

    if !row_lines.is_empty() {
        blocks.push(row_lines.join("\n"));
    }
}

fn parse_pdf(path: &Path) -> Result<(String, String), IngestError> {
    let doc = pdf_oxide::PdfDocument::open(path).map_err(|err| IngestError::PdfParse {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;

    let page_count = doc.page_count().map_err(|err| IngestError::PdfParse {
        path: path.to_path_buf(),
        message: err.to_string(),
    })?;

    let mut pages = Vec::with_capacity(page_count);
    for page_idx in 0..page_count {
        let text = doc.extract_text(page_idx).map_err(|err| IngestError::PdfParse {
            path: path.to_path_buf(),
            message: err.to_string(),
        })?;
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            pages.push(trimmed.to_string());
        }
    }

    let extracted_text = pages.join("\n\n");
    let title = file_stem_title(path);
    Ok((title, extracted_text))
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
            | 0x20000..=0x2A6DF
    )
}

pub(crate) fn count_words(text: &str) -> usize {
    let mut count = 0;
    let mut in_non_cjk_word = false;

    for ch in text.chars() {
        if is_cjk(ch) {
            if in_non_cjk_word {
                count += 1;
                in_non_cjk_word = false;
            }
            count += 1;
        } else if ch.is_whitespace() {
            if in_non_cjk_word {
                count += 1;
                in_non_cjk_word = false;
            }
        } else if ch.is_alphanumeric() {
            in_non_cjk_word = true;
        }
    }

    if in_non_cjk_word {
        count += 1;
    }

    count
}
