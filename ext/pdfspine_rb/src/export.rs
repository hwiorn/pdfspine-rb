//! Execute Ruby-constructed `RetypesetPlan`s for both `replace` and `appendix`
//! export modes, writing the resulting PDF atomically to disk.

use crate::NativeOpError;
use crate::annotations::{self, AnnotLimits};
use crate::fonts::{self, Typeface};
use crate::primitives;
use crate::stream_rewrite::{self, StreamLimits};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use pdf_api::{Document, Font, Matrix, Point, Rect};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;

const MAX_OUTPUT_PDF_BYTES: usize = 128 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 12 * 1024 * 1024;
const MAX_TOTAL_IMAGE_BYTES: usize = 40 * 1024 * 1024;
const MAX_TOTAL_TEXT_BYTES: usize = 12 * 1024 * 1024;

#[derive(Deserialize)]
struct ExportParams {
    source: String,
    destination: String,
    plan: RetypesetPlan,
}

#[derive(Deserialize)]
struct RetypesetPlan {
    schema_version: String,
    requires_cjk_font: bool,
    safety_limits: PlanSafetyLimits,
    pages: Vec<PagePlan>,
}

#[derive(Deserialize)]
struct PlanSafetyLimits {
    max_stream_bytes: usize,
    max_stream_depth: usize,
    max_stream_forms: usize,
    max_annot_appearances: usize,
    reject_clipping_text_render_modes: bool,
    reject_widget_annotations: bool,
}

#[derive(Deserialize)]
struct PagePlan {
    source_page: usize,
    mode: String,
    #[serde(default)]
    placements: Vec<PlacementSpec>,
    #[serde(default)]
    translated_blocks: Vec<String>,
    #[serde(default)]
    translated_tables: Vec<Vec<Vec<Option<String>>>>,
    #[serde(default)]
    translated_image_png: Option<String>,
}

#[derive(Deserialize)]
struct PlacementSpec {
    fit_bbox: [f64; 4],
    text: String,
    script: String,
    font_size: f64,
    min_font_size: f64,
    font_size_step: f64,
    line_height_factor: f64,
    color_rgb: [f64; 3],
}

struct FittedPlacement {
    rect: Rect,
    lines: Vec<String>,
    size: f64,
    ascent: f64,
    step: f64,
    color: (f64, f64, f64),
    unicode: bool,
}

pub(crate) fn export_retypeset_raw(params: Value) -> Result<Value, NativeOpError> {
    let req: ExportParams = serde_json::from_value(params)
        .map_err(|err| NativeOpError::new("invalid_request", err.to_string()))?;
    if req.plan.schema_version != "omnia.pdf.retypeset.plan.v1" {
        return Err(NativeOpError::new(
            "invalid_request",
            format!(
                "unsupported retypeset plan schema: {}",
                req.plan.schema_version
            ),
        ));
    }
    let source = primitives::read_pdf_file(&req.source)?;
    let output = execute_retypeset(&source, &req.plan)?;
    write_atomic_destination(Path::new(&req.destination), &output)?;
    Ok(json!({
        "destination": req.destination,
        "bytes_written": output.len()
    }))
}

pub(crate) fn export_appendix_raw(params: Value) -> Result<Value, NativeOpError> {
    let req: ExportParams = serde_json::from_value(params)
        .map_err(|err| NativeOpError::new("invalid_request", err.to_string()))?;
    let source = primitives::read_pdf_file(&req.source)?;
    let output = execute_appendix(&source, &req.plan)?;
    write_atomic_destination(Path::new(&req.destination), &output)?;
    Ok(json!({
        "destination": req.destination,
        "bytes_written": output.len()
    }))
}

