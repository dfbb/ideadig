use std::collections::HashMap;
use std::fs::{self, File};
use std::path::PathBuf;

use docx_rs::{Docx, Paragraph, Run, Table, TableCell, TableRow};
use ideadig_ingest::{DocFormat, detect_missing_sources, parse_file, scan_directory};
use tempfile::tempdir;

fn personal_corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/personal")
}

fn build_minimal_pdf(text: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"%PDF-1.4\n");

    let mut offsets = Vec::new();

    offsets.push(buf.len());
    buf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    offsets.push(buf.len());
    buf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

    offsets.push(buf.len());
    buf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
    );

    offsets.push(buf.len());
    buf.extend_from_slice(
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    );

    let stream = format!("BT /F1 18 Tf 72 720 Td ({text}) Tj ET\n");
    offsets.push(buf.len());
    buf.extend_from_slice(
        format!(
            "5 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
            stream.len(),
            stream
        )
        .as_bytes(),
    );

    let xref_offset = buf.len();
    buf.extend_from_slice(format!("xref\n0 {}\n", offsets.len() + 1).as_bytes());
    buf.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        buf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }

    buf.extend_from_slice(
        format!(
            "trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n"
        )
        .as_bytes(),
    );
    buf
}

#[test]
fn scans_real_personal_corpus_ignoring_dotfiles() {
    let dir = personal_corpus_dir();
    let report = scan_directory(&dir, &HashMap::new()).expect("scan personal corpus");

    assert!(
        report.errors.is_empty(),
        "expected no scan errors, got: {:?}",
        report.errors
    );
    assert_eq!(report.parsed.len(), 67);
    assert_eq!(report.skipped_unsupported, 0);

    assert!(
        report.parsed.iter().all(|doc| {
            doc.path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.'))
        }),
        "hidden dotfiles such as .DS_Store must be skipped"
    );

    assert!(report.parsed.iter().all(|doc| {
        !doc.title.is_empty()
            && doc.word_count > 0
            && doc.sha256.len() == 64
            && doc.sha256.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    }));

    assert!(
        report.parsed.iter().any(|doc| {
            doc.path
                .file_name()
                .and_then(|n| n.to_str())
                == Some("PPT写作风格指导方针与结构规范.md")
        }),
        "expected PPT写作风格指导方针与结构规范.md to be present"
    );
}

#[test]
fn incremental_scan_skips_unchanged_sha256() {
    let dir = personal_corpus_dir();
    let first = scan_directory(&dir, &HashMap::new()).expect("initial scan");
    assert_eq!(first.parsed.len(), 67);

    let hashes: HashMap<PathBuf, String> = first
        .parsed
        .into_iter()
        .map(|doc| (doc.path, doc.sha256))
        .collect();

    let second = scan_directory(&dir, &hashes).expect("incremental scan");
    assert!(second.parsed.is_empty());
    assert!(second.errors.is_empty());
}

#[test]
fn parses_markdown_frontmatter_and_txt() {
    let dir = tempdir().expect("tempdir");

    let md_frontmatter = dir.path().join("essay.md");
    fs::write(
        &md_frontmatter,
        "---\ntitle: \"深度认知笔记\"\ntags: [ai, strategy]\n---\n# 忽略的标题\n\nAgent 时代正在改变内容生产。\n",
    )
    .expect("write md");

    let parsed_md = parse_file(&md_frontmatter).expect("parse md with frontmatter");
    assert_eq!(parsed_md.format, DocFormat::Markdown);
    assert_eq!(parsed_md.title, "深度认知笔记");
    assert_eq!(
        parsed_md.frontmatter_yaml.as_deref(),
        Some("title: \"深度认知笔记\"\ntags: [ai, strategy]")
    );
    assert!(!parsed_md.extracted_text.contains("tags: [ai, strategy]"));
    assert!(parsed_md.extracted_text.contains("Agent 时代正在改变内容生产。"));
    assert!(parsed_md.word_count > 10);

    let md_heading = dir.path().join("heading_only.md");
    fs::write(&md_heading, "# 一级标题提取\n\n正文内容。\n").expect("write heading md");
    let parsed_heading = parse_file(&md_heading).expect("parse heading md");
    assert_eq!(parsed_heading.title, "一级标题提取");
    assert!(parsed_heading.frontmatter_yaml.is_none());

    let txt_path = dir.path().join("plain_notes.txt");
    fs::write(&txt_path, "Plain text note without heading.\n").expect("write txt");
    let parsed_txt = parse_file(&txt_path).expect("parse txt");
    assert_eq!(parsed_txt.format, DocFormat::Text);
    assert_eq!(parsed_txt.title, "plain_notes");
    assert!(parsed_txt.frontmatter_yaml.is_none());
    assert_eq!(parsed_txt.word_count, 5);
}

