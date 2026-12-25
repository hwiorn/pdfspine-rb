//! Move selected FreeText appearance Forms into ordinary page content while
//! rejecting unsupported Widget or text-bearing annotations.

use pdf_api::Document;
use pdf_core::{Dict, DocumentStore, Name, ObjRef, Object, StreamObj};
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub(crate) struct AnnotLimits {
    pub(crate) max_bytes: usize,
    pub(crate) max_depth: usize,
    pub(crate) max_appearances: usize,
    pub(crate) reject_widgets: bool,
}

impl Default for AnnotLimits {
    fn default() -> Self {
        Self {
            max_bytes: 40 * 1024 * 1024,
            max_depth: 32,
            max_appearances: 4096,
            reject_widgets: true,
        }
    }
}

pub(crate) fn prepare(
    document: &Document,
    selected_pages: &[usize],
    limits: &AnnotLimits,
) -> Result<(), String> {
    let store = document.store();
    let pages = pdf_core::pagetree::page_refs(store);
    let mut unique = HashSet::new();
    let mut staged = Vec::new();
    let mut budget = AppearanceBudget {
        bytes: 0,
        forms: 0,
        limits: *limits,
    };

    for &index in selected_pages {
        if index >= pages.len() || !unique.insert(index) {
            return Err("annotation page references are invalid or duplicated".into());
        }
        let reference = pages[index];
        let mut leaf = pdf_core::pagetree::page_dict(store, reference).ok_or("missing PDF page")?;
        let Some(entries) = leaf.get(&Name::new("Annots")) else {
            continue;
        };
        let Object::Array(entries) = resolve(store, entries, limits.max_depth)? else {
            return Err(format!("PDF page {} has malformed annotations", index + 1));
        };
        let mut retained = Vec::new();
        let mut draws = Vec::new();
        let mut resources = pdf_core::pagetree::resources(store, reference).unwrap_or_default();
        let mut objects =
            dictionary_key(store, &resources, "XObject", limits.max_depth)?.unwrap_or_default();

        for entry in entries {
            let Object::Dictionary(annotation) = resolve(store, &entry, limits.max_depth)? else {
                return Err(format!("PDF page {} has malformed annotation", index + 1));
            };
            let subtype = annotation
                .get(&Name::new("Subtype"))
                .and_then(Object::as_name)
                .ok_or("annotation has no subtype")?;
            if limits.reject_widgets && subtype.as_bytes() == b"Widget" {
                return Err(format!(
                    "PDF page {} has unsupported Widget annotation; no translated output is published",
                    index + 1
                ));
            }
            if subtype.as_bytes() != b"FreeText" {
                if let Some(appearance) = normal_appearance(store, &annotation, limits.max_depth)?
                    && budget.text_bearing(store, &appearance, 0, &mut HashSet::new())?
                {
                    return Err(format!(
                        "PDF page {} has a text-bearing annotation other than FreeText",
                        index + 1
                    ));
                }
                retained.push(entry);
                continue;
            }
            if annotation.contains_key(&Name::new("BM")) {
                return Err(format!(
                    "PDF page {} FreeText annotation blend mode is unsupported",
                    index + 1
                ));
            }
            if let Some(opacity) = annotation.get(&Name::new("CA"))
                && resolve(store, opacity, limits.max_depth)?.as_f64() != Some(1.0)
            {
                return Err(format!(
                    "PDF page {} FreeText annotation opacity is unsupported",
                    index + 1
                ));
            }
            let flags = annotation
                .get(&Name::new("F"))
                .and_then(Object::as_i64)
                .unwrap_or(0);
            if flags & (1 | 2 | 8 | 16 | 32 | 256) != 0 || annotation.contains_key(&Name::new("OC"))
            {
                return Err(format!(
                    "PDF page {} FreeText visibility or rotation flags are unsupported",
                    index + 1
                ));
            }
            let appearance =
                normal_appearance(store, &annotation, limits.max_depth)?.ok_or_else(|| {
                    format!(
                        "PDF page {} FreeText has no usable normal appearance",
                        index + 1
                    )
                })?;
            let Object::Stream(stream) = resolve(store, &appearance, limits.max_depth)? else {
                return Err("FreeText normal appearance is not a stream".into());
            };
            if !stream
                .dict
                .get(&Name::new("Subtype"))
                .and_then(Object::as_name)
                .is_some_and(|st| st.as_bytes() == b"Form")
            {
                return Err(format!(
                    "PDF page {} FreeText normal appearance must be a Form XObject",
                    index + 1
                ));
            }
            budget.text_bearing(store, &appearance, 0, &mut HashSet::new())?;
            let rect = numbers::<4>(store, &annotation, "Rect", limits.max_depth)?
                .ok_or("FreeText has no rectangle")?;
            let bbox = numbers::<4>(store, &stream.dict, "BBox", limits.max_depth)?
                .ok_or("FreeText appearance has no BBox")?;
            let matrix = numbers::<6>(store, &stream.dict, "Matrix", limits.max_depth)?
                .unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
            if matrix[0] * matrix[3] - matrix[1] * matrix[2] == 0.0 {
                return Err("FreeText appearance has singular Matrix".into());
            }
            let mut bounds = [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ];
            for (x, y) in [
                (bbox[0], bbox[1]),
                (bbox[0], bbox[3]),
                (bbox[2], bbox[1]),
                (bbox[2], bbox[3]),
            ] {
                let px = matrix[0] * x + matrix[2] * y + matrix[4];
                let py = matrix[1] * x + matrix[3] * y + matrix[5];
                bounds[0] = bounds[0].min(px);
                bounds[1] = bounds[1].min(py);
                bounds[2] = bounds[2].max(px);
                bounds[3] = bounds[3].max(py);
            }
            let target = [
                rect[0].min(rect[2]),
                rect[1].min(rect[3]),
                rect[0].max(rect[2]),
                rect[1].max(rect[3]),
            ];
            if bounds[2] - bounds[0] <= 1e-8
                || bounds[3] - bounds[1] <= 1e-8
                || target[2] - target[0] <= 1e-8
                || target[3] - target[1] <= 1e-8
            {
                return Err("FreeText appearance or rectangle has degenerate geometry".into());
            }
            let sx = (target[2] - target[0]) / (bounds[2] - bounds[0]);
            let sy = (target[3] - target[1]) / (bounds[3] - bounds[1]);
            let transform = [
                sx,
                0.0,
                0.0,
                sy,
                target[0] - sx * bounds[0],
                target[1] - sy * bounds[1],
            ];
            if transform.iter().any(|v| !v.is_finite()) {
                return Err("FreeText placement is not finite".into());
            }
            let appearance_ref = match appearance {
                Object::Reference(reference) => reference,
                _ => store
                    .add_object(Object::Stream(stream))
                    .map_err(|e| e.to_string())?,
            };
            let mut suffix = objects.len();
            let name = loop {
                let candidate = Name::new(format!("OmniaFreeText{suffix}"));
                if !objects.contains_key(&candidate) {
                    break candidate;
                }
                suffix += 1;
            };
            let name_text = String::from_utf8_lossy(name.as_bytes()).to_string();
            objects.insert(name, Object::Reference(appearance_ref));
            draws.push(format!(
                "q\n{} 0 0 {} {} {} cm\n/{} Do\nQ\n",
                transform[0], transform[3], transform[4], transform[5], name_text
            ));
        }

        if draws.is_empty() {
            continue;
        }
        let original = match leaf.get(&Name::new("Contents")) {
            None | Some(Object::Null) => Vec::new(),
            Some(value) => match resolve(store, value, limits.max_depth)? {
                Object::Array(entries) => entries,
                Object::Stream(_) => vec![value.clone()],
                _ => return Err("PDF page Contents is not stream or array".into()),
            },
        };
        let mut contents = Vec::new();
        if !original.is_empty() {
            contents.push(stream_object(store, b"q\n".to_vec())?);
            contents.extend(original);
            contents.push(stream_object(store, b"\nQ\n".to_vec())?);
        }
        contents.push(stream_object(store, draws.join("").into_bytes())?);
        leaf.insert(Name::new("Contents"), Object::Array(contents));
        resources.insert(Name::new("XObject"), Object::Dictionary(objects));
        leaf.insert(Name::new("Resources"), Object::Dictionary(resources));
        if retained.is_empty() {
            leaf.remove(&Name::new("Annots"));
        } else {
            leaf.insert(Name::new("Annots"), Object::Array(retained));
        }
        staged.push((reference, leaf));
    }

    for (reference, leaf) in staged {
        store
            .update_object(reference, Object::Dictionary(leaf))
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn stream_object(store: &DocumentStore, bytes: Vec<u8>) -> Result<Object, String> {
    store
        .add_object(Object::Stream(StreamObj::new_encoded(Dict::new(), bytes)))
        .map(Object::Reference)
        .map_err(|e| e.to_string())
}

fn resolve(store: &DocumentStore, value: &Object, max_depth: usize) -> Result<Object, String> {
    let mut value = value.clone();
    for _ in 0..max_depth {
        match value {
            Object::Reference(reference) => {
                value = store
                    .resolve(reference)
                    .map_err(|e| e.to_string())?
                    .as_ref()
                    .clone();
            }
            _ => return Ok(value),
        }
    }
    Err("PDF annotation indirect object cycle/depth limit".into())
}

fn dictionary_key(
    store: &DocumentStore,
    dict: &Dict,
    key: &str,
    max_depth: usize,
) -> Result<Option<Dict>, String> {
    match dict.get(&Name::new(key)) {
        None => Ok(None),
        Some(value) => match resolve(store, value, max_depth)? {
            Object::Dictionary(d) => Ok(Some(d)),
            _ => Err(format!("PDF annotation {key} is not a dictionary")),
        },
    }
}

fn numbers<const N: usize>(
    store: &DocumentStore,
    dict: &Dict,
    key: &str,
    max_depth: usize,
) -> Result<Option<[f64; N]>, String> {
    let Some(value) = dict.get(&Name::new(key)) else {
        return Ok(None);
    };
    let Object::Array(array) = resolve(store, value, max_depth)? else {
        return Err(format!("PDF annotation {key} is not an array"));
    };
    if array.len() != N {
        return Err(format!("PDF annotation {key} has invalid size"));
    }
    let mut out = [0.0; N];
    for (slot, item) in out.iter_mut().zip(&array) {
        *slot = resolve(store, item, max_depth)?
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("PDF annotation {key} is not finite numeric geometry"))?;
    }
    Ok(Some(out))
}

fn normal_appearance(
    store: &DocumentStore,
    annotation: &Dict,
    max_depth: usize,
) -> Result<Option<Object>, String> {
    let Some(ap) = dictionary_key(store, annotation, "AP", max_depth)? else {
        return Ok(None);
    };
    let Some(normal) = ap.get(&Name::new("N")) else {
        return Err("PDF annotation has no normal appearance".into());
    };
    if !matches!(resolve(store, normal, max_depth)?, Object::Stream(_)) {
        return Err("PDF annotation state-dependent appearance is unsupported".into());
    }
    Ok(Some(normal.clone()))
}

struct AppearanceBudget {
    bytes: usize,
    forms: usize,
    limits: AnnotLimits,
}

impl AppearanceBudget {
    fn text_bearing(
        &mut self,
        store: &DocumentStore,
        object: &Object,
        depth: usize,
        active: &mut HashSet<ObjRef>,
    ) -> Result<bool, String> {
        if depth >= self.limits.max_depth {
            return Err("PDF annotation appearance nesting limit".into());
        }
        let reference = object.as_reference();
        if reference.is_some_and(|r| !active.insert(r)) {
            return Err("PDF annotation appearance cycle".into());
        }
        self.forms += 1;
        if self.forms > self.limits.max_appearances {
            return Err("PDF annotations exceed appearance limit".into());
        }
        let Object::Stream(stream) = resolve(store, object, self.limits.max_depth)? else {
            return Err("PDF annotation appearance is not a stream".into());
        };
        if stream.dict.contains_key(&Name::new("F")) || stream.dict.contains_key(&Name::new("OC")) {
            return Err("PDF annotation external/optional appearance is unsupported".into());
        }
        let raw = store.stream_raw_bytes(&stream).map_err(|e| e.to_string())?;
        let remaining = self.limits.max_bytes.saturating_sub(self.bytes);
        let bytes = if matches!(stream.data, pdf_core::StreamData::Decoded(_)) {
            if raw.len() > remaining {
                return Err("PDF annotation appearances exceed byte limit".into());
            }
            raw.to_vec()
        } else {
            let mut decode_limits = pdf_core::Limits::default();
            decode_limits.max_decompressed_stream = remaining;
            pdf_core::filters::decode_stream(&stream.dict, &raw, &decode_limits)
                .and_then(|value| value.into_decoded())
                .map_err(|e| e.to_string())?
        };
        self.bytes = self
            .bytes
            .checked_add(bytes.len())
            .filter(|v| *v <= self.limits.max_bytes)
            .ok_or("PDF annotation appearances exceed byte limit")?;
        let parsed = pdf_text::tokenizer::tokenize_audited(&bytes);
        if !parsed.issues.is_empty() {
            return Err("PDF annotation appearance has malformed content".into());
        }
        let mut text = parsed.events.iter().any(|event| {
            matches!(
                event,
                pdf_text::tokenizer::Event::Operator(op)
                    if matches!(op.as_slice(), b"Tj" | b"TJ" | b"'" | b"\"")
            )
        });
        if let Some(resources) =
            dictionary_key(store, &stream.dict, "Resources", self.limits.max_depth)?
            && let Some(forms) =
                dictionary_key(store, &resources, "XObject", self.limits.max_depth)?
        {
            for (_, form) in forms.iter() {
                let resolved = resolve(store, form, self.limits.max_depth)?;
                if let Object::Stream(sub) = &resolved
                    && sub
                        .dict
                        .get(&Name::new("Subtype"))
                        .and_then(Object::as_name)
                        .is_some_and(|name| name.as_bytes() == b"Form")
                {
                    text |= self.text_bearing(store, form, depth + 1, active)?;
                }
            }
        }
        if let Some(reference) = reference {
            active.remove(&reference);
        }
        Ok(text)
    }
}