fn execute_retypeset(source: &[u8], plan: &RetypesetPlan) -> Result<Vec<u8>, NativeOpError> {
    let document = Document::open_bytes(source.to_vec())
        .map_err(|err| NativeOpError::new("parse_error", err.to_string()))?;
    let page_count = document.page_count();
    let selected_pages: Vec<usize> = plan.pages.iter().map(|p| p.source_page).collect();

    let annot_limits = AnnotLimits {
        max_bytes: plan.safety_limits.max_stream_bytes,
        max_depth: plan.safety_limits.max_stream_depth,
        max_appearances: plan.safety_limits.max_annot_appearances,
        reject_widgets: plan.safety_limits.reject_widget_annotations,
    };
    annotations::prepare(&document, &selected_pages, &annot_limits)
        .map_err(|msg| NativeOpError::new("retypeset_failed", msg))?;

    let stream_limits = StreamLimits {
        max_bytes: plan.safety_limits.max_stream_bytes,
        max_depth: plan.safety_limits.max_stream_depth,
        max_forms: plan.safety_limits.max_stream_forms,
        reject_clipping_modes: plan.safety_limits.reject_clipping_text_render_modes,
    };
    let mut stream_budget = stream_rewrite::Budget::default();

    let cached_program = if plan.requires_cjk_font {
        Some(
            fonts::cjk_font_bytes()
                .map_err(|msg| NativeOpError::new("cjk_font_unavailable", msg))?,
        )
    } else {
        None
    };

    let unicode_font = cached_program
        .as_ref()
        .map(|bytes| {
            ttf_parser::Face::parse(bytes, 0)
                .map(Typeface::Program)
                .map_err(|_| {
                    NativeOpError::new("cjk_font_unavailable", "CJK font cannot be parsed")
                })
        })
        .transpose()?;
    let latin_font = Typeface::Core(Font::new("helv"));

    let mut unicode_xref = None;
    let mut latin_xref = None;
    let mut total_text = 0usize;
    let mut total_images = 0usize;

    for page_plan in &plan.pages {
        if page_plan.source_page >= page_count {
            return Err(NativeOpError::new(
                "input_error",
                format!("source_page {} out of range", page_plan.source_page),
            ));
        }
        let page = document
            .load_page(page_plan.source_page)
            .map_err(|err| NativeOpError::new("parse_error", err.to_string()))?;

        if page_plan.mode == "image_overlay" {
            let encoded = page_plan.translated_image_png.as_deref().ok_or_else(|| {
                NativeOpError::new(
                    "input_error",
                    "image_overlay page missing translated_image_png",
                )
            })?;
            let bytes = STANDARD
                .decode(encoded)
                .map_err(|_| NativeOpError::new("input_error", "invalid base64 image data"))?;
            total_images = total_images.saturating_add(bytes.len());
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                || bytes.len() > MAX_IMAGE_BYTES
                || total_images > MAX_TOTAL_IMAGE_BYTES
            {
                return Err(NativeOpError::new(
                    "limit_exceeded",
                    "translated PDF page image is invalid or exceeds image limits",
                ));
            }
            let image_pdf = pdf_api::image_to_pdf(&bytes)
                .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
            let image_doc = Document::open_bytes(image_pdf)
                .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
            document
                .xref_set_key(page.obj_ref().num, "Contents", "null")
                .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
            document
                .xref_set_key(page.obj_ref().num, "Resources", "<<>>")
                .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
            let cb = page.cropbox();
            let mb = page.mediabox();
            let target = Rect::new(cb.x0 - mb.x0, mb.y1 - cb.y1, cb.x1 - mb.x0, mb.y1 - cb.y0);
            if page.rotation() != 0 {
                let image_page = image_doc
                    .load_page(0)
                    .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
                pdf_api::page_set_rotation(&image_page, i64::from(page.rotation()))
                    .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
            }
            pdf_api::page_show_pdf_page(&page, target, &image_doc, 0, 0)
                .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
            continue;
        }

        let device_to_user = pdf_text::layout::page_transform(page.cropbox(), page.rotation())
            .invert()
            .ok_or_else(|| {
                NativeOpError::new("retypeset_failed", "PDF page transform is singular")
            })?;
        let mb = page.mediabox();
        let user_to_insert = Matrix::new(1.0, 0.0, 0.0, -1.0, -mb.x0, mb.y1);
        let to_insert = Matrix::concat(&device_to_user, &user_to_insert);

        let mut fitted_items = Vec::with_capacity(page_plan.placements.len());
        let mut page_needs_unicode = false;
        let mut page_needs_latin = false;

        for spec in &page_plan.placements {
            total_text = total_text.saturating_add(spec.text.len());
            if total_text > MAX_TOTAL_TEXT_BYTES {
                return Err(NativeOpError::new(
                    "limit_exceeded",
                    "translated PDF text exceeds 12 MiB limit",
                ));
            }
            let rect = transform_rect(
                Rect::new(
                    spec.fit_bbox[0],
                    spec.fit_bbox[1],
                    spec.fit_bbox[2],
                    spec.fit_bbox[3],
                ),
                to_insert,
            );
            let unicode = spec.script != "latin" || spec.text.chars().any(|ch| !ch.is_ascii());
            let font = if unicode {
                page_needs_unicode = true;
                unicode_font.as_ref().ok_or_else(|| {
                    NativeOpError::new("cjk_font_unavailable", "CJK font is unavailable")
                })?
            } else {
                page_needs_latin = true;
                &latin_font
            };

            let (lines, size) = fit_text(
                rect,
                &spec.text,
                spec.font_size,
                spec.min_font_size,
                spec.font_size_step,
                spec.line_height_factor,
                font,
            )
            .map_err(|msg| NativeOpError::new("retypeset_failed", msg))?;

            fitted_items.push(FittedPlacement {
                rect,
                lines,
                size,
                ascent: font.ascender(),
                step: (font.ascender() - font.descender()).max(spec.line_height_factor),
                color: (spec.color_rgb[0], spec.color_rgb[1], spec.color_rgb[2]),
                unicode,
            });
        }

        stream_rewrite::remove_page_text(&document, &page, &mut stream_budget, &stream_limits)
            .map_err(|msg| NativeOpError::new("retypeset_failed", msg))?;
        pdf_api::page_wrap_contents(&page)
            .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;

        let unicode_name = unique_font_name(&page, "OmniaTranslation")
            .map_err(|msg| NativeOpError::new("retypeset_failed", msg))?;
        let latin_name = unique_font_name(&page, "OmniaLatin")
            .map_err(|msg| NativeOpError::new("retypeset_failed", msg))?;

        if page_needs_unicode {
            let reference = match unicode_xref {
                Some(r) => r,
                None => {
                    let bytes = cached_program.as_ref().ok_or_else(|| {
                        NativeOpError::new("cjk_font_unavailable", "CJK font is unavailable")
                    })?;
                    let r = pdf_api::page_insert_font(
                        &page,
                        &unicode_name,
                        None,
                        Some(bytes),
                        false,
                        0,
                        0,
                    )
                    .map_err(|err| {
                        NativeOpError::new(
                            "cjk_font_unavailable",
                            format!("CJK font registration failed: {err}"),
                        )
                    })?;
                    unicode_xref = Some(r);
                    r
                }
            };
            attach_font(&document, &page, &unicode_name, reference)
                .map_err(|msg| NativeOpError::new("retypeset_failed", msg))?;
        }

        if page_needs_latin {
            let reference = match latin_xref {
                Some(r) => r,
                None => {
                    let r = document
                        .get_new_xref()
                        .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
                    document
                        .update_object(
                            r,
                            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
                        )
                        .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
                    latin_xref = Some(r);
                    r
                }
            };
            attach_font(&document, &page, &latin_name, reference)
                .map_err(|msg| NativeOpError::new("retypeset_failed", msg))?;
        }

        for item in fitted_items {
            for (line_index, line) in item.lines.iter().enumerate() {
                if line.is_empty() {
                    continue;
                }
                let y = item.rect.y0
                    + item.ascent * item.size
                    + line_index as f64 * item.step * item.size;
                pdf_api::page_insert_text(
                    &page,
                    Point::new(item.rect.x0, y),
                    line,
                    if item.unicode {
                        &unicode_name
                    } else {
                        &latin_name
                    },
                    item.size,
                    item.color,
                    None,
                    0,
                )
                .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
            }
        }
    }

    let bytes = document
        .save_to_bytes(&pdf_api::SaveOptions::default().with_garbage(3))
        .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
    if bytes.len() > MAX_OUTPUT_PDF_BYTES {
        return Err(NativeOpError::new(
            "limit_exceeded",
            "translated PDF output exceeds 128 MiB limit",
        ));
    }
    Ok(bytes)
}