#[test]
fn parses_docx_paragraphs_and_tables() {
    let dir = tempdir().expect("tempdir");
    let docx_path = dir.path().join("brief.docx");

    let table = Table::new(vec![
        TableRow::new(vec![
            TableCell::new().add_paragraph(
                Paragraph::new().add_run(Run::new().add_text("维度")),
            ),
            TableCell::new().add_paragraph(
                Paragraph::new().add_run(Run::new().add_text("判断")),
            ),
        ]),
        TableRow::new(vec![
            TableCell::new().add_paragraph(
                Paragraph::new().add_run(Run::new().add_text("推理成本")),
            ),
            TableCell::new().add_paragraph(
                Paragraph::new().add_run(Run::new().add_text("持续指数级下降")),
            ),
        ]),
    ]);

    let file = File::create(&docx_path).expect("create docx file");
    Docx::new()
        .add_paragraph(
            Paragraph::new()
                .style("Heading1")
                .add_run(Run::new().add_text("大模型战略观察")),
        )
        .add_paragraph(
            Paragraph::new().add_run(Run::new().add_text("这是用于验证段落提取的中文正文。")),
        )
        .add_table(table)
        .build()
        .pack(file)
        .expect("pack docx");

    let parsed = parse_file(&docx_path).expect("parse docx");
    assert_eq!(parsed.format, DocFormat::Docx);
    assert_eq!(parsed.title, "大模型战略观察");
    assert!(parsed.frontmatter_yaml.is_none());

    let h_pos = parsed
        .extracted_text
        .find("大模型战略观察")
        .expect("heading in text");
    let p_pos = parsed
        .extracted_text
        .find("这是用于验证段落提取的中文正文。")
        .expect("paragraph in text");
    let t_pos = parsed
        .extracted_text
        .find("持续指数级下降")
        .expect("table cell in text");

    assert!(h_pos < p_pos && p_pos < t_pos, "text must preserve document order");
    assert!(parsed.extracted_text.contains("维度"));
    assert!(parsed.extracted_text.contains("推理成本"));
    assert!(parsed.word_count > 20);
}

#[test]
fn parses_pdf_via_pdf_oxide() {
    let dir = tempdir().expect("tempdir");
    let pdf_path = dir.path().join("sample.pdf");
    fs::write(&pdf_path, build_minimal_pdf("Hello IdeaDig PDF Parser")).expect("write pdf");

    let parsed = parse_file(&pdf_path).expect("parse pdf");
    assert_eq!(parsed.format, DocFormat::Pdf);
    assert_eq!(parsed.title, "sample");
    assert!(
        parsed.extracted_text.contains("Hello IdeaDig PDF Parser"),
        "extracted text was: {:?}",
        parsed.extracted_text
    );
    assert!(parsed.word_count >= 4);
}

#[test]
fn detects_missing_sources_without_panicking() {
    let dir = tempdir().expect("tempdir");
    let existing = dir.path().join("keep.md");
    let removed = dir.path().join("removed.md");

    fs::write(&existing, "# Keep\n").expect("write keep");
    fs::write(&removed, "# Removed\n").expect("write removed");
    fs::remove_file(&removed).expect("remove file");

    let missing = detect_missing_sources(&[existing, removed.clone()]);
    assert_eq!(missing, vec![removed]);
}
