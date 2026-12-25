//! Font loading, TTC repacking, and glyph metric measurement via `ttf-parser`.

use pdf_api::Font;
use std::path::{Path, PathBuf};

pub(crate) enum Typeface<'a> {
    Core(Font),
    Program(ttf_parser::Face<'a>),
}

impl Typeface<'_> {
    pub(crate) fn ascender(&self) -> f64 {
        match self {
            Self::Core(font) => font.ascender(),
            Self::Program(face) => f64::from(face.ascender()) / f64::from(face.units_per_em()),
        }
    }

    pub(crate) fn descender(&self) -> f64 {
        match self {
            Self::Core(font) => font.descender(),
            Self::Program(face) => f64::from(face.descender()) / f64::from(face.units_per_em()),
        }
    }

    pub(crate) fn has_glyph(&self, code: u32) -> bool {
        match self {
            Self::Core(font) => font.has_glyph(code),
            Self::Program(face) => char::from_u32(code)
                .and_then(|ch| face.glyph_index(ch))
                .is_some(),
        }
    }

    pub(crate) fn glyph_advance(&self, code: u32) -> f64 {
        match self {
            Self::Core(font) => font.glyph_advance(code),
            Self::Program(face) => char::from_u32(code)
                .and_then(|ch| face.glyph_index(ch))
                .and_then(|gid| face.glyph_hor_advance(gid))
                .map_or(0.0, |advance| {
                    f64::from(advance) / f64::from(face.units_per_em())
                }),
        }
    }
}

/// PDF Type0 embedding requires an individual sfnt, while system fontconfig
/// commonly returns a TTC. Repack face zero without changing any glyph tables.
pub(crate) fn standalone_font(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    if !bytes.starts_with(b"ttcf") {
        return Ok(bytes);
    }
    let error = || "CJK font collection is malformed or exceeds limits".to_string();
    let read32 = |at: usize| -> Result<usize, String> {
        Ok(u32::from_be_bytes(
            bytes
                .get(at..at + 4)
                .ok_or_else(error)?
                .try_into()
                .map_err(|_| error())?,
        ) as usize)
    };
    if bytes.len() > 128 * 1024 * 1024 || read32(8)? == 0 {
        return Err(error());
    }
    let base = read32(12)?;
    let header = bytes
        .get(base..base.checked_add(12).ok_or_else(error)?)
        .ok_or_else(error)?;
    let count = u16::from_be_bytes([header[4], header[5]]) as usize;
    if count == 0 || count > 512 {
        return Err(error());
    }
    let directory_end = base.checked_add(12 + 16 * count).ok_or_else(error)?;
    let directory = bytes.get(base..directory_end).ok_or_else(error)?;
    let mut output = directory.to_vec();
    let mut head = None;
    for i in 0..count {
        let src = base + 12 + i * 16;
        let offset = read32(src + 8)?;
        let len = read32(src + 12)?;
        let table = bytes
            .get(offset..offset.checked_add(len).ok_or_else(error)?)
            .ok_or_else(error)?;
        while output.len() % 4 != 0 {
            output.push(0);
        }
        let target = output.len();
        if target.checked_add(len).ok_or_else(error)? > 128 * 1024 * 1024 {
            return Err(error());
        }
        output.extend_from_slice(table);
        output[12 + i * 16 + 8..12 + i * 16 + 12].copy_from_slice(&(target as u32).to_be_bytes());
        if &bytes[src..src + 4] == b"head" {
            if len < 12 {
                return Err(error());
            }
            output[target + 8..target + 12].fill(0);
            head = Some(target);
        }
    }
    while output.len() % 4 != 0 {
        output.push(0);
    }
    if let Some(head) = head {
        let checksum = output.chunks_exact(4).fold(0u32, |sum, word| {
            sum.wrapping_add(u32::from_be_bytes([word[0], word[1], word[2], word[3]]))
        });
        output[head + 8..head + 12]
            .copy_from_slice(&0xB1B0AFBAu32.wrapping_sub(checksum).to_be_bytes());
    }
    Ok(output)
}

pub(crate) fn cjk_font_bytes() -> Result<Vec<u8>, String> {
    fn supported(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
        let bytes = standalone_font(bytes)?;
        let count = bytes
            .get(4..6)
            .map(|v| u16::from_be_bytes([v[0], v[1]]) as usize)
            .unwrap_or(0);
        let has_glyf = count <= 512
            && (0..count).any(|i| bytes.get(12 + i * 16..16 + i * 16) == Some(b"glyf"));
        if !has_glyf || Font::from_program(&bytes, "OmniaTranslation").is_none() {
            return Err("CJK font must contain supported TrueType glyf outlines".into());
        }
        Ok(bytes)
    }

    fn read_font(path: &Path) -> Result<Vec<u8>, String> {
        let metadata =
            std::fs::metadata(path).map_err(|_| "configured CJK font could not be read")?;
        if metadata.len() > 128 * 1024 * 1024 {
            return Err("CJK font exceeds the 128 MiB font limit".into());
        }
        supported(std::fs::read(path).map_err(|_| "configured CJK font could not be read")?)
    }

    if let Some(path) = std::env::var_os("OMNIA_DOCUMENT_CJK_FONT") {
        return read_font(Path::new(&path));
    }

    if let Some(path) = std::process::Command::new("fc-match")
        .args(["-f", "%{file}", "sans:lang=ko"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
        && let Ok(bytes) = read_font(&path)
    {
        return Ok(bytes);
    }

    let fallbacks = [
        "/System/Library/Fonts/AppleSDGothicNeo.ttc",
        "/Library/Fonts/Arial Unicode.ttf",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    ];
    for candidate in fallbacks {
        if let Ok(bytes) = read_font(Path::new(candidate)) {
            return Ok(bytes);
        }
    }

    Err("CJK font is unavailable; install a system CJK font or set OMNIA_DOCUMENT_CJK_FONT".into())
}