fn execute_appendix(source: &[u8], plan: &RetypesetPlan) -> Result<Vec<u8>, NativeOpError> {
    let source_document = Document::open_bytes(source.to_vec())
        .map_err(|err| NativeOpError::new("parse_error", err.to_string()))?;
    let mut page_labels = source_document
        .get_page_labels()
        .into_iter()
        .map(|(start, style, prefix, first)| {
            (start, (!style.is_empty()).then_some(style), prefix, first)
        })
        .collect::<Vec<_>>();
    let mut total_images = 0usize;

    let cached_cjk = if plan.requires_cjk_font {
        Some(
            fonts::cjk_font_bytes()
                .map_err(|msg| NativeOpError::new("cjk_font_unavailable", msg))?,
        )
    } else {
        None
    };

    for page_plan in &plan.pages {
        if let Some(encoded) = &page_plan.translated_image_png {
            let bytes = STANDARD
                .decode(encoded)
                .map_err(|_| NativeOpError::new("input_error", "invalid base64 image data"))?;
            total_images = total_images.saturating_add(bytes.len());
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                || bytes.len() > MAX_IMAGE_BYTES
                || total_images > MAX_TOTAL_IMAGE_BYTES
            {
                return Err(NativeOpError::new(
                    "limit_exceeded",
                    "translated PDF page image is invalid or exceeds limits",
                ));
            }
            let appendix_start = source_document.page_count();
            let appendix = pdf_api::image_to_pdf(&bytes)
                .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
            let appendix_doc = Document::open_bytes(appendix)
                .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
            source_document
                .insert_pdf(&appendix_doc, None, None, None)
                .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
            append_labels(
                &source_document,
                &mut page_labels,
                appendix_start,
                page_plan.source_page + 1,
            );
            continue;
        }

        let mut markdown = format!("# Page {}\n\n", page_plan.source_page + 1);
        for block in &page_plan.translated_blocks {
            if !block.trim().is_empty() {
                markdown.push_str(&escape_plain_text_markdown(block.trim()));
                markdown.push_str("\n\n");
            }
        }
        for table in &page_plan.translated_tables {
            for row in table {
                let cells = row
                    .iter()
                    .map(|cell| {
                        escape_plain_text_markdown(cell.as_deref().unwrap_or_default())
                            .replace(['\n', '\r'], " ")
                    })
                    .collect::<Vec<_>>();
                if !cells.is_empty() {
                    markdown.push('|');
                    markdown.push_str(&cells.join("|"));
                    markdown.push_str("|\n");
                }
            }
            markdown.push('\n');
        }
        if markdown.len() > MAX_TOTAL_TEXT_BYTES {
            return Err(NativeOpError::new(
                "limit_exceeded",
                "translated PDF appendix exceeds 12 MiB limit",
            ));
        }

        let mut options = pdf_api::MarkdownOptions::default();
        if let Some(font_bytes) = &cached_cjk {
            options.cjk_font = Some(font_bytes.clone());
        }
        let appendix = pdf_api::markdown_to_pdf(&markdown, &options)
            .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
        let appendix_doc = Document::open_bytes(appendix)
            .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
        let appendix_start = source_document.page_count();
        source_document
            .insert_pdf(&appendix_doc, None, None, None)
            .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
        append_labels(
            &source_document,
            &mut page_labels,
            appendix_start,
            page_plan.source_page + 1,
        );
    }

    page_labels.sort_by_key(|(start, _, _, _)| *start);
    source_document
        .set_page_labels(&page_labels)
        .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
    let output = source_document
        .save_to_bytes(&pdf_api::SaveOptions::default())
        .map_err(|err| NativeOpError::new("retypeset_failed", err.to_string()))?;
    if output.len() > MAX_OUTPUT_PDF_BYTES {
        return Err(NativeOpError::new(
            "limit_exceeded",
            "translated PDF output exceeds 128 MiB limit",
        ));
    }
    Ok(output)
}

