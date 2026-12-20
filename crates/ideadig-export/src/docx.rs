use std::io::Cursor;
use std::path::{Path, PathBuf};

use docx_rs::{
    BreakType, Docx, LineSpacing, Paragraph, Run, RunFonts, Shading, Style, StyleType, Table,
    TableCell, TableRow,
};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::{ExportError, ExportMetadata, ExportReference, has_reference_section, write_atomic};

const FONT_CJK_MAC: &str = "PingFang SC";
const FONT_CJK_WIN: &str = "Microsoft YaHei";
const FONT_CJK_LINUX: &str = "Noto Sans CJK SC";
const FONT_MONO: &str = "Menlo";

const COLOR_TEXT: &str = "1F2937";
const COLOR_HEADING: &str = "111827";
const COLOR_MUTED: &str = "595959";
const COLOR_LINK: &str = "1D4ED8";
const COLOR_CODE: &str = "2D3748";
const COLOR_RULE: &str = "CBD5E1";
const SHADING_HEADER: &str = "F0F2F5";

fn default_run_fonts() -> RunFonts {
    RunFonts::new()
        .ascii(FONT_CJK_MAC)
        .hi_ansi(FONT_CJK_WIN)
        .east_asia(FONT_CJK_MAC)
        .cs(FONT_CJK_LINUX)
}

fn mono_run_fonts() -> RunFonts {
    RunFonts::new()
        .ascii(FONT_MONO)
        .hi_ansi(FONT_MONO)
        .east_asia(FONT_CJK_MAC)
        .cs(FONT_CJK_LINUX)
}

fn heading_style_id(level: HeadingLevel) -> &'static str {
    match level {
        HeadingLevel::H1 => "Heading1",
        HeadingLevel::H2 => "Heading2",
        HeadingLevel::H3 => "Heading3",
        HeadingLevel::H4 | HeadingLevel::H5 | HeadingLevel::H6 => "Heading4",
    }
}

fn heading_size(level: HeadingLevel) -> usize {
    match level {
        HeadingLevel::H1 => 36,
        HeadingLevel::H2 => 30,
        HeadingLevel::H3 => 26,
        HeadingLevel::H4 | HeadingLevel::H5 | HeadingLevel::H6 => 24,
    }
}

fn heading_outline_level(level: HeadingLevel) -> usize {
    match level {
        HeadingLevel::H1 => 0,
        HeadingLevel::H2 => 1,
        HeadingLevel::H3 => 2,
        HeadingLevel::H4 | HeadingLevel::H5 | HeadingLevel::H6 => 3,
    }
}

fn heading_paragraph(level: HeadingLevel) -> Paragraph {
    let spacing = match level {
        HeadingLevel::H1 => LineSpacing::new().before(280).after(140),
        HeadingLevel::H2 => LineSpacing::new().before(240).after(120),
        HeadingLevel::H3 => LineSpacing::new().before(200).after(100),
        HeadingLevel::H4 | HeadingLevel::H5 | HeadingLevel::H6 => {
            LineSpacing::new().before(160).after(80)
        }
    };

    Paragraph::new()
        .style(heading_style_id(level))
        .outline_lvl(heading_outline_level(level))
        .line_spacing(spacing)
}

enum ListKind {
    Bullet,
    Ordered(u64),
}

#[derive(Default)]
struct TableState {
    rows: Vec<TableRow>,
    current_row: Vec<TableCell>,
    current_cell_runs: Vec<Run>,
    in_head: bool,
    in_cell: bool,
}

struct DocxBuilder {
    docx: Docx,
    current_paragraph: Option<Paragraph>,
    active_heading: Option<HeadingLevel>,
    blockquote_depth: usize,
    list_stack: Vec<ListKind>,
    pending_item_prefix: Option<String>,
    in_code_block: bool,
    code_buffer: String,
    strong_depth: usize,
    emphasis_depth: usize,
    strike_depth: usize,
    link_depth: usize,
    table: Option<TableState>,
}

