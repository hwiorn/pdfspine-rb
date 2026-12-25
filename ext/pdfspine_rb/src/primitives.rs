//! Low-level `pdf-api` / `pdf-text` extraction and rendering primitives.
//!
//! Policy decisions (size budgets, reading-order block grouping, table strategy
//! selection, external-header recovery, and DPI selection) are owned by Ruby.

use crate::NativeOpError;
use crate::annotations::{self, AnnotLimits};
use crate::korea1;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

const DEFAULT_MAX_INPUT_BYTES: usize = 128 * 1024 * 1024;
const DEFAULT_MAX_PAGES: usize = 500;
const DEFAULT_MAX_PIXELS: u64 = 16_000_000;
const DEFAULT_MAX_PNG_BYTES: usize = 12 * 1024 * 1024 - 1024;

#[derive(Deserialize)]
struct ExtractTextParams {
    path: String,
    #[serde(default = "default_max_pages")]
    max_pages: usize,
}

#[derive(Deserialize)]
struct ExtractTablesParams {
    path: String,
    #[serde(default)]
    requested_pages: Vec<usize>,
    #[serde(default = "default_max_pages")]
    max_pages: usize,
}

#[derive(Deserialize)]
struct AnalyzeRawParams {
    path: String,
    #[serde(default = "default_max_pages")]
    max_pages: usize,
    #[serde(default)]
    include_style: bool,
    #[serde(default)]
    safety_limits: Option<SafetyLimitsInput>,
}

#[derive(Deserialize)]
struct SafetyLimitsInput {
    #[serde(default)]
    max_stream_bytes: Option<usize>,
    #[serde(default)]
    max_stream_depth: Option<usize>,
    #[serde(default)]
    max_annot_appearances: Option<usize>,
    #[serde(default)]
    reject_widget_annotations: Option<bool>,
}

#[derive(Deserialize)]
struct RenderPageParams {
    path: String,
    page_index: usize,
    #[serde(default = "default_dpi")]
    dpi: f64,
    #[serde(default = "default_max_pixels")]
    max_pixels: u64,
    #[serde(default = "default_max_png_bytes")]
    max_png_bytes: usize,
}

fn default_max_pages() -> usize {
    DEFAULT_MAX_PAGES
}

fn default_dpi() -> f64 {
    144.0
}

fn default_max_pixels() -> u64 {
    DEFAULT_MAX_PIXELS
}

fn default_max_png_bytes() -> usize {
    DEFAULT_MAX_PNG_BYTES
}

#[derive(Serialize)]
struct RawChar {
    c: String,
    bbox: [f64; 4],
    synthetic: bool,
}

#[derive(Serialize)]
struct RawLine {
    bbox: [f64; 4],
    chars: Vec<RawChar>,
}

#[derive(Serialize)]
struct RawTableCandidate {
    bbox: [f64; 4],
    col_bounds: Vec<f64>,
    col_count: usize,
    header: Vec<Option<String>>,
    rows: Vec<Vec<Option<String>>>,
    merged_spans: bool,
}

#[derive(Serialize)]
struct RawTablePage {
    page_index: usize,
    ruled_candidates: Vec<RawTableCandidate>,
    text_candidates: Vec<RawTableCandidate>,
    raw_lines: Vec<RawLine>,
}

#[derive(Serialize)]
struct RawWord {
    bbox: [f64; 4],
    text: String,
    block_no: usize,
    line_no: usize,
    word_no: usize,
}

#[derive(Serialize)]
struct RawTableCell {
    row: usize,
    col: usize,
    bbox: [f64; 4],
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    font_size: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    color_rgb: Option<[f64; 3]>,
}

#[derive(Serialize)]
struct RawAnalyzePage {
    page_index: usize,
    width: f64,
    height: f64,
    words: Vec<RawWord>,
    table_cell_bboxes: Vec<[f64; 4]>,
    table_cells: Vec<RawTableCell>,
    tables: Vec<Vec<Vec<Option<String>>>>,
}