fn append_labels(
    document: &Document,
    labels: &mut Vec<(usize, Option<String>, String, i64)>,
    start_page: usize,
    source_page: usize,
) {
    for (continuation, physical_page) in (start_page..document.page_count()).enumerate() {
        let suffix = if continuation == 0 {
            String::new()
        } else {
            format!(" (continued {})", continuation + 1)
        };
        labels.push((
            physical_page,
            None,
            format!("Translation of source page {source_page}{suffix}"),
            1,
        ));
    }
}

fn escape_plain_text_markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii_punctuation() {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

fn transform_rect(rect: Rect, matrix: Matrix) -> Rect {
    let points = [
        rect.top_left(),
        rect.top_right(),
        rect.bottom_left(),
        rect.bottom_right(),
    ]
    .map(|p| matrix.transform_point(p));
    Rect::new(
        points.iter().map(|p| p.x).fold(f64::INFINITY, f64::min),
        points.iter().map(|p| p.y).fold(f64::INFINITY, f64::min),
        points.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max),
        points.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max),
    )
}

fn fit_text(
    rect: Rect,
    text: &str,
    source_size: f64,
    min_size: f64,
    step_delta: f64,
    line_height_factor: f64,
    font: &Typeface<'_>,
) -> Result<(Vec<String>, f64), String> {
    if [rect.x0, rect.x1, rect.y0, rect.y1]
        .iter()
        .any(|v| !v.is_finite())
        || rect.x1 <= rect.x0
        || rect.y1 <= rect.y0
    {
        return Err("invalid text region geometry".into());
    }
    let text = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ");
    for ch in text.chars().filter(|c| *c != '\n') {
        if ch.is_control() || !font.has_glyph(ch as u32) {
            return Err(format!("font cannot render Unicode U+{:04X}", ch as u32));
        }
    }
    let step = (font.ascender() - font.descender()).max(line_height_factor);
    let floor = min_size.max(4.0);
    let delta = step_delta.max(0.1);
    let mut size = source_size.clamp(floor, 72.0);
    loop {
        if let Some(lines) = wrap_text(&text, font, size, rect.width()) {
            let occupied = lines
                .iter()
                .rposition(|line| !line.is_empty())
                .map_or(0, |last| last + 1);
            if occupied as f64 * step * size <= rect.height() + 0.001 {
                return Ok((lines, size));
            }
        }
        if size <= floor {
            return Err(format!(
                "translation overflows its region at minimum font size {floor}pt"
            ));
        }
        size = (size - delta).max(floor);
    }
}

