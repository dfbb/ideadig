use std::fs::File;
use std::io::Read;

use ideadig_export::{ExportMetadata, ExportReference, export_docx, export_markdown};
use tempfile::tempdir;
use zip::ZipArchive;

fn sample_metadata() -> ExportMetadata {
    ExportMetadata {
        title: "AI 认知工作台研究报告".to_string(),
        subtitle: Some("面向个人知识复利的本地优先架构".to_string()),
        author: Some("IdeaDig Author".to_string()),
        generated_at: "2026-12-19".to_string(),
        references: vec![
            ExportReference {
                index: 1,
                label: "Local-First Software".to_string(),
                locator: "https://www.inkandswitch.com/local-first/".to_string(),
            },
            ExportReference {
                index: 2,
                label: "个人知识库演进笔记".to_string(),
                locator: "wiki/pages/concepts/knowledge-compound.md".to_string(),
            },
        ],
    }
}

#[test]
fn exports_markdown_with_reference_appendix() {
    let dir = tempdir().expect("create tempdir");
    let meta = sample_metadata();

    let draft_without_refs = "# 认知复利\n\n本地优先架构有助于保护知识资产 [1]。\n";
    let out_path = dir.path().join("report.md");

    let written_path =
        export_markdown(draft_without_refs, &meta, &out_path).expect("export markdown");
    assert_eq!(written_path, out_path);

    let content = std::fs::read_to_string(&out_path).expect("read exported markdown");
    assert!(content.contains("# 认知复利"));
    assert!(content.contains("本地优先架构有助于保护知识资产 [1]。"));
    assert!(content.contains("## 参考来源"));
    assert!(content.contains("- [1] Local-First Software — https://www.inkandswitch.com/local-first/"));
    assert!(content.contains("- [2] 个人知识库演进笔记 — wiki/pages/concepts/knowledge-compound.md"));

    // Draft that already contains `## 参考来源` must not duplicate the appendix.
    let draft_with_refs =
        "# 认知复利\n\n正文段落 [1]。\n\n## 参考来源\n\n- [1] 已有出处\n";
    let dedup_path = dir.path().join("report-with-refs.md");
    export_markdown(draft_with_refs, &meta, &dedup_path).expect("export markdown with existing refs");
    let dedup_content = std::fs::read_to_string(&dedup_path).expect("read dedup markdown");
    assert_eq!(dedup_content.matches("## 参考来源").count(), 1);
    assert!(dedup_content.contains("- [1] 已有出处"));
    assert!(!dedup_content.contains("Local-First Software"));
}

#[test]
fn exports_valid_ooxml_docx_with_cjk_tables_and_quotes() {
    let dir = tempdir().expect("create tempdir");
    let meta = sample_metadata();

    let draft_md = r#"# 一级标题：系统架构

这是包含中文与 English **加粗**、*斜体*、~~删除线~~和 `inline_code` 的正文段落 [1]。

## 二级标题：核心对比

> 这是一段带有缩进与灰阶样式的引用块，用于记录外部观点与方法论洞察。

### 三级标题：方案清单

- 无外部依赖的纯 Rust 导出
- 支持中英字体回退栈

1. 第一步：汇编证据
2. 第二步：输出 DOCX

| 维度 | 方案对比 |
| --- | --- |
| 导出引擎 | docx-rs 纯 Rust |
| 字体支持 | PingFang SC 与中英混排 |
"#;

    let out_path = dir.path().join("nested").join("report.docx");
    let written_path = export_docx(draft_md, &meta, &out_path).expect("export docx");
    assert_eq!(written_path, out_path);
    assert!(out_path.exists());

    let file = File::open(&out_path).expect("open generated docx");
    let mut archive = ZipArchive::new(file).expect("open docx as zip archive");

    let mut document_xml = String::new();
    archive
        .by_name("word/document.xml")
        .expect("word/document.xml present in docx")
        .read_to_string(&mut document_xml)
        .expect("read word/document.xml as UTF-8");

    // Verify valid OOXML document root and metadata header.
    assert!(document_xml.contains("<w:document"));
    assert!(document_xml.contains("</w:document>"));
    assert!(document_xml.contains("AI 认知工作台研究报告"));
    assert!(document_xml.contains("面向个人知识复利的本地优先架构"));
    assert!(document_xml.contains("IdeaDig Author"));
    assert!(document_xml.contains("2026-12-19"));

    // Verify headings, outline levels, and heading styles.
    assert!(document_xml.contains("一级标题：系统架构"));
    assert!(document_xml.contains("二级标题：核心对比"));
    assert!(document_xml.contains("三级标题：方案清单"));
    assert!(document_xml.contains("Heading1"));
    assert!(document_xml.contains("Heading2"));
    assert!(document_xml.contains("Heading3"));
    assert!(document_xml.contains("<w:outlineLvl"));

    // Verify CJK body text, font fallback stack, blockquote, and lists.
    assert!(document_xml.contains("PingFang SC"));
    assert!(document_xml.contains("Microsoft YaHei"));
    assert!(document_xml.contains("Noto Sans CJK SC"));
    assert!(document_xml.contains("这是一段带有缩进与灰阶样式的引用块"));
    assert!(document_xml.contains("w:ind"));
    assert!(document_xml.contains("595959"));
    assert!(document_xml.contains("无外部依赖的纯 Rust 导出"));
    assert!(document_xml.contains("第一步：汇编证据"));

    // Verify Markdown table -> OOXML <w:tbl> and cells.
    assert!(document_xml.contains("<w:tbl"));
    assert!(document_xml.contains("方案对比"));
    assert!(document_xml.contains("docx-rs 纯 Rust"));
    assert!(document_xml.contains("PingFang SC 与中英混排"));

    // Verify appended 参考来源 section and references.
    assert!(document_xml.contains("参考来源"));
    assert!(document_xml.contains("Local-First Software"));
    assert!(document_xml.contains("https://www.inkandswitch.com/local-first/"));
    assert!(document_xml.contains("个人知识库演进笔记"));
}
