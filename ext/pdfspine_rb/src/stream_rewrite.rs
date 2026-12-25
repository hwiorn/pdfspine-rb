//! Remove text painting while retaining original page graphics, parameterized by
//! Ruby-owned safety limits.

use pdf_core::{Dict, DocumentStore, Name, ObjRef, Object, StreamObj};
use pdf_text::tokenizer::{Event, tokenize_audited};
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub(crate) struct StreamLimits {
    pub(crate) max_bytes: usize,
    pub(crate) max_depth: usize,
    pub(crate) max_forms: usize,
    pub(crate) reject_clipping_modes: bool,
}

impl Default for StreamLimits {
    fn default() -> Self {
        Self {
            max_bytes: 40 * 1024 * 1024,
            max_depth: 32,
            max_forms: 4096,
            reject_clipping_modes: true,
        }
    }
}

#[derive(Default)]
pub(crate) struct Budget {
    bytes: usize,
    forms: usize,
}

pub(crate) fn remove_page_text(
    document: &pdf_api::Document,
    page: &pdf_api::Page,
    budget: &mut Budget,
    limits: &StreamLimits,
) -> Result<(), String> {
    let store = document.store();
    let reference = pdf_core::pagetree::page_refs(store)
        .get(page.number())
        .copied()
        .ok_or("missing page reference")?;
    let mut leaf =
        pdf_core::pagetree::page_dict(store, reference).ok_or("missing page dictionary")?;
    let resources = pdf_core::pagetree::resources(store, reference).unwrap_or_default();
    let mut rewrite = Rewrite {
        store,
        budget,
        limits,
        active: HashSet::new(),
    };
    let mut content = Vec::new();
    if let Some(contents) = leaf.get(&Name::new("Contents")) {
        rewrite.contents(contents, &mut content, 0)?;
    }
    let (body, resources) = rewrite.stream(&content, &resources, 0)?;
    let stream = store
        .add_object(Object::Stream(StreamObj::new_encoded(Dict::new(), body)))
        .map_err(|e| e.to_string())?;
    leaf.insert(Name::new("Contents"), Object::Reference(stream));
    leaf.insert(Name::new("Resources"), Object::Dictionary(resources));
    store
        .update_object(reference, Object::Dictionary(leaf))
        .map_err(|e| e.to_string())
}

struct Rewrite<'a> {
    store: &'a DocumentStore,
    budget: &'a mut Budget,
    limits: &'a StreamLimits,
    active: HashSet<ObjRef>,
}