fn wrap_text(text: &str, font: &Typeface<'_>, size: f64, width: f64) -> Option<Vec<String>> {
    let mut result = Vec::new();
    for paragraph in text.split('\n') {
        let chars = paragraph.chars().collect::<Vec<_>>();
        let mut start = 0;
        if chars.is_empty() {
            result.push(String::new());
            continue;
        }
        while start < chars.len() {
            let mut end = start;
            let mut used = 0.0;
            let mut space = None;
            while end < chars.len() {
                let next = font.glyph_advance(chars[end] as u32) * size;
                if used + next > width + 0.001 {
                    break;
                }
                used += next;
                if chars[end].is_whitespace() {
                    space = Some(end);
                }
                end += 1;
            }
            if end == start {
                return None;
            }
            let split = if end < chars.len() {
                space.filter(|s| *s > start).unwrap_or(end)
            } else {
                end
            };
            result.push(
                chars[start..split]
                    .iter()
                    .collect::<String>()
                    .trim_end()
                    .to_owned(),
            );
            start = split;
            while start < chars.len() && chars[start].is_whitespace() {
                start += 1;
            }
        }
    }
    Some(result)
}

fn unique_font_name(page: &pdf_api::Page, prefix: &str) -> Result<String, String> {
    let resources = page
        .effective_resources_checked()
        .map_err(|e| format!("PDF font resources are invalid: {e:?}"))?
        .resources;
    let fonts = match resources.get(&pdf_core::Name::new("Font")) {
        Some(pdf_core::Object::Reference(reference)) => page
            .document()
            .resolve(*reference)
            .map_err(|e| e.to_string())?
            .as_dict()
            .cloned()
            .ok_or("PDF Font resources are not a dictionary")?,
        Some(pdf_core::Object::Dictionary(dict)) => dict.clone(),
        None => pdf_core::Dict::new(),
        _ => return Err("PDF Font resources are not a dictionary".into()),
    };
    for i in 0..4096 {
        let name = format!("{prefix}{i}");
        if fonts.get(&pdf_core::Name::new(&name)).is_none() {
            return Ok(name);
        }
    }
    Err("PDF font resource name limit exceeded".into())
}