pub(crate) fn read_pdf_file(path: &str) -> Result<Vec<u8>, NativeOpError> {
    let p = Path::new(path);
    let metadata = std::fs::metadata(p)
        .map_err(|err| NativeOpError::new("input_error", format!("PDF cannot be read: {err}")))?;
    if !metadata.is_file() {
        return Err(NativeOpError::new(
            "input_error",
            "PDF input must be a regular file",
        ));
    }
    if metadata.len() > DEFAULT_MAX_INPUT_BYTES as u64 {
        return Err(NativeOpError::new(
            "limit_exceeded",
            "PDF exceeds the 128 MiB document limit",
        ));
    }
    std::fs::read(p)
        .map_err(|err| NativeOpError::new("input_error", format!("PDF read failed: {err}")))
}

/// Opens a document for reading its text.
fn open_for_text(data: Vec<u8>) -> Result<pdf_api::Document, NativeOpError> {
    let document = pdf_api::Document::open_bytes(data)
        .map_err(|err| NativeOpError::new("parse_error", err.to_string()))?;
    korea1::supply_text_maps(&document)?;
    Ok(document)
}

pub(crate) fn extract_text_raw(params: Value) -> Result<Value, NativeOpError> {
    let req: ExtractTextParams = serde_json::from_value(params)
        .map_err(|err| NativeOpError::new("invalid_request", err.to_string()))?;
    let data = read_pdf_file(&req.path)?;
    let document = open_for_text(data)?;
    let page_count = document.page_count();
    if page_count > req.max_pages {
        return Err(NativeOpError::new(
            "limit_exceeded",
            format!(
                "PDF page count {page_count} exceeds limit {}",
                req.max_pages
            ),
        ));
    }

    let mut pages = Vec::with_capacity(page_count);
    let mut unreadable_pages = 0usize;
    for index in 0..page_count {
        match document.load_page(index) {
            Ok(page) => {
                if let pdf_api::TextOutput::Text(page_text) =
                    pdf_api::get_text(&page, "text", None, None)
                {
                    pages.push(page_text);
                } else {
                    pages.push(String::new());
                }
            }
            Err(_) => {
                unreadable_pages += 1;
                pages.push(String::new());
            }
        }
    }

    Ok(json!({
        "page_count": page_count,
        "unreadable_pages": unreadable_pages,
        "pages": pages
    }))
}

pub(crate) fn extract_tables_raw(params: Value) -> Result<Value, NativeOpError> {
    let req: ExtractTablesParams = serde_json::from_value(params)
        .map_err(|err| NativeOpError::new("invalid_request", err.to_string()))?;
    let data = read_pdf_file(&req.path)?;
    let document = open_for_text(data)?;
    let page_count = document.page_count();
    if page_count > req.max_pages {
        return Err(NativeOpError::new(
            "limit_exceeded",
            format!(
                "PDF page count {page_count} exceeds limit {}",
                req.max_pages
            ),
        ));
    }

    let target_pages = if req.requested_pages.is_empty() {
        (0..page_count).collect::<Vec<_>>()
    } else {
        for &p in &req.requested_pages {
            if p >= page_count {
                return Err(NativeOpError::new(
                    "input_error",
                    format!("requested page {p} is out of range (0..{page_count})"),
                ));
            }
        }
        req.requested_pages
    };

    let mut out_pages = Vec::with_capacity(target_pages.len());
    for page_index in target_pages {
        let Ok(page) = document.load_page(page_index) else {
            continue;
        };
        let ruled = pdf_api::page_find_tables(
            &page,
            &pdf_api::TableOptions {
                strategy: pdf_api::Strategy::Lines,
                ..pdf_api::TableOptions::default()
            },
        );
        let aligned = pdf_api::page_find_tables(
            &page,
            &pdf_api::TableOptions {
                strategy: pdf_api::Strategy::Text,
                ..pdf_api::TableOptions::default()
            },
        );

        let ruled_candidates = ruled.tables.iter().map(convert_table_candidate).collect();
        let text_candidates = aligned.tables.iter().map(convert_table_candidate).collect();
        let raw_lines = extract_raw_lines(&page);

        out_pages.push(RawTablePage {
            page_index,
            ruled_candidates,
            text_candidates,
            raw_lines,
        });
    }

    Ok(json!({
        "page_count": page_count,
        "pages": out_pages
    }))
}