impl DocxBuilder {
    fn new() -> Self {
        let docx = Docx::new()
            .add_style(
                Style::new("Normal", StyleType::Paragraph)
                    .name("Normal")
                    .size(22)
                    .fonts(default_run_fonts()),
            )
            .add_style(
                Style::new("Heading1", StyleType::Paragraph)
                    .name("Heading 1")
                    .bold()
                    .size(36)
                    .fonts(default_run_fonts()),
            )
            .add_style(
                Style::new("Heading2", StyleType::Paragraph)
                    .name("Heading 2")
                    .bold()
                    .size(30)
                    .fonts(default_run_fonts()),
            )
            .add_style(
                Style::new("Heading3", StyleType::Paragraph)
                    .name("Heading 3")
                    .bold()
                    .size(26)
                    .fonts(default_run_fonts()),
            )
            .add_style(
                Style::new("Heading4", StyleType::Paragraph)
                    .name("Heading 4")
                    .bold()
                    .size(24)
                    .fonts(default_run_fonts()),
            );

        Self {
            docx,
            current_paragraph: None,
            active_heading: None,
            blockquote_depth: 0,
            list_stack: Vec::new(),
            pending_item_prefix: None,
            in_code_block: false,
            code_buffer: String::new(),
            strong_depth: 0,
            emphasis_depth: 0,
            strike_depth: 0,
            link_depth: 0,
            table: None,
        }
    }

    fn add_paragraph_direct(&mut self, paragraph: Paragraph) {
        self.docx = std::mem::replace(&mut self.docx, Docx::new()).add_paragraph(paragraph);
    }

    fn add_table_direct(&mut self, table: Table) {
        self.docx = std::mem::replace(&mut self.docx, Docx::new()).add_table(table);
    }

    fn append_metadata_header(&mut self, meta: &ExportMetadata) {
        if !meta.title.trim().is_empty() {
            let title_para = Paragraph::new()
                .outline_lvl(0)
                .line_spacing(LineSpacing::new().before(0).after(120))
                .add_run(
                    Run::new()
                        .add_text(meta.title.as_str())
                        .bold()
                        .size(44)
                        .color(COLOR_HEADING)
                        .fonts(default_run_fonts()),
                );
            self.add_paragraph_direct(title_para);
        }

        if let Some(subtitle) = meta
            .subtitle
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let sub_para = Paragraph::new()
                .line_spacing(LineSpacing::new().before(0).after(80))
                .add_run(
                    Run::new()
                        .add_text(subtitle)
                        .size(26)
                        .color(COLOR_MUTED)
                        .fonts(default_run_fonts()),
                );
            self.add_paragraph_direct(sub_para);
        }