fn attach_font(
    document: &Document,
    page: &pdf_api::Page,
    name: &str,
    reference: u32,
) -> Result<(), String> {
    use pdf_core::{Dict, Name, ObjRef, Object};
    let mut resources = page
        .effective_resources_checked()
        .map_err(|e| format!("PDF resources are invalid: {e:?}"))?
        .resources;
    let mut fonts = match resources.get(&Name::new("Font")) {
        Some(Object::Reference(reference)) => document
            .store()
            .resolve(*reference)
            .map_err(|e| e.to_string())?
            .as_dict()
            .cloned()
            .ok_or("PDF Font resources are not a dictionary")?,
        Some(Object::Dictionary(dict)) => dict.clone(),
        None => Dict::new(),
        _ => return Err("PDF Font resources are not a dictionary".into()),
    };
    fonts.insert(
        Name::new(name),
        Object::Reference(ObjRef::new(reference, 0)),
    );
    resources.insert(Name::new("Font"), Object::Dictionary(fonts));
    let mut leaf = page.dict().ok_or("PDF page dictionary is unavailable")?;
    leaf.insert(Name::new("Resources"), Object::Dictionary(resources));
    document
        .store()
        .update_object(page.obj_ref(), Object::Dictionary(leaf))
        .map_err(|e| e.to_string())
}

fn write_atomic_destination(destination: &Path, output: &[u8]) -> Result<(), NativeOpError> {
    if destination.exists() {
        return Err(NativeOpError::new(
            "input_error",
            "PDF output already exists",
        ));
    }
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    let staging = tempfile::Builder::new()
        .prefix(".omnia-pdf-native-")
        .tempdir_in(parent)
        .map_err(|err| NativeOpError::new("io_error", err.to_string()))?;
    let temporary = staging.path().join("output.pdf");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|err| NativeOpError::new("io_error", err.to_string()))?;
    file.write_all(output)
        .map_err(|err| NativeOpError::new("io_error", err.to_string()))?;
    file.sync_all()
        .map_err(|err| NativeOpError::new("io_error", err.to_string()))?;
    std::fs::hard_link(&temporary, destination)
        .map_err(|err| NativeOpError::new("io_error", err.to_string()))?;
    let _ = std::fs::remove_file(&temporary);
    Ok(())
}