fn convert_table_candidate(table: &pdf_api::Table) -> RawTableCandidate {
    let bbox = table.bbox();
    let merged_spans = table
        .spans()
        .iter()
        .any(|span| span.row_span > 1 || span.col_span > 1);
    RawTableCandidate {
        bbox: [bbox.x0, bbox.y0, bbox.x1, bbox.y1],
        col_bounds: table.cols().to_vec(),
        col_count: table.col_count(),
        header: table.header().to_vec(),
        rows: table.extract(),
        merged_spans,
    }
}

fn extract_raw_lines(page: &pdf_api::Page) -> Vec<RawLine> {
    let pdf_api::TextOutput::Dict(dict) = pdf_api::get_text(page, "rawdict", None, None) else {
        return Vec::new();
    };
    let mut lines = Vec::new();
    for block in &dict.blocks {
        let pdf_api::DictBlock::Text(text_block) = block else {
            continue;
        };
        for line in &text_block.lines {
            let mut chars = Vec::new();
            for span in &line.spans {
                for ch in &span.chars {
                    chars.push(RawChar {
                        c: ch.c.clone(),
                        bbox: [ch.bbox.0, ch.bbox.1, ch.bbox.2, ch.bbox.3],
                        synthetic: ch.synthetic,
                    });
                }
            }
            lines.push(RawLine {
                bbox: [line.bbox.0, line.bbox.1, line.bbox.2, line.bbox.3],
                chars,
            });
        }
    }
    lines
}

pub(crate) fn analyze_raw(params: Value) -> Result<Value, NativeOpError> {
    let req: AnalyzeRawParams = serde_json::from_value(params)
        .map_err(|err| NativeOpError::new("invalid_request", err.to_string()))?;
    let data = read_pdf_file(&req.path)?;
    let document = open_for_text(data)?;
    let page_count = document.page_count();
    if page_count == 0 || page_count > req.max_pages {
        return Err(NativeOpError::new(
            "limit_exceeded",
            format!(
                "PDF page count {page_count} must be between 1 and {}",
                req.max_pages
            ),
        ));
    }

    let annot_limits = req
        .safety_limits
        .map(|s| AnnotLimits {
            max_bytes: s
                .max_stream_bytes
                .unwrap_or(AnnotLimits::default().max_bytes),
            max_depth: s
                .max_stream_depth
                .unwrap_or(AnnotLimits::default().max_depth),
            max_appearances: s
                .max_annot_appearances
                .unwrap_or(AnnotLimits::default().max_appearances),
            reject_widgets: s.reject_widget_annotations.unwrap_or(true),
        })
        .unwrap_or_default();

    let all_pages = (0..page_count).collect::<Vec<_>>();
    annotations::prepare(&document, &all_pages, &annot_limits)
        .map_err(|msg| NativeOpError::new("retypeset_failed", msg))?;

    let mut pages = Vec::with_capacity(page_count);
    for page_index in 0..page_count {
        let page = document.load_page(page_index).map_err(|_| {
            NativeOpError::new(
                "parse_error",
                format!("PDF page {} could not be parsed", page_index + 1),
            )
        })?;
        let (width, height) = pdf_text::layout::page_size(page.cropbox(), page.rotation());
        let tp = pdf_api::textpage(&page, 0, None);
        let words = pdf_text::words(&tp)
            .into_iter()
            .map(|word| RawWord {
                bbox: [word.bbox.x0, word.bbox.y0, word.bbox.x1, word.bbox.y1],
                text: word.text,
                block_no: word.block_no,
                line_no: word.line_no,
                word_no: word.word_no,
            })
            .collect();

        let finder = pdf_api::page_find_tables(&page, &pdf_api::TableOptions::default());
        let mut table_cell_bboxes = Vec::new();
        let mut table_cells = Vec::new();
        let mut tables = Vec::new();

        for table in &finder.tables {
            let extracted = table.extract();
            for (ri, row) in table.cells().iter().enumerate() {
                for (ci, maybe_rect) in row.iter().enumerate() {
                    if let Some(rect) = maybe_rect {
                        let bbox = [rect.x0, rect.y0, rect.x1, rect.y1];
                        table_cell_bboxes.push(bbox);
                        let text = extracted
                            .get(ri)
                            .and_then(|r| r.get(ci))
                            .and_then(|c| c.clone())
                            .unwrap_or_default();
                        let (font_size, color_rgb) = if req.include_style {
                            let (sz, col) = sample_style(&tp, *rect);
                            (Some(sz), Some([col.0, col.1, col.2]))
                        } else {
                            (None, None)
                        };
                        table_cells.push(RawTableCell {
                            row: ri,
                            col: ci,
                            bbox,
                            text,
                            font_size,
                            color_rgb,
                        });
                    }
                }
            }
            tables.push(extracted);
        }

        pages.push(RawAnalyzePage {
            page_index,
            width,
            height,
            words,
            table_cell_bboxes,
            table_cells,
            tables,
        });
    }

    Ok(json!({
        "page_count": page_count,
        "pages": pages
    }))
}