        let mut meta_parts = Vec::new();
        if let Some(author) = meta
            .author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            meta_parts.push(author);
        }
        let generated_at = meta.generated_at.trim();
        if !generated_at.is_empty() {
            meta_parts.push(generated_at);
        }

        if !meta_parts.is_empty() {
            let meta_line = meta_parts.join(" · ");
            let meta_para = Paragraph::new()
                .line_spacing(LineSpacing::new().before(0).after(220))
                .add_run(
                    Run::new()
                        .add_text(meta_line)
                        .size(18)
                        .color(COLOR_MUTED)
                        .fonts(default_run_fonts()),
                );
            self.add_paragraph_direct(meta_para);
        }
    }

    fn is_in_table_cell(&self) -> bool {
        self.table.as_ref().is_some_and(|t| t.in_cell)
    }

    fn build_run(&self, text: &str, is_code: bool) -> Run {
        let in_table_cell = self.is_in_table_cell();
        let in_table_head = self.table.as_ref().is_some_and(|t| t.in_head && t.in_cell);

        let size = if let Some(level) = self.active_heading {
            heading_size(level)
        } else if is_code || in_table_cell {
            20
        } else {
            22
        };

        let color = if self.link_depth > 0 {
            COLOR_LINK
        } else if self.active_heading.is_some() {
            COLOR_HEADING
        } else if self.blockquote_depth > 0 {
            COLOR_MUTED
        } else if is_code {
            COLOR_CODE
        } else {
            COLOR_TEXT
        };

        let mut run = Run::new()
            .add_text(text)
            .size(size)
            .color(color)
            .fonts(if is_code {
                mono_run_fonts()
            } else {
                default_run_fonts()
            });

        if self.strong_depth > 0 || self.active_heading.is_some() || in_table_head {
            run = run.bold();
        }
        if self.emphasis_depth > 0 {
            run = run.italic();
        }
        if self.strike_depth > 0 {
            run = run.strike();
        }

        run
    }

    fn open_body_paragraph(&mut self) {
        let mut para = Paragraph::new();

        let left_indent =
            (self.blockquote_depth as i32) * 720 + (self.list_stack.len() as i32) * 360;
        if left_indent > 0 {
            para = para.indent(Some(left_indent), None, None, None);
        }

        let spacing = if !self.list_stack.is_empty() {
            LineSpacing::new().before(40).after(60).line(300)
        } else if self.blockquote_depth > 0 {
            LineSpacing::new().before(80).after(100).line(300)
        } else {
            LineSpacing::new().before(60).after(120).line(320)
        };
        para = para.line_spacing(spacing);

        if let Some(prefix) = self.pending_item_prefix.take() {
            let prefix_color = if self.blockquote_depth > 0 {
                COLOR_MUTED
            } else {
                COLOR_TEXT
            };
            para = para.add_run(
                Run::new()
                    .add_text(prefix)
                    .size(22)
                    .color(prefix_color)
                    .fonts(default_run_fonts()),
            );
        }

        self.current_paragraph = Some(para);
    }

    fn flush_paragraph(&mut self) {
        if let Some(para) = self.current_paragraph.take() {
            self.add_paragraph_direct(para);
        }
    }

    fn push_run(&mut self, run: Run) {
        if let Some(table) = self.table.as_mut()
            && table.in_cell
        {
            table.current_cell_runs.push(run);
            return;
        }

        if self.current_paragraph.is_none() {
            self.open_body_paragraph();
        }
        if let Some(para) = self.current_paragraph.take() {
            self.current_paragraph = Some(para.add_run(run));
        }
    }

    fn flush_code_block(&mut self) {
        let content = std::mem::take(&mut self.code_buffer);
        let trimmed = content.trim_end_matches('\n');
        let mut para = Paragraph::new()
            .indent(Some(480), None, None, None)
            .line_spacing(LineSpacing::new().before(80).after(120).line(280));

        for (idx, line) in trimmed.split('\n').enumerate() {
            if idx > 0 {
                para = para.add_run(Run::new().add_break(BreakType::TextWrapping));
            }
            para = para.add_run(
                Run::new()
                    .add_text(line)
                    .size(18)
                    .color(COLOR_CODE)
                    .fonts(mono_run_fonts()),
            );
        }

        self.add_paragraph_direct(para);
    }

    fn feed_markdown(&mut self, draft_md: &str) {
        let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
        let parser = Parser::new_ext(draft_md, options);

        for event in parser {
            match event {
                Event::Start(tag) => self.handle_start(tag),
                Event::End(tag_end) => self.handle_end(tag_end),
                Event::Text(text) => {
                    if self.in_code_block {
                        self.code_buffer.push_str(&text);
                    } else {
                        let run = self.build_run(&text, false);
                        self.push_run(run);
                    }
                }
                Event::Code(code) => {
                    if self.in_code_block {
                        self.code_buffer.push_str(&code);
                    } else {
                        let run = self.build_run(&code, true);
                        self.push_run(run);
                    }
                }
                Event::SoftBreak => {
                    if self.in_code_block {
                        self.code_buffer.push('\n');
                    } else {
                        let run = self.build_run(" ", false);
                        self.push_run(run);
                    }
                }
                Event::HardBreak => {
                    if self.in_code_block {
                        self.code_buffer.push('\n');
                    } else {
                        self.push_run(Run::new().add_break(BreakType::TextWrapping));
                    }
                }
                Event::Rule => {
                    self.flush_paragraph();
                    let rule_para = Paragraph::new()
                        .line_spacing(LineSpacing::new().before(100).after(100))
                        .add_run(
                            Run::new()
                                .add_text("────────────────────────")
                                .size(18)
                                .color(COLOR_RULE)
                                .fonts(default_run_fonts()),
                        );
                    self.add_paragraph_direct(rule_para);
                }
                Event::TaskListMarker(checked) => {
                    let marker = if checked { "[x] " } else { "[ ] " };
                    let run = self.build_run(marker, false);
                    self.push_run(run);
                }
                Event::FootnoteReference(label) => {
                    let text = format!("[{label}]");
                    let run = self.build_run(&text, false);
                    self.push_run(run);
                }
                Event::Html(_)
                | Event::InlineHtml(_)
                | Event::InlineMath(_)
                | Event::DisplayMath(_) => {}
            }
        }

        self.flush_paragraph();
    }

    fn handle_start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                if !self.is_in_table_cell() {
                    self.flush_paragraph();
                    self.open_body_paragraph();
                }
            }
            Tag::Heading { level, .. } => {
                self.flush_paragraph();
                self.active_heading = Some(level);
                self.current_paragraph = Some(heading_paragraph(level));
            }
            Tag::BlockQuote(_) => {
                self.flush_paragraph();
                self.blockquote_depth += 1;
            }
            Tag::List(start) => {
                self.flush_paragraph();
                self.list_stack.push(match start {
                    Some(n) => ListKind::Ordered(n),
                    None => ListKind::Bullet,
                });
            }
            Tag::Item => {
                self.flush_paragraph();
                self.pending_item_prefix = match self.list_stack.last_mut() {
                    Some(ListKind::Bullet) => Some("• ".to_string()),
                    Some(ListKind::Ordered(n)) => {
                        let prefix = format!("{n}. ");
                        *n += 1;
                        Some(prefix)
                    }
                    None => None,
                };
            }
            Tag::CodeBlock(_) => {
                self.flush_paragraph();
                self.in_code_block = true;
                self.code_buffer.clear();
            }
            Tag::Table(_) => {
                self.flush_paragraph();
                self.table = Some(TableState::default());
            }
            Tag::TableHead => {
                if let Some(table) = self.table.as_mut() {
                    table.in_head = true;
                    table.current_row.clear();
                }
            }
            Tag::TableRow => {
                if let Some(table) = self.table.as_mut() {
                    table.current_row.clear();
                }
            }
            Tag::TableCell => {
                if let Some(table) = self.table.as_mut() {
                    table.in_cell = true;
                    table.current_cell_runs.clear();
                }
            }
            Tag::Strong => self.strong_depth += 1,
            Tag::Emphasis => self.emphasis_depth += 1,
            Tag::Strikethrough => self.strike_depth += 1,
            Tag::Link { .. } => self.link_depth += 1,
            _ => {}
        }
    }

    fn handle_end(&mut self, tag_end: TagEnd) {
        match tag_end {
            TagEnd::Paragraph => {
                if !self.is_in_table_cell() {
                    self.flush_paragraph();
                }
            }
            TagEnd::Heading(_) => {
                self.flush_paragraph();
                self.active_heading = None;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_paragraph();
                self.blockquote_depth = self.blockquote_depth.saturating_sub(1);
            }
            TagEnd::List(_) => {
                self.flush_paragraph();
                self.list_stack.pop();
            }
            TagEnd::Item => {
                self.flush_paragraph();
                self.pending_item_prefix = None;
            }
            TagEnd::CodeBlock => {
                self.in_code_block = false;
                self.flush_code_block();
            }
            TagEnd::TableHead => {
                if let Some(table) = self.table.as_mut() {
                    if !table.current_row.is_empty() {
                        let cells = std::mem::take(&mut table.current_row);
                        table.rows.push(TableRow::new(cells));
                    }
                    table.in_head = false;
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = self.table.as_mut()
                    && !table.current_row.is_empty()
                {
                    let cells = std::mem::take(&mut table.current_row);
                    table.rows.push(TableRow::new(cells));
                }
            }
            TagEnd::TableCell => {
                if let Some(table) = self.table.as_mut() {
                    table.in_cell = false;
                    let mut para =
                        Paragraph::new().line_spacing(LineSpacing::new().before(40).after(40));
                    for run in std::mem::take(&mut table.current_cell_runs) {
                        para = para.add_run(run);
                    }
                    let mut cell = TableCell::new().add_paragraph(para);
                    if table.in_head {
                        cell = cell.shading(Shading::new().fill(SHADING_HEADER));
                    }
                    table.current_row.push(cell);
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take()
                    && !table.rows.is_empty()
                {
                    self.add_table_direct(Table::new(table.rows));
                }
            }
            TagEnd::Strong => self.strong_depth = self.strong_depth.saturating_sub(1),
            TagEnd::Emphasis => self.emphasis_depth = self.emphasis_depth.saturating_sub(1),
            TagEnd::Strikethrough => self.strike_depth = self.strike_depth.saturating_sub(1),
            TagEnd::Link => self.link_depth = self.link_depth.saturating_sub(1),
            _ => {}
        }
    }

    fn append_references(&mut self, references: &[ExportReference]) {
        let heading = heading_paragraph(HeadingLevel::H2).add_run(
            Run::new()
                .add_text("参考来源")
                .bold()
                .size(heading_size(HeadingLevel::H2))
                .color(COLOR_HEADING)
                .fonts(default_run_fonts()),
        );
        self.add_paragraph_direct(heading);

        let header_row = TableRow::new(vec![
            reference_header_cell("编号"),
            reference_header_cell("来源"),
            reference_header_cell("位置 / 链接"),
        ]);

        let mut rows = Vec::with_capacity(references.len() + 1);
        rows.push(header_row);

        for reference in references {
            let idx_text = format!("[{}]", reference.index);
            rows.push(TableRow::new(vec![
                reference_body_cell(&idx_text),
                reference_body_cell(&reference.label),
                reference_body_cell(&reference.locator),
            ]));
        }

        self.add_table_direct(Table::new(rows));
    }

    fn into_docx(self) -> Docx {
        self.docx
    }
}

fn reference_header_cell(text: &str) -> TableCell {
    TableCell::new()
        .shading(Shading::new().fill(SHADING_HEADER))
        .add_paragraph(
            Paragraph::new()
                .line_spacing(LineSpacing::new().before(40).after(40))
                .add_run(
                    Run::new()
                        .add_text(text)
                        .bold()
                        .size(20)
                        .color(COLOR_HEADING)
                        .fonts(default_run_fonts()),
                ),
        )
}

fn reference_body_cell(text: &str) -> TableCell {
    TableCell::new().add_paragraph(
        Paragraph::new()
            .line_spacing(LineSpacing::new().before(40).after(40))
            .add_run(
                Run::new()
                    .add_text(text)
                    .size(18)
                    .color(COLOR_TEXT)
                    .fonts(default_run_fonts()),
            ),
    )
}

/// Exports `draft_md` as a pure-Rust OOXML `.docx` document atomically via temp file + rename.
pub fn export_docx(
    draft_md: &str,
    meta: &ExportMetadata,
    output_path: &Path,
) -> Result<PathBuf, ExportError> {
    let mut builder = DocxBuilder::new();
    builder.append_metadata_header(meta);
    builder.feed_markdown(draft_md);

    if !meta.references.is_empty() && !has_reference_section(draft_md) {
        builder.append_references(&meta.references);
    }

    let mut buffer = Cursor::new(Vec::new());
    builder
        .into_docx()
        .build()
        .pack(&mut buffer)
        .map_err(|err| ExportError::DocxPack(err.to_string()))?;

    write_atomic(output_path, &buffer.into_inner())
}