impl Rewrite<'_> {
    fn resolve(&self, object: &Object) -> Result<Object, String> {
        let mut current = object.clone();
        for _ in 0..self.limits.max_depth {
            if let Object::Reference(reference) = current {
                current = self
                    .store
                    .resolve(reference)
                    .map_err(|e| e.to_string())?
                    .as_ref()
                    .clone();
            } else {
                return Ok(current);
            }
        }
        Err("PDF indirect object depth/cycle limit".into())
    }

    fn decoded(&mut self, stream: &StreamObj) -> Result<Vec<u8>, String> {
        if stream.dict.contains_key(&Name::new("F")) {
            return Err("external PDF content streams cannot be rewritten".into());
        }
        let raw = self
            .store
            .stream_raw_bytes(stream)
            .map_err(|e| e.to_string())?;
        let remaining = self.limits.max_bytes.saturating_sub(self.budget.bytes);
        let mut decode_limits = pdf_core::Limits::default();
        decode_limits.max_decompressed_stream = remaining;
        let bytes = if matches!(stream.data, pdf_core::StreamData::Decoded(_)) {
            if raw.len() > remaining {
                return Err("PDF content streams exceed rewrite limit".into());
            }
            raw.to_vec()
        } else {
            pdf_core::filters::decode_stream(&stream.dict, &raw, &decode_limits)
                .and_then(|out| out.into_decoded())
                .map_err(|e| e.to_string())?
        };
        self.budget.bytes = self
            .budget
            .bytes
            .checked_add(bytes.len())
            .ok_or("PDF stream size overflow")?;
        if self.budget.bytes > self.limits.max_bytes {
            return Err("PDF content streams exceed rewrite limit".into());
        }
        Ok(bytes)
    }

    fn contents(&mut self, object: &Object, out: &mut Vec<u8>, depth: usize) -> Result<(), String> {
        if depth > self.limits.max_depth {
            return Err("PDF content array depth/cycle limit".into());
        }
        match self.resolve(object)? {
            Object::Null => Ok(()),
            Object::Stream(stream) => {
                let bytes = self.decoded(&stream)?;
                out.extend_from_slice(&bytes);
                out.push(b'\n');
                Ok(())
            }
            Object::Array(items) => {
                for item in items {
                    self.contents(&item, out, depth + 1)?;
                }
                Ok(())
            }
            _ => Err("invalid PDF Contents object".into()),
        }
    }

    fn stream(
        &mut self,
        content: &[u8],
        inherited: &Dict,
        depth: usize,
    ) -> Result<(Vec<u8>, Dict), String> {
        if depth > self.limits.max_depth {
            return Err("PDF Form nesting exceeds limit".into());
        }
        preflight(content, self.limits.max_depth)?;
        let parsed = tokenize_audited(content);
        if !parsed.issues.is_empty() {
            return Err(format!(
                "malformed PDF content at {}: {:?}",
                parsed.issues[0].offset, parsed.issues[0].kind
            ));
        }
        let mut resources = inherited.clone();
        let mut xobjects = match resources.get(&Name::new("XObject")) {
            Some(value) => self
                .resolve(value)?
                .as_dict()
                .cloned()
                .ok_or("invalid XObject resource dictionary")?,
            None => Dict::new(),
        };
        let mut cloned = HashSet::new();
        let mut out = Vec::new();
        let mut operands = Vec::new();
        for event in parsed.events {
            match event {
                Event::Operand(object) => operands.push(object),
                Event::InlineImage { params, data } => {
                    if !operands.is_empty() {
                        return Err("unexpected operands before inline image".into());
                    }
                    out.extend_from_slice(b"BI\n");
                    let Object::Dictionary(params) = params else {
                        return Err("invalid inline image dictionary".into());
                    };
                    for (key, value) in params {
                        emit_object(&mut out, &Object::Name(key));
                        emit_object(&mut out, &value);
                    }
                    out.extend_from_slice(b"\nID ");
                    out.extend_from_slice(&data);
                    out.extend_from_slice(b"\nEI\n");
                }
                Event::Operator(operator) => {
                    match operator.as_slice() {
                        b"BDC" | b"DP" => {
                            if operands.len() != 2 || operands[0].as_name().is_none() {
                                return Err("invalid PDF marked-content property operands".into());
                            }
                            match &mut operands[1] {
                                Object::Dictionary(properties) => {
                                    properties.remove(&Name::new("ActualText"));
                                }
                                Object::Name(property_name) => {
                                    let value = resources
                                        .get(&Name::new("Properties"))
                                        .ok_or("missing marked-content Properties resources")?;
                                    let mut properties = self
                                        .resolve(value)?
                                        .as_dict()
                                        .cloned()
                                        .ok_or("invalid marked-content Properties resources")?;
                                    let property = properties
                                        .get(property_name)
                                        .ok_or("missing named marked-content property")?;
                                    let mut property =
                                        self.resolve(property)?
                                            .as_dict()
                                            .cloned()
                                            .ok_or("invalid named marked-content property")?;
                                    property.remove(&Name::new("ActualText"));
                                    properties.insert(
                                        property_name.clone(),
                                        Object::Dictionary(property),
                                    );
                                    resources.insert(
                                        Name::new("Properties"),
                                        Object::Dictionary(properties),
                                    );
                                }
                                _ => return Err("invalid PDF marked-content property list".into()),
                            }
                        }
                        b"Tr" => {
                            let mode = operands
                                .first()
                                .and_then(Object::as_i64)
                                .filter(|v| (0..=7).contains(v))
                                .ok_or("invalid PDF text rendering mode")?;
                            if operands.len() != 1 {
                                return Err("invalid PDF Tr operands".into());
                            }
                            if self.limits.reject_clipping_modes && mode >= 4 {
                                return Err(
                                    "PDF clipping text rendering modes 4..7 cannot be replaced safely"
                                        .into(),
                                );
                            }
                        }
                        b"Tj" | b"'" => {
                            if operands.len() != 1 || !matches!(operands[0], Object::String(_)) {
                                return Err("invalid PDF text show operands".into());
                            }
                            if operator == b"'" {
                                out.extend_from_slice(b"T*\n");
                            }
                            operands.clear();
                            continue;
                        }
                        b"TJ" => {
                            if operands.len() != 1
                                || !matches!(
                                    &operands[0],
                                    Object::Array(values) if values.iter().all(|v| matches!(v, Object::String(_) | Object::Integer(_) | Object::Real(_)))
                                )
                            {
                                return Err("invalid PDF TJ operands".into());
                            }
                            operands.clear();
                            continue;
                        }
                        b"\"" => {
                            if operands.len() != 3
                                || operands[0].as_f64().is_none()
                                || operands[1].as_f64().is_none()
                                || !matches!(operands[2], Object::String(_))
                            {
                                return Err("invalid PDF quote operands".into());
                            }
                            emit_object(&mut out, &operands[0]);
                            out.extend_from_slice(b"Tw\n");
                            emit_object(&mut out, &operands[1]);
                            out.extend_from_slice(b"Tc\nT*\n");
                            operands.clear();
                            continue;
                        }
                        b"Do" => {
                            if operands.len() != 1 {
                                return Err("invalid PDF Do operands".into());
                            }
                            let name = operands[0]
                                .as_name()
                                .ok_or("invalid PDF XObject name")?
                                .clone();
                            if !cloned.contains(&name) {
                                let object = xobjects
                                    .get(&name)
                                    .ok_or("missing PDF XObject resource")?
                                    .clone();
                                let resolved = self.resolve(&object)?;
                                let Object::Stream(mut form) = resolved else {
                                    return Err("PDF XObject is not a stream".into());
                                };
                                if form
                                    .dict
                                    .get(&Name::new("Subtype"))
                                    .and_then(Object::as_name)
                                    .is_some_and(|n| n.as_bytes() == b"Form")
                                {
                                    self.budget.forms += 1;
                                    if self.budget.forms > self.limits.max_forms {
                                        return Err("PDF Form count exceeds rewrite limit".into());
                                    }
                                    let reference = if let Object::Reference(r) = object {
                                        Some(r)
                                    } else {
                                        None
                                    };
                                    if let Some(r) = reference
                                        && !self.active.insert(r)
                                    {
                                        return Err("PDF Form reference cycle".into());
                                    }
                                    let own_resources = match form.dict.get(&Name::new("Resources"))
                                    {
                                        Some(r) => self
                                            .resolve(r)?
                                            .as_dict()
                                            .cloned()
                                            .ok_or("invalid Form resources")?,
                                        None => inherited.clone(),
                                    };
                                    let bytes = self.decoded(&form)?;
                                    let (body, own_resources) =
                                        self.stream(&bytes, &own_resources, depth + 1)?;
                                    if let Some(r) = reference {
                                        self.active.remove(&r);
                                    }
                                    for key in [
                                        "Filter",
                                        "DecodeParms",
                                        "Length",
                                        "F",
                                        "FFilter",
                                        "FDecodeParms",
                                    ] {
                                        form.dict.remove(&Name::new(key));
                                    }
                                    form.dict.insert(
                                        Name::new("Resources"),
                                        Object::Dictionary(own_resources),
                                    );
                                    let new_ref = self
                                        .store
                                        .add_object(Object::Stream(StreamObj::new_encoded(
                                            form.dict, body,
                                        )))
                                        .map_err(|e| e.to_string())?;
                                    xobjects.insert(name.clone(), Object::Reference(new_ref));
                                }
                                cloned.insert(name);
                            }
                        }
                        _ => {}
                    }
                    for operand in operands.drain(..) {
                        emit_object(&mut out, &operand);
                    }
                    out.extend_from_slice(&operator);
                    out.push(b'\n');
                }
            }
            if out.len() > self.limits.max_bytes {
                return Err("rewritten PDF content exceeds rewrite limit".into());
            }
        }
        if !operands.is_empty() {
            return Err("dangling PDF content operands".into());
        }
        if resources.contains_key(&Name::new("XObject")) {
            resources.insert(Name::new("XObject"), Object::Dictionary(xobjects));
        }
        Ok((out, resources))
    }
}

