//! Korean CID fonts that carry no `/ToUnicode`.
//!
//! pdfspine gives no Unicode value for `Identity-H/V`, `KSC-EUC`, `KSCms-UHC` or `UniKS-UTF16`
//! codes without one, so their text comes out as U+FFFD. Adobe publishes both halves of the
//! mapping (encoding CMap: code to CID, `Adobe-Korea1-UCS2`: CID to Unicode). This module
//! attaches them to the in-memory document before text is read. Nothing is written back.
//! `UniKS-UCS2` is bundled by pdfspine itself and needs nothing here.

use std::collections::HashMap;
use std::fmt::Write as _;

use pdf_api::Document;
use pdf_core::{Dict, DocumentStore, Name, Object};
use pdf_fonts::CMap;

use crate::NativeOpError;

macro_rules! adobe {
    ($file:literal) => {
        include_bytes!(concat!("../data/adobe-korea1/", $file)).as_slice()
    };
}

const UCS2: &[u8] = adobe!("Adobe-Korea1-UCS2");

/// A predefined encoding: its name and the CMap files that define it, the parent first.
type Encoding = (&'static str, &'static [&'static [u8]]);

const ENCODINGS: &[Encoding] = &[
    ("KSC-EUC-H", &[adobe!("KSC-EUC-H")]),
    ("KSC-EUC-V", &[adobe!("KSC-EUC-H"), adobe!("KSC-EUC-V")]),
    ("KSCms-UHC-H", &[adobe!("KSCms-UHC-H")]),
    (
        "KSCms-UHC-V",
        &[adobe!("KSCms-UHC-H"), adobe!("KSCms-UHC-V")],
    ),
    ("KSCms-UHC-HW-H", &[adobe!("KSCms-UHC-HW-H")]),
    (
        "KSCms-UHC-HW-V",
        &[adobe!("KSCms-UHC-HW-H"), adobe!("KSCms-UHC-HW-V")],
    ),
    ("UniKS-UTF16-H", &[adobe!("UniKS-UTF16-H")]),
    (
        "UniKS-UTF16-V",
        &[adobe!("UniKS-UTF16-H"), adobe!("UniKS-UTF16-V")],
    ),
];

/// How a font without `/ToUnicode` can be read.
#[derive(Clone, Copy)]
enum Source {
    /// `Identity-H/V` over Adobe-Korea1: the character code is the CID.
    Cid,
    Predefined(&'static Encoding),
}

/// The stream objects added to a document for one kind of font.
#[derive(Clone, Copy)]
struct Maps {
    to_unicode: u32,
    encoding: Option<u32>,
}

pub(crate) fn supply_text_maps(document: &Document) -> Result<(), NativeOpError> {
    let store = document.store();
    let mut added: HashMap<&'static str, Maps> = HashMap::new();
    for number in 1..store.xref_length() {
        // An object that does not parse cannot be used as a font by the engine either.
        let Ok(object) = store.get_object(number, 0) else {
            continue;
        };
        let Some(source) = object.as_dict().and_then(|font| source_of(store, font)) else {
            continue;
        };
        let key = match source {
            Source::Cid => "Identity",
            Source::Predefined((name, _)) => name,
        };
        let maps = match added.get(key) {
            Some(maps) => *maps,
            None => {
                let maps = add_maps(document, source)?;
                added.insert(key, maps);
                maps
            }
        };
        set_reference(document, number, "ToUnicode", maps.to_unicode)?;
        if let Some(encoding) = maps.encoding {
            set_reference(document, number, "Encoding", encoding)?;
        }
    }
    Ok(())
}

fn source_of(store: &DocumentStore, font: &Dict) -> Option<Source> {
    if name_of(store, font, "Subtype")? != "Type0" || font.get(&Name::new("ToUnicode")).is_some() {
        return None;
    }
    let encoding = name_of(store, font, "Encoding")?;
    if matches!(encoding.as_str(), "Identity-H" | "Identity-V") {
        return is_korea1(store, font).then_some(Source::Cid);
    }
    ENCODINGS
        .iter()
        .find(|(name, _)| *name == encoding)
        .map(Source::Predefined)
}

fn value_of(store: &DocumentStore, dict: &Dict, key: &str) -> Option<std::sync::Arc<Object>> {
    store.resolve_dict_key(dict, &Name::new(key)).ok().flatten()
}

fn name_of(store: &DocumentStore, dict: &Dict, key: &str) -> Option<String> {
    Some(value_of(store, dict, key)?.as_name()?.as_str()?.to_owned())
}

fn is_korea1(store: &DocumentStore, font: &Dict) -> bool {
    let Some(descendants) = value_of(store, font, "DescendantFonts") else {
        return false;
    };
    let Some(first) = descendants.as_array().and_then(<[Object]>::first) else {
        return false;
    };
    let resolved = first.as_reference().and_then(|r| store.resolve(r).ok());
    let Some(descendant) = resolved.as_deref().unwrap_or(first).as_dict() else {
        return false;
    };
    let Some(info) = value_of(store, descendant, "CIDSystemInfo") else {
        return false;
    };
    let Some(info) = info.as_dict() else {
        return false;
    };
    let is = |key: &str, expected: &[u8]| {
        value_of(store, info, key)
            .is_some_and(|value| value.as_string().map(|s| s.as_bytes()) == Some(expected))
    };
    is("Registry", b"Adobe") && is("Ordering", b"Korea1")
}

fn add_maps(document: &Document, source: Source) -> Result<Maps, NativeOpError> {
    let Source::Predefined((name, files)) = source else {
        // `Adobe-Korea1-UCS2` is already a ToUnicode CMap keyed by CID.
        return Ok(Maps {
            to_unicode: add_stream(document, UCS2.to_vec())?,
            encoding: None,
        });
    };
    // The engine resolves no `usecmap` parent but Identity, so a vertical CMap is embedded
    // after its parent; its later ranges win.
    let program = files.join(&b'\n');
    let to_unicode = add_stream(document, compose(&parse(&program), &parse(UCS2)))?;
    let encoding = add_stream(document, program)?;
    if name.ends_with("-V") {
        document
            .xref_set_key(encoding, "WMode", "1")
            .map_err(failed)?;
    }
    Ok(Maps {
        to_unicode,
        encoding: Some(encoding),
    })
}

fn parse(program: &[u8]) -> CMap {
    CMap::parse(program, &mut |_| None)
}

/// A ToUnicode CMap for the codes of `encoding`: code to CID to Unicode.
fn compose(encoding: &CMap, ucs2: &CMap) -> Vec<u8> {
    let mut entries = String::new();
    let mut count = 0usize;
    // Four-byte codes are UTF-16 surrogate pairs; Adobe-Korea1 maps nothing outside the BMP.
    for range in encoding.codespace().iter().filter(|r| r.n_bytes <= 2) {
        let digits = usize::from(range.n_bytes) * 2;
        for code in range.low..=range.high {
            let Some(text) = encoding.cid(code).and_then(|cid| ucs2.to_unicode(cid)) else {
                continue;
            };
            let utf16: String = text
                .encode_utf16()
                .map(|unit| format!("{unit:04X}"))
                .collect();
            // Writing into a `String` cannot fail.
            let _ = writeln!(entries, "<{code:0digits$X}> <{utf16}>");
            count += 1;
        }
    }
    format!("begincmap\n{count} beginbfchar\n{entries}endbfchar\nendcmap\n").into_bytes()
}

fn add_stream(document: &Document, data: Vec<u8>) -> Result<u32, NativeOpError> {
    let number = document.get_new_xref().map_err(failed)?;
    document
        .update_stream(number, data, true, false)
        .map_err(failed)?;
    Ok(number)
}

fn set_reference(
    document: &Document,
    number: u32,
    key: &str,
    target: u32,
) -> Result<(), NativeOpError> {
    document
        .xref_set_key(number, key, &format!("{target} 0 R"))
        .map_err(failed)
}

fn failed(err: pdf_api::Error) -> NativeOpError {
    NativeOpError::new(
        "parse_error",
        format!("Adobe-Korea1 text map could not be attached: {err}"),
    )
}
