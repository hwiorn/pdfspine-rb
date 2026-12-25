//! Native Ruby bindings for the `pdfspine` PDF engine.
//!
//! Built with `magnus` and `rb_sys`, exposing both direct Ruby APIs and the
//! JSON request/response contract (`omnia.pdf.native.request.v1` /
//! `omnia.pdf.native.response.v1`) for drop-in compatibility.

mod annotations;
mod export;
mod fonts;
mod korea1;
mod primitives;
mod stream_rewrite;

use magnus::{function, prelude::*, Error, Ruby};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::panic::{catch_unwind, AssertUnwindSafe};

const ABI_VERSION: i64 = 1;
const REQUEST_SCHEMA_VERSION: &str = "omnia.pdf.native.request.v1";
const RESPONSE_SCHEMA_VERSION: &str = "omnia.pdf.native.response.v1";

#[derive(Debug)]
pub(crate) struct NativeOpError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl NativeOpError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Deserialize)]
struct RequestEnvelope {
    schema_version: Option<String>,
    operation: String,
    #[serde(flatten)]
    params: Value,
}

#[derive(Serialize)]
struct SuccessEnvelope {
    schema_version: &'static str,
    ok: bool,
    data: Value,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: String,
}

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    schema_version: &'static str,
    ok: bool,
    error: ErrorBody<'a>,
}

fn native_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

fn capabilities_value() -> Value {
    json!({
        "gem": "pdfspine-rb",
        "extension_name": "pdfspine_rb",
        "version": env!("CARGO_PKG_VERSION"),
        "abi_version": ABI_VERSION,
        "native_library_present": true,
        "operations": [
            "capabilities",
            "extract_text",
            "extract_tables_raw",
            "analyze_raw",
            "render_page_png",
            "export_retypeset",
            "export_appendix"
        ]
    })
}

fn serialize_error(code: &str, message: String) -> String {
    let envelope = ErrorEnvelope {
        schema_version: RESPONSE_SCHEMA_VERSION,
        ok: false,
        error: ErrorBody { code, message },
    };
    serde_json::to_string(&envelope).unwrap_or_else(|_| {
        r#"{"schema_version":"omnia.pdf.native.response.v1","ok":false,"error":{"code":"serialization_error","message":"failed to serialize error"}}"#.to_string()
    })
}

fn dispatch_json(request_json: &str) -> Result<Value, NativeOpError> {
    let envelope: RequestEnvelope = serde_json::from_str(request_json)
        .map_err(|err| NativeOpError::new("invalid_request", format!("malformed JSON: {err}")))?;

    if let Some(version) = envelope.schema_version.as_deref() {
        if version != REQUEST_SCHEMA_VERSION {
            return Err(NativeOpError::new(
                "invalid_request",
                format!("unsupported schema_version: {version}"),
            ));
        }
    }

    match envelope.operation.as_str() {
        "capabilities" => Ok(capabilities_value()),
        "extract_text" => primitives::extract_text_raw(envelope.params),
        "extract_tables_raw" => primitives::extract_tables_raw(envelope.params),
        "analyze_raw" => primitives::analyze_raw(envelope.params),
        "render_page_png" => primitives::render_page_png_raw(envelope.params),
        "export_retypeset" => export::export_retypeset_raw(envelope.params),
        "export_appendix" => export::export_appendix_raw(envelope.params),
        other => Err(NativeOpError::new(
            "unsupported_operation",
            format!("unsupported PDF native operation: {other}"),
        )),
    }
}

fn invoke_json(request_json: String) -> String {
    let outcome = catch_unwind(AssertUnwindSafe(|| dispatch_json(&request_json)));
    match outcome {
        Ok(Ok(data)) => {
            let envelope = SuccessEnvelope {
                schema_version: RESPONSE_SCHEMA_VERSION,
                ok: true,
                data,
            };
            serde_json::to_string(&envelope)
                .unwrap_or_else(|err| serialize_error("serialization_error", err.to_string()))
        }
        Ok(Err(err)) => serialize_error(err.code, err.message),
        Err(panic_payload) => {
            let detail = if let Some(s) = panic_payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = panic_payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "native PDF operation panicked".to_string()
            };
            serialize_error("native_panic", detail)
        }
    }
}

#[magnus::init]
fn init(ruby: &Ruby) -> Result<(), Error> {
    let module = ruby.define_module("Pdfspine")?;
    module.const_set("ABI_VERSION", ABI_VERSION)?;
    module.const_set("REQUEST_SCHEMA_VERSION", REQUEST_SCHEMA_VERSION)?;
    module.const_set("RESPONSE_SCHEMA_VERSION", RESPONSE_SCHEMA_VERSION)?;
    module.define_singleton_method("native_version", function!(native_version, 0))?;
    module.define_singleton_method("invoke_json", function!(invoke_json, 1))?;
    Ok(())
}