fn emit_object(out: &mut Vec<u8>, object: &Object) {
    match object {
        Object::Real(value) => out.extend_from_slice(value.to_string().as_bytes()),
        Object::Array(items) => {
            out.push(b'[');
            for item in items {
                emit_object(out, item);
            }
            out.push(b']');
        }
        Object::Dictionary(values) => {
            out.extend_from_slice(b"<<");
            for (key, value) in values {
                emit_object(out, &Object::Name(key.clone()));
                emit_object(out, value);
            }
            out.extend_from_slice(b">>");
        }
        _ => out.extend_from_slice(&pdf_core::serialize::write_object(object)),
    }
    out.push(b' ');
}

fn preflight(content: &[u8], max_depth: usize) -> Result<(), String> {
    use pdf_core::lexer::{Keyword, Lexer, Token, is_delimiter, is_whitespace};
    let mut lexer = Lexer::new(content);
    let mut depth = 0usize;
    let mut inline = false;
    loop {
        let token = lexer
            .next_token()
            .map_err(|e| format!("malformed PDF content: {e}"))?;
        match token {
            Token::Eof => break,
            Token::ArrayOpen | Token::DictOpen => {
                depth += 1;
                if depth > max_depth {
                    return Err("PDF operand nesting exceeds limit".into());
                }
            }
            Token::ArrayClose | Token::DictClose => {
                depth = depth
                    .checked_sub(1)
                    .ok_or("unbalanced PDF operand delimiters")?;
            }
            Token::Name(bytes) => {
                if std::str::from_utf8(&bytes).is_err() {
                    return Err("non-UTF8 PDF resource name cannot be rewritten losslessly".into());
                }
            }
            Token::Keyword(Keyword::Other(word)) if word == b"BI" => inline = true,
            Token::Keyword(Keyword::Other(word)) if inline && word == b"ID" => {
                let start = lexer.offset();
                let mut end = None;
                for i in start..content.len().saturating_sub(1) {
                    if content[i..].starts_with(b"EI")
                        && (i == start || is_whitespace(content[i - 1]))
                        && (i + 2 == content.len()
                            || is_whitespace(content[i + 2])
                            || is_delimiter(content[i + 2]))
                    {
                        end = Some(i + 2);
                        break;
                    }
                }
                lexer.seek(end.ok_or("unterminated PDF inline image")?);
                inline = false;
            }
            _ => {}
        }
    }
    if depth != 0 || inline {
        return Err("unbalanced PDF content operands".into());
    }
    Ok(())
}