pub(crate) fn render_page_png_raw(params: Value) -> Result<Value, NativeOpError> {
    let req: RenderPageParams = serde_json::from_value(params)
        .map_err(|err| NativeOpError::new("invalid_request", err.to_string()))?;
    let data = read_pdf_file(&req.path)?;
    let document = pdf_api::Document::open_bytes(data)
        .map_err(|err| NativeOpError::new("parse_error", err.to_string()))?;
    let page = document.load_page(req.page_index).map_err(|_| {
        NativeOpError::new(
            "parse_error",
            format!("PDF page {} could not be parsed", req.page_index + 1),
        )
    })?;

    let (width, height) = pdf_text::layout::page_size(page.cropbox(), page.rotation());
    let dpi_u32 = req.dpi.round().clamp(18.0, 600.0) as u32;
    let scale = f64::from(dpi_u32) / 72.0;

    let mut pixmap = pdf_api::page_render(
        &page,
        &pdf_api::RenderArgs {
            dpi: Some(dpi_u32),
            clip: Some(pdf_api::IRect::new(
                0,
                0,
                (width * scale).ceil() as i32,
                (height * scale).ceil() as i32,
            )),
            ..pdf_api::RenderArgs::default()
        },
    )
    .map_err(|err| {
        NativeOpError::new(
            "render_error",
            format!(
                "PDF page {} could not be rendered: {err}",
                req.page_index + 1
            ),
        )
    })?;

    if pixmap.width > 16_384 || pixmap.height > 16_384 {
        return Err(NativeOpError::new(
            "limit_exceeded",
            format!(
                "PDF page {} render exceeds pixel limits",
                req.page_index + 1
            ),
        ));
    }
    while u64::from(pixmap.width) * u64::from(pixmap.height) > req.max_pixels {
        pixmap.shrink(1);
    }

    let png = pixmap.to_png_bytes().map_err(|err| {
        NativeOpError::new(
            "render_error",
            format!("PDF page {} PNG encoding failed: {err}", req.page_index + 1),
        )
    })?;
    if png.len() > req.max_png_bytes {
        return Err(NativeOpError::new(
            "limit_exceeded",
            "PDF rendered PNG exceeds maximum byte limit",
        ));
    }

    Ok(json!({
        "page_index": req.page_index,
        "width": pixmap.width,
        "height": pixmap.height,
        "png_base64": STANDARD.encode(png)
    }))
}

pub(crate) fn sample_style(
    textpage: &pdf_api::TextPage,
    rect: pdf_api::Rect,
) -> (f64, (f64, f64, f64)) {
    let span = textpage
        .blocks
        .iter()
        .flat_map(|b| &b.lines)
        .flat_map(|l| &l.spans)
        .find(|s| {
            s.bbox.x0 < rect.x1 && s.bbox.x1 > rect.x0 && s.bbox.y0 < rect.y1 && s.bbox.y1 > rect.y0
        });
    span.map(|s| {
        (
            s.rendered_size.clamp(6.0, 72.0),
            (
                ((s.color >> 16) & 255) as f64 / 255.0,
                ((s.color >> 8) & 255) as f64 / 255.0,
                (s.color & 255) as f64 / 255.0,
            ),
        )
    })
    .unwrap_or((12.0, (0.0, 0.0, 0.0)))
}
