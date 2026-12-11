//! Keelson's own PDF writer for block layouts: no browser, the same code on
//! every host, the Cloudflare Worker (WebAssembly) included.
//!
//! - It draws a resolved `blocks::Doc`: blocks are laid out into atoms
//!   (pieces that are not split: a line of text, a table row, a box), and
//!   atoms are placed on pages. A table's header is drawn again on each page
//!   it continues on; a row that does not fit goes to the next page whole,
//!   and only a row or box taller than a page is cut: between its lines of
//!   text, each page drawing only what falls on it (clipped to it).
//!   `at: bottom` boxes go at the foot of the last page; the footer gets its
//!   page numbers once the page count is known. An `80mm` page is a receipt
//!   roll: one page as long as its content, up to 200 inches (`MAX_PAGE_H`,
//!   the most PDF readers show), then a new page.
//! - Limits, checked before the work they bound: `MAX_CHARS` of text,
//!   `MAX_OPS` drawing commands, `MAX_PAGES` pages, and images of at most
//!   `MAX_PIXELS` (decoded a row at a time, never held uncompressed).
//! - Text is measured with the real metrics of the font it is drawn in
//!   (`ttf-parser`), wrapped at spaces (and between CJK characters), and
//!   written as glyph ids of a font embedded as a subset of only the glyphs
//!   used (`subsetter`), with a ToUnicode map so it can be searched and copied.
//! - Fonts: the built-in Keelson Sans (Liberation Sans cut down to Latin,
//!   see `fonts/README.md`), regular and bold; or a font asset named by
//!   `style.font` (a TrueType or OpenType font, for Chinese or Tamil), with
//!   bold drawn by stroking. A character the chosen font lacks is drawn in
//!   the built-in font; one neither has is drawn as the font's empty box
//!   (never `?`) and reported in `warnings`. There is no shaping: scripts
//!   that need it (Tamil, Arabic) show their letters but not their joins.
//! - Images: PNG (decoded, with transparency) and JPEG (embedded as they
//!   are). WebP is not drawn in a PDF and is reported.
//! - The output is deterministic: the same document gives the same bytes.
use crate::blocks::{cell_code_size, table_rows, Align, Block, BoxDef, Cell, Column, Doc, Img, Line, PageHeader, Run, SmallImage, TableRow, TableStyle, TotalRow, Width, DRAFT_TEXT, MM};
use pdf_writer::types::{CidFontType, FontFlags, Predictor, SystemInfo, TextRenderingMode, UnicodeCmap};
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref, Str, TextStr};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

static REGULAR: &[u8] = include_bytes!("../fonts/KeelsonSans-Regular.ttf");
static BOLD: &[u8] = include_bytes!("../fonts/KeelsonSans-Bold.ttf");
static ITALIC: &[u8] = include_bytes!("../fonts/KeelsonSans-Italic.ttf");
static BOLD_ITALIC: &[u8] = include_bytes!("../fonts/KeelsonSans-BoldItalic.ttf");

/// The most pages a document may have.
pub const MAX_PAGES: usize = 2000;
/// The largest image drawn, in pixels (4096 x 4096). Decoding is streamed
/// (see `decode_png`), so Keelson's own memory does not grow with it; the
/// cap bounds the time a render takes and what a reader must hold to show
/// the page (4 bytes a pixel: 64 MB), on a Worker of 128 MB as anywhere.
const MAX_PIXELS: u64 = 4096 * 4096;
/// The most pixels of all the images in one document together.
const MAX_DOC_PIXELS: u64 = 2 * MAX_PIXELS;
/// The most characters of text in one document: about 400 pages of dense
/// text. More is refused before anything is laid out.
pub const MAX_CHARS: usize = 1_000_000;
/// The most drawing commands in one document (text, rules, boxes, barcode rectangles).
pub const MAX_OPS: usize = 1_000_000;
/// The longest page there is: PDF readers (Acrobat) show nothing taller than
/// 200 inches. A receipt roll longer than that continues on a new page.
pub const MAX_PAGE_H: f32 = 14_400.0;

/// A PDF made, with what drawing it noted.
pub struct Output {
    pub bytes: Vec<u8>,
    pub pages: usize,
    pub warnings: Vec<String>,
}

type Rgb = [u8; 3];
const INK: Rgb = [0x22, 0x22, 0x22];
const RULE: Rgb = [0xcc, 0xcc, 0xcc];
const MUTED: Rgb = [0x55, 0x55, 0x55];
const WHITE: Rgb = [0xff, 0xff, 0xff];
const SHADE: Rgb = [0xf3, 0xf5, 0xf8];
/// Line height, as CSS `line-height: 1.4`.
const HAIR: f32 = 0.75;

// ---- fonts

/// The face, glyph id and advance (per em) a character is drawn with.
type Glyph = (usize, u16, f32);

/// The faces a document draws with: regular, bold, an optional custom face, and italics when used.
struct Fonts<'a> {
    faces: Vec<ttf_parser::Face<'a>>,
    data: Vec<&'a [u8]>,
    custom: bool,
    cache: RefCell<HashMap<(char, bool, bool), Glyph>>,
    missing: RefCell<BTreeSet<char>>,
    /// Ascent and descent of the built-in font, per em.
    asc: f32,
    desc: f32,
}

impl<'a> Fonts<'a> {
    fn new(custom: Option<&'a [u8]>) -> Result<Self, String> {
        Self::with_italics(custom, false)
    }

    fn with_italics(custom: Option<&'a [u8]>, italic: bool) -> Result<Self, String> {
        let mut data: Vec<&'a [u8]> = vec![REGULAR, BOLD];
        if let Some(c) = custom {
            data.push(c);
        }
        if italic {
            data.extend([ITALIC, BOLD_ITALIC]);
        }
        let faces = data.iter().map(|d| ttf_parser::Face::parse(d, 0)).collect::<Result<Vec<_>, _>>().map_err(|e| format!("the document's font cannot be read: {}", e))?;
        let em = faces[0].units_per_em() as f32;
        let (asc, desc) = (faces[0].ascender() as f32 / em, -(faces[0].descender() as f32) / em);
        Ok(Fonts { faces, data, custom: custom.is_some(), cache: RefCell::new(HashMap::new()), missing: RefCell::new(BTreeSet::new()), asc, desc })
    }

    fn advance(&self, i: usize, gid: u16) -> f32 {
        let f = &self.faces[i];
        f.glyph_hor_advance(ttf_parser::GlyphId(gid)).unwrap_or(0) as f32 / f.units_per_em() as f32
    }

    /// The face, glyph and advance (per em) a character is drawn with.
    fn glyph(&self, c: char, bold: bool, italic: bool) -> (usize, u16, f32) {
        let c = if c == '\t' || c == '\u{a0}' { ' ' } else { c };
        if let Some(g) = self.cache.borrow().get(&(c, bold, italic)) {
            return *g;
        }
        let try_face = |i: usize| self.faces[i].glyph_index(c).filter(|g| g.0 != 0).map(|g| (i, g.0, self.advance(i, g.0)));
        let builtin = usize::from(bold) + if italic { 2 + usize::from(self.custom) } else { 0 };
        let g = if self.custom { try_face(2) } else { None }.or_else(|| try_face(builtin)).unwrap_or_else(|| {
            if !c.is_whitespace() && !c.is_control() {
                self.missing.borrow_mut().insert(c);
            }
            let i = if self.custom { 2 } else { builtin };
            (i, 0, self.advance(i, 0))
        });
        self.cache.borrow_mut().insert((c, bold, italic), g);
        g
    }

    fn width(&self, s: &str, bold: bool, size: f32, spacing: f32, italic: bool) -> f32 {
        s.chars().filter(|c| !c.is_control()).map(|c| self.glyph(c, bold, italic).2 * size + spacing).sum()
    }
}

// ---- what is drawn

#[derive(Debug, Clone)]
enum Op {
    /// `y` is the baseline.
    Text { x: f32, y: f32, size: f32, bold: bool, color: Rgb, spacing: f32, italic: bool, text: String },
    Rect { x: f32, y: f32, w: f32, h: f32, fill: Option<Rgb>, stroke: Option<(Rgb, f32)>, dash: bool },
    Rule { x1: f32, y1: f32, x2: f32, y2: f32, color: Rgb, width: f32 },
    Image { idx: usize, x: f32, y: f32, w: f32, h: f32 },
    /// Clip what follows to a rectangle, until `Unclip`.
    Clip { x: f32, y: f32, w: f32, h: f32 },
    Unclip,
}

impl Op {
    fn moved(&self, dx: f32, dy: f32) -> Op {
        let mut o = self.clone();
        match &mut o {
            Op::Text { x, y, .. } | Op::Rect { x, y, .. } | Op::Image { x, y, .. } | Op::Clip { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
            Op::Rule { x1, y1, x2, y2, .. } => {
                *x1 += dx;
                *x2 += dx;
                *y1 += dy;
                *y2 += dy;
            }
            Op::Unclip => {}
        }
        o
    }

    /// How far up and down it reaches (from its own top left), to place a
    /// piece of something taller than a page on the pages it falls on.
    fn extent(&self) -> (f32, f32) {
        match self {
            // the line box of a line of text, `y` its baseline (see `Lay::baseline`)
            Op::Text { y, size, .. } => (y - size * 1.04, y + size * 0.35),
            Op::Rect { y, h, stroke, .. } => {
                let s = stroke.map(|s| s.1).unwrap_or(0.0);
                (y - s, y + h + s)
            }
            Op::Rule { y1, y2, width, .. } => (y1.min(*y2) - width, y1.max(*y2) + width),
            Op::Image { y, h, .. } | Op::Clip { y, h, .. } => (*y, y + h),
            Op::Unclip => (f32::NEG_INFINITY, f32::INFINITY),
        }
    }
}

/// A piece of the page flow that is not split: its height and what it draws
/// (from its own top left).
#[derive(Debug, Clone, Default)]
struct Atom {
    h: f32,
    ops: Vec<Op>,
    /// The table header to draw again above it on a new page.
    header: Option<usize>,
    /// Do not end a page right after it (a heading, a table header).
    keep_next: bool,
    /// An explicit keep_with_next, including the gaps and any intervening spacer.
    keep_block: bool,
    /// A table that fits on one page should never be sliced beneath a heading.
    keep_whole: bool,
}

enum Item {
    Atom(Atom),
    /// Space between layout blocks, set by the current pagination attempt.
    BlockGap,
    /// Fixed space, such as below an in-flow draft banner.
    Gap(f32),
    Break,
}

/// A decoded image, ready to embed.
struct Picture {
    w: u32,
    h: u32,
    kind: PicKind,
}

enum PicKind {
    /// Raw samples (compressed), 1 or 3 components, and an alpha channel.
    Raw { data: Vec<u8>, gray: bool, alpha: Option<Vec<u8>> },
    /// JPEG bytes as they are, with their number of components.
    Jpeg { data: Vec<u8>, comps: u8 },
}

fn deflate(b: &[u8]) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec_zlib(b, 6)
}

/// A zlib stream written as it goes, so a picture is never held uncompressed.
struct Zout {
    c: Box<miniz_oxide::deflate::core::CompressorOxide>,
    out: Vec<u8>,
    buf: Vec<u8>,
}

impl Zout {
    fn new() -> Self {
        let flags = miniz_oxide::deflate::core::create_comp_flags_from_zip_params(6, 1, 0);
        Zout { c: Box::new(miniz_oxide::deflate::core::CompressorOxide::new(flags)), out: vec![], buf: vec![0; 32 * 1024] }
    }

    fn push(&mut self, mut input: &[u8], finish: bool) -> Result<(), String> {
        use miniz_oxide::{MZFlush, MZStatus};
        loop {
            if input.is_empty() && !finish {
                return Ok(());
            }
            let r = miniz_oxide::deflate::stream::deflate(&mut self.c, input, &mut self.buf, if finish { MZFlush::Finish } else { MZFlush::None });
            let st = r.status.map_err(|_| "the image could not be compressed".to_string())?;
            input = &input[r.bytes_consumed..];
            self.out.extend_from_slice(&self.buf[..r.bytes_written]);
            if finish && st == MZStatus::StreamEnd {
                return Ok(());
            }
        }
    }

    fn finish(mut self) -> Result<Vec<u8>, String> {
        self.push(&[], true)?;
        Ok(self.out)
    }
}

/// The PNG predictor of row filter `f`, for one byte: `a` left, `up` above, `c` above left.
fn png_pred(f: u8, a: u8, up: u8, c: u8) -> u8 {
    let (a, up, c) = (a as i32, up as i32, c as i32);
    (match f {
        1 => a,
        2 => up,
        3 => (a + up) / 2,
        4 => {
            let p = a + up - c;
            let (pa, pb, pc) = ((p - a).abs(), (p - up).abs(), (p - c).abs());
            if pa <= pb && pa <= pc {
                a
            } else if pb <= pc {
                up
            } else {
                c
            }
        }
        _ => 0,
    }) as u8
}

/// Filters `row` with filter `f` (against the row above, `prev`) into `out`,
/// the filter byte first: the PNG predictors a PDF's FlateDecode undoes.
fn png_filter(f: u8, row: &[u8], prev: &[u8], bpp: usize, out: &mut Vec<u8>) {
    out.clear();
    out.push(f);
    for x in 0..row.len() {
        let a = if x >= bpp { row[x - bpp] } else { 0 };
        let c = if x >= bpp { prev[x - bpp] } else { 0 };
        out.push(row[x].wrapping_sub(png_pred(f, a, prev[x], c)));
    }
}

/// Decodes a PNG (any bit depth and colour type, not interlaced) into 8-bit
/// samples: a small reader of our own on `miniz_oxide`, rather than a whole
/// image crate in every build (WebAssembly included). It works a row at a
/// time: the image data is inflated one row at a time (never past the size
/// the header promises), unfiltered against the row above, brought to 8
/// bits, filtered again and compressed as it goes. So what it holds is the
/// PNG, two rows, and the compressed result, never the image uncompressed
/// (a 280 KB 6000x6000 16-bit PNG is 288 MB of samples).
fn decode_png(b: &[u8]) -> Result<Picture, String> {
    use miniz_oxide::inflate::stream::{inflate, InflateState};
    use miniz_oxide::{DataFormat, MZFlush, MZStatus};
    if !b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("not a PNG".into());
    }
    let (mut i, mut hdr, mut plte, mut trns, mut idat) = (8, None, &b[0..0], &b[0..0], Vec::new());
    while i + 8 <= b.len() {
        let len = u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
        let kind = &b[i + 4..i + 8];
        let data = b.get(i + 8..(i + 8).saturating_add(len)).ok_or("a PNG chunk runs past the end")?;
        match kind {
            b"IHDR" if len >= 13 => {
                let h = (u32::from_be_bytes([data[0], data[1], data[2], data[3]]), u32::from_be_bytes([data[4], data[5], data[6], data[7]]), data[8], data[9], data[12]);
                // refuse a size it will not draw before reading any image data
                if h.0 == 0 || h.1 == 0 || h.0 as u64 * h.1 as u64 > MAX_PIXELS {
                    return Err(too_many_pixels(h.0, h.1));
                }
                hdr = Some(h);
            }
            b"PLTE" => plte = data,
            b"tRNS" => trns = data,
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        i += 12 + len;
    }
    let (w, h, depth, ctype, interlace) = hdr.ok_or("a PNG without a header")?;
    if interlace != 0 {
        return Err("interlaced PNGs are not supported; save it without interlacing".into());
    }
    let chans: usize = match ctype {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return Err("an unknown PNG colour type".into()),
    };
    if ![1, 2, 4, 8, 16].contains(&depth) || (ctype != 0 && ctype != 3 && depth < 8) || (ctype == 3 && depth == 16) {
        return Err("an unsupported PNG bit depth".into());
    }
    let (wu, hu) = (w as usize, h as usize);
    let bits = chans * depth as usize;
    let stride = (wu * bits).div_ceil(8);
    let bpp = bits.div_ceil(8).max(1);
    // zlib cannot expand more than about 1032 to 1: data that could not hold
    // the rows the header promises is refused before inflating any of it
    let expected = (stride as u64 + 1) * h as u64;
    if expected / 1032 > idat.len() as u64 + 64 {
        return Err("the PNG's image data is short".into());
    }
    let sample = |row: &[u8], k: usize| -> u8 {
        match depth {
            16 => row[k * 2],
            8 => row[k],
            d => {
                let d = d as usize;
                let v = (row[k * d / 8] >> (8 - d - (k * d) % 8)) & ((1u8 << d) - 1);
                if ctype == 3 {
                    v
                } else {
                    (v as u32 * 255 / ((1u32 << d) - 1)) as u8
                }
            }
        }
    };
    let gray = ctype == 0 || ctype == 4;
    let oc = if gray { 1 } else { 3 };
    let mut inf = InflateState::new_boxed(DataFormat::Zlib);
    let mut input = &idat[..];
    // the row being read (its filter byte first) and the one above, unfiltered
    let (mut cur, mut prev) = (vec![0u8; stride + 1], vec![0u8; stride]);
    // 8-bit samples of this row and the one above, and the filtered row
    let (mut out_row, mut out_prev, mut a_row, mut a_prev, mut filtered) = (vec![0u8; wu * oc], vec![0u8; wu * oc], vec![0u8; wu], vec![0u8; wu], Vec::with_capacity(wu * oc + 1));
    let (mut zout, mut zalpha, mut any_alpha) = (Zout::new(), Zout::new(), false);
    for _ in 0..hu {
        let mut filled = 0;
        while filled < cur.len() {
            let r = inflate(&mut inf, input, &mut cur[filled..], MZFlush::None);
            input = &input[r.bytes_consumed..];
            filled += r.bytes_written;
            match r.status {
                Ok(MZStatus::StreamEnd) if filled < cur.len() => return Err("the PNG's image data is short".into()),
                Ok(_) if r.bytes_written == 0 && r.bytes_consumed == 0 => return Err("the PNG's image data is short".into()),
                Ok(_) => {}
                Err(miniz_oxide::MZError::Buf) => return Err("the PNG's image data is short".into()),
                Err(_) => return Err("the PNG's image data is damaged".into()),
            }
        }
        let f = cur[0];
        if f > 4 {
            return Err("the PNG has an unknown row filter".into());
        }
        // undo the row filter, in place, against the row above
        for x in 0..stride {
            let a = if x >= bpp { cur[1 + x - bpp] } else { 0 };
            let c = if x >= bpp { prev[x - bpp] } else { 0 };
            cur[1 + x] = cur[1 + x].wrapping_add(png_pred(f, a, prev[x], c));
        }
        prev.copy_from_slice(&cur[1..]);
        // to 8-bit gray or RGB, and alpha
        let row = &prev[..];
        for x in 0..wu {
            let s = |c: usize| sample(row, x * chans + c);
            match ctype {
                3 => {
                    let idx = s(0) as usize;
                    out_row[x * 3..x * 3 + 3].copy_from_slice(plte.get(idx * 3..idx * 3 + 3).unwrap_or(&[0, 0, 0]));
                    a_row[x] = trns.get(idx).copied().unwrap_or(255);
                }
                0 => out_row[x] = s(0),
                4 => {
                    out_row[x] = s(0);
                    a_row[x] = s(1);
                }
                2 => out_row[x * 3..x * 3 + 3].copy_from_slice(&[s(0), s(1), s(2)]),
                _ => {
                    out_row[x * 3..x * 3 + 3].copy_from_slice(&[s(0), s(1), s(2)]);
                    a_row[x] = s(3);
                }
            }
        }
        // compressed with the row's own filter, which a PDF reader undoes (Predictor 15)
        png_filter(f, &out_row, &out_prev, oc, &mut filtered);
        zout.push(&filtered, false)?;
        std::mem::swap(&mut out_row, &mut out_prev);
        if matches!(ctype, 3 | 4 | 6) {
            any_alpha |= a_row.iter().any(|a| *a != 255);
            png_filter(f, &a_row, &a_prev, 1, &mut filtered);
            zalpha.push(&filtered, false)?;
            std::mem::swap(&mut a_row, &mut a_prev);
        }
    }
    let alpha = if any_alpha { Some(zalpha.finish()?) } else { None };
    Ok(Picture { w, h, kind: PicKind::Raw { data: zout.finish()?, gray, alpha } })
}

fn too_many_pixels(w: u32, h: u32) -> String {
    format!("{}x{} pixels is not a size Keelson draws in a PDF (at most {} million pixels; scale it down)", w, h, MAX_PIXELS / 1_000_000)
}

/// A JPEG's size and components, from its frame header.
fn jpeg_info(b: &[u8]) -> Option<(u32, u32, u8)> {
    let mut i = 2;
    while i + 9 < b.len() {
        if b[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = b[i + 1];
        if m == 0xFF || (0xD0..=0xD9).contains(&m) || m == 0x01 {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if (0xC0..=0xCF).contains(&m) && m != 0xC4 && m != 0xC8 && m != 0xCC {
            let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
            let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
            return (w > 0 && h > 0).then_some((w, h, b[i + 9]));
        }
        i += 2 + len;
    }
    None
}

fn decode(img: &Img) -> Result<Picture, String> {
    match img.mime.as_str() {
        "image/png" => decode_png(&img.bytes),
        "image/jpeg" => match jpeg_info(&img.bytes) {
            Some((w, h, _)) if w as u64 * h as u64 > MAX_PIXELS => Err(too_many_pixels(w, h)),
            Some((w, h, comps)) if [1, 3, 4].contains(&comps) => Ok(Picture { w, h, kind: PicKind::Jpeg { data: img.bytes.to_vec(), comps } }),
            _ => Err("not a JPEG Keelson can read".into()),
        },
        "image/webp" => Err("WebP images cannot go in a PDF; upload it as PNG or JPEG".into()),
        m => Err(format!("{} images cannot go in a PDF", m)),
    }
}

// ---- laying out text

/// A line of text laid out: its pieces with their x offsets, and its width.
struct VLine {
    segs: Vec<(f32, String, bool)>,
    w: f32,
    last: bool,
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x2FFFF)
}

/// Text in a style: size, colour, letter spacing.
#[derive(Clone, Copy)]
struct Style {
    size: f32,
    color: Rgb,
    spacing: f32,
    bold: bool,
    italic: bool,
}

struct Lay<'a> {
    f: &'a Fonts<'a>,
    d: &'a Doc,
    /// Content width.
    w: f32,
    pics: Vec<Picture>,
    pic_of: HashMap<usize, Option<usize>>,
    /// Pixels of the images decoded so far.
    pixels: u64,
    warnings: Vec<String>,
}

impl<'a> Lay<'a> {
    /// Wraps one line of runs to `width`.
    fn wrap(&self, line: &Line, st: Style, width: f32) -> Vec<VLine> {
        // words: pieces glued together (no space between them), each piece in one style
        struct Word {
            space: bool,
            parts: Vec<(String, bool)>,
        }
        let mut words: Vec<Word> = vec![];
        let mut space = false;
        for r in line {
            let bold = r.bold || st.bold;
            let mut cur = String::new();
            let flush = |cur: &mut String, space: &mut bool, words: &mut Vec<Word>| {
                if cur.is_empty() {
                    return;
                }
                let glue = !*space && words.last().map(|w| !w.parts.is_empty()).unwrap_or(false);
                match (glue, words.last_mut()) {
                    (true, Some(w)) if !cur.starts_with(is_cjk) && !w.parts.last().map(|p| p.0.ends_with(is_cjk)).unwrap_or(false) => w.parts.push((std::mem::take(cur), bold)),
                    _ => words.push(Word { space: *space, parts: vec![(std::mem::take(cur), bold)] }),
                }
                *space = false;
            };
            for c in r.text.chars() {
                if c == ' ' || c == '\t' {
                    flush(&mut cur, &mut space, &mut words);
                    space = true;
                } else if is_cjk(c) {
                    flush(&mut cur, &mut space, &mut words);
                    cur.push(c);
                    flush(&mut cur, &mut space, &mut words);
                } else if !c.is_control() {
                    cur.push(c);
                }
            }
            flush(&mut cur, &mut space, &mut words);
        }
        let sw = self.f.width(" ", st.bold, st.size, st.spacing, st.italic);
        let mut out: Vec<VLine> = vec![];
        let empty = || VLine { segs: vec![], w: 0.0, last: false };
        let mut cur = empty();
        let wid = |s: &str, b: bool| self.f.width(s, b, st.size, st.spacing, st.italic);
        for wd in words {
            let ww: f32 = wd.parts.iter().map(|(t, b)| wid(t, *b)).sum();
            let gap = if wd.space && !cur.segs.is_empty() { sw } else { 0.0 };
            if !cur.segs.is_empty() && cur.w + gap + ww > width + 0.01 {
                out.push(std::mem::replace(&mut cur, empty()));
            }
            let gap = if wd.space && !cur.segs.is_empty() { sw } else { 0.0 };
            // the space is drawn as a space, at the end of the piece before it,
            // so the text reads (and copies) as words
            if gap > 0.0 {
                if let Some(last) = cur.segs.last_mut() {
                    last.1.push(' ');
                }
            }
            cur.w += gap;
            if ww <= width + 0.01 || !cur.segs.is_empty() {
                for (t, b) in wd.parts {
                    let x = cur.w;
                    cur.w += wid(&t, b);
                    match cur.segs.last_mut() {
                        Some(last) if last.2 == b => last.1.push_str(&t),
                        _ => cur.segs.push((x, t, b)),
                    }
                }
            } else {
                // one word wider than the line: break it between characters
                for (t, b) in wd.parts {
                    let mut piece = String::new();
                    let mut x = cur.w;
                    for c in t.chars() {
                        let cw = wid(&c.to_string(), b);
                        if cur.w + cw > width + 0.01 && (!piece.is_empty() || !cur.segs.is_empty()) {
                            if !piece.is_empty() {
                                cur.segs.push((x, std::mem::take(&mut piece), b));
                            }
                            out.push(std::mem::replace(&mut cur, empty()));
                            x = 0.0;
                        }
                        piece.push(c);
                        cur.w += cw;
                    }
                    if !piece.is_empty() {
                        cur.segs.push((x, piece, b));
                    }
                }
            }
        }
        cur.last = true;
        out.push(cur);
        out
    }

    fn line_h(&self, size: f32) -> f32 {
        size * self.d.leading
    }

    /// The baseline of a line of `size`, from the top of its line box.
    fn baseline(&self, size: f32) -> f32 {
        (size * self.d.leading - size * (self.f.asc + self.f.desc)) / 2.0 + size * self.f.asc
    }

    /// Draws one laid-out line at `(x, top)` in a box `width` wide.
    #[allow(clippy::too_many_arguments)]
    fn draw_line(&self, ops: &mut Vec<Op>, v: &VLine, x: f32, top: f32, width: f32, align: Align, st: Style) {
        let dx = match align {
            Align::Left | Align::Justify => 0.0,
            Align::Center => (width - v.w) / 2.0,
            Align::Right => width - v.w,
        };
        let y = top + self.baseline(st.size);
        let spaces = if align == Align::Justify && !v.last {
            v.segs.iter().map(|(_, t, _)| t.bytes().filter(|c| *c == b' ').count()).sum()
        } else { 0 };
        let extra = if spaces > 0 { (width - v.w).max(0.0) / spaces as f32 } else { 0.0 };
        let mut shift = 0.0;
        for (sx, t, bold) in &v.segs {
            let mut at = x + dx + sx + shift;
            let mut push = |x, text: &str| ops.push(Op::Text {
                x, y, size: st.size, bold: *bold, color: st.color, spacing: st.spacing, italic: st.italic, text: text.into(),
            });
            if extra == 0.0 {
                push(at, t);
                continue;
            }
            for word in t.split_inclusive(' ') {
                push(at, word);
                if let Some(chars) = word.strip_suffix(' ') {
                    at += self.f.width(chars, *bold, st.size, st.spacing, st.italic)
                        + self.f.width(" ", st.bold, st.size, st.spacing, st.italic) + extra;
                    shift += extra;
                }
            }
        }
    }

    /// Lines of text in a box: their ops and height.
    #[allow(clippy::too_many_arguments)]
    fn para(&self, ops: &mut Vec<Op>, lines: &[Line], x: f32, top: f32, width: f32, align: Align, st: Style) -> f32 {
        let mut y = top;
        for l in lines {
            for v in self.wrap(l, st, width) {
                self.draw_line(ops, &v, x, y, width, align, st);
                y += self.line_h(st.size);
            }
        }
        y - top
    }

    fn text_w(&self, s: &str, st: Style) -> f32 {
        self.f.width(s, st.bold, st.size, st.spacing, st.italic)
    }

    fn base(&self) -> Style {
        Style { size: self.d.size, color: INK, spacing: 0.0, bold: false, italic: false }
    }

    /// The index of a decoded image, or `None` (reported) when it cannot be drawn.
    fn picture(&mut self, img: &Img) -> Option<usize> {
        let key = std::sync::Arc::as_ptr(&img.bytes) as usize;
        if let Some(p) = self.pic_of.get(&key) {
            return *p;
        }
        let r = match decode(img) {
            Ok(p) if self.pixels + p.w as u64 * p.h as u64 > MAX_DOC_PIXELS => {
                self.warnings.push(format!("image `{}` is not drawn: the document's images together would be more than {} million pixels", img.name, MAX_DOC_PIXELS / 1_000_000));
                None
            }
            Ok(p) => {
                self.pixels += p.w as u64 * p.h as u64;
                self.pics.push(p);
                Some(self.pics.len() - 1)
            }
            Err(e) => {
                self.warnings.push(format!("image `{}` is not drawn: {}", img.name, e));
                None
            }
        };
        self.pic_of.insert(key, r);
        r
    }

    /// An image's size in points: its own (96 dpi), fitted into the limits.
    fn fit(&self, idx: usize, w: Option<f32>, h: Option<f32>, max_w: f32, max_h: f32) -> (f32, f32) {
        let p = &self.pics[idx];
        let ratio = p.h as f32 / p.w as f32;
        let (mut iw, mut ih) = match (w, h) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, w * ratio),
            (None, Some(h)) => (h / ratio, h),
            (None, None) => (p.w as f32 * 0.75, p.h as f32 * 0.75),
        };
        if iw > max_w {
            ih *= max_w / iw;
            iw = max_w;
        }
        if ih > max_h {
            iw *= max_h / ih;
            ih = max_h;
        }
        (iw, ih)
    }

    fn placeholder(&mut self, title: &str, x: f32, y: f32, w: f32, min_height: f32, ops: &mut Vec<Op>) -> f32 {
        let padding = 2.0 * MM;
        let mut text = Vec::new();
        let height = self.para(&mut text, &[vec![Run { text: title.into(), bold: false }]], x + padding, y + padding,
            (w - 2.0 * padding).max(1.0), Align::Center, Style { size: 8.0, ..self.base() });
        let h = min_height.max(height + 2.0 * padding);
        ops.push(Op::Rect { x, y, w, h, fill: Some([0xdd; 3]), stroke: None, dash: false });
        ops.extend(text);
        h
    }

    // ---- blocks

    fn block(&mut self, b: &Block, items: &mut Vec<Item>, headers: &mut Vec<Atom>) {
        match b {
            Block::PageBreak => items.push(Item::Break),
            Block::Spacer(h) => items.push(Item::Atom(Atom { h: *h, ..Default::default() })),
            Block::Text { lines, size, align, color, style } => {
                let st = Style { size: size.unwrap_or(self.d.size), color: color.unwrap_or(INK), italic: style.italic, ..self.base() };
                let mut heading = Atom { keep_block: style.keep_with_next, ..Default::default() };
                let grouped = style.keep_with_next || style.keep_with_previous || style.rule_color.is_some();
                let keep_items = style.bullet && style.keep_items && !grouped;
                for (index, l) in lines.iter().enumerate() {
                    let mut item = Atom::default();
                    let indent = if style.bullet {
                        style.bullet_indent.map(|indent| indent.min(self.w - 1.0)).unwrap_or(4.0 * MM)
                    } else { 0.0 };
                    let width = self.w - indent;
                    if style.bullet && index > 0 {
                        if let Some(gap) = style.bullet_gap {
                            if grouped { heading.h += gap; } else { items.push(Item::Gap(gap)); }
                        }
                    }
                    for (i, v) in self.wrap(l, st, width).into_iter().enumerate() {
                        let mut a = Atom { h: self.line_h(st.size), ..Default::default() };
                        if style.bullet && i == 0 {
                            a.ops.push(Op::Text { x: style.bullet_offset.unwrap_or(0.0).min(indent), y: self.baseline(st.size), size: st.size, bold: false,
                                color: st.color, spacing: 0.0, italic: st.italic, text: "•".into() });
                        }
                        self.draw_line(&mut a.ops, &v, indent, 0.0, width, *align, st);
                        if grouped {
                            heading.ops.extend(a.ops.into_iter().map(|op| op.moved(0.0, heading.h)));
                            heading.h += a.h;
                        } else if keep_items {
                            item.ops.extend(a.ops.into_iter().map(|op| op.moved(0.0, item.h)));
                            item.h += a.h;
                        } else {
                            items.push(Item::Atom(a));
                        }
                    }
                    if keep_items {
                        items.push(Item::Atom(item));
                    }
                }
                if let Some(color) = style.rule_color {
                    heading.h += style.rule_gap.unwrap_or(0.0);
                    heading.ops.push(Op::Rule { x1: 0.0, y1: heading.h, x2: self.w, y2: heading.h, color, width: HAIR });
                    heading.h += HAIR / 2.0;
                }
                if !heading.ops.is_empty() {
                    items.push(Item::Atom(heading));
                }
            }
            Block::Header { logo, title, bold, title_size, letter_spacing, lines, rule } => {
                let mut a = Atom::default();
                let (mut lw, mut lh) = (0.0, 0.0);
                let mut logo_idx = None;
                let mut placeholder = Vec::new();
                if let Some(title) = logo.as_ref().and_then(|l| l.placeholder.as_deref()) {
                    lw = (45.0 * MM).min(self.w);
                    lh = self.placeholder(title, 0.0, 0.0, lw, 12.0 * MM, &mut placeholder);
                } else if let Some(idx) = logo.as_ref().and_then(|l| self.picture(l)) {
                    (lw, lh) = self.fit(idx, None, None, 60.0 * MM, 22.0 * MM);
                    logo_idx = Some(idx);
                }
                // on a narrow page (a receipt) the logo goes above the text
                let stacked = lw > 0.0 && self.w - lw - 8.0 * MM < self.w * 0.5;
                let rx = if lw > 0.0 && !stacked { lw + 8.0 * MM } else { 0.0 };
                let rw = self.w - rx;
                let mut y = if stacked { lh + 3.0 * MM } else { 0.0 };
                if !title.is_empty() {
                    let (size, spacing) = if *bold { (22.0, 2.25) } else { (24.0, 0.0) };
                    let st = Style { size: title_size.unwrap_or(size), color: self.d.color, spacing: letter_spacing.unwrap_or(spacing), bold: *bold, italic: false };
                    y += self.para(&mut a.ops, &[vec![Run { text: title.clone(), bold: *bold }]], rx, y, rw, Align::Right, st) + 2.0 * MM;
                }
                y += self.para(&mut a.ops, lines, rx, y, rw, Align::Right, Style { size: 8.5, ..self.base() });
                // beside the text the logo sits in the middle of the header's height; above it (stacked), at the top
                let ly = if stacked { 0.0 } else { ((y - lh) / 2.0).max(0.0) };
                if let Some(idx) = logo_idx {
                    a.ops.push(Op::Image { idx, x: 0.0, y: ly, w: lw, h: lh });
                } else {
                    a.ops.extend(placeholder.into_iter().map(|op| op.moved(0.0, ly)));
                }
                a.h = y.max(lh);
                if *rule {
                    a.h += 3.0 * MM;
                    a.ops.push(Op::Rule { x1: 0.0, y1: a.h, x2: self.w, y2: a.h, color: [0x80, 0x80, 0x80], width: HAIR });
                    a.h += HAIR;
                }
                items.push(Item::Atom(a));
            }
            Block::Boxes(boxes) => items.push(Item::Atom(self.boxes(boxes, 2.0 * MM))),
            Block::Terms { title, rows, style } => {
                if let Some(t) = title {
                    let mut a = Atom { keep_next: true, ..Default::default() };
                    let st = Style { size: 9.0, color: self.d.color, spacing: 0.75, bold: true, italic: false };
                    a.h = self.para(&mut a.ops, &[vec![Run { text: t.clone(), bold: true }]], 0.0, 0.0, self.w, Align::Left, st) + 2.0 * MM;
                    items.push(Item::Atom(a));
                }
                let lw = self.w * 0.32;
                let (px, py) = (style.padding_x.unwrap_or(2.0 * MM), style.padding_y.unwrap_or(1.5 * MM));
                for (label, value) in rows {
                    let mut a = Atom::default();
                    let mut text = vec![];
                    let label_style = Style { color: style.label_color.unwrap_or(INK), ..self.base() };
                    let h1 = self.para(&mut text, &[vec![Run { text: label.clone(), bold: true }]], px, py, lw - 2.0 * px, Align::Left, label_style);
                    let label_ops = text.len();
                    let h2 = self.para(&mut text, value, lw + px, py, self.w - lw - 2.0 * px, Align::Left, self.base());
                    a.h = h1.max(h2) + 2.0 * py;
                    if style.middle {
                        let (labels, values) = text.split_at_mut(label_ops);
                        for (ops, height) in [(labels, h1), (values, h2)] {
                            for op in ops {
                                *op = op.moved(0.0, (h1.max(h2) - height) / 2.0);
                            }
                        }
                    }
                    a.ops.push(Op::Rect { x: 0.0, y: 0.0, w: lw, h: a.h, fill: Some(style.label_fill.unwrap_or(SHADE)), stroke: Some((RULE, HAIR)), dash: false });
                    a.ops.push(Op::Rect { x: lw, y: 0.0, w: self.w - lw, h: a.h, fill: None, stroke: Some((RULE, HAIR)), dash: false });
                    a.ops.extend(text);
                    items.push(Item::Atom(a));
                }
            }
            Block::Image { img, width, height, align } => {
                let available = self.w;
                let x = |w| match align {
                    Align::Left | Align::Justify => 0.0,
                    Align::Center => (available - w) / 2.0,
                    Align::Right => available - w,
                };
                if let Some(title) = &img.placeholder {
                    let w = width.unwrap_or(45.0 * MM).min(self.w);
                    let x = x(w);
                    let mut ops = Vec::new();
                    let h = self.placeholder(title, x, 0.0, w, height.unwrap_or(12.0 * MM), &mut ops);
                    items.push(Item::Atom(Atom { h, ops, ..Default::default() }));
                } else if let Some(idx) = self.picture(img) {
                    let (w, h) = self.fit(idx, *width, *height, self.w, f32::INFINITY);
                    items.push(Item::Atom(Atom { h, ops: vec![Op::Image { idx, x: x(w), y: 0.0, w, h }], ..Default::default() }));
                }
            }
            Block::Barcode { code, width, height, align, text } => {
                let mut a = Atom::default();
                let w = width.min(self.w);
                // a QR code stays square when the page is narrower than asked
                let h = if matches!(code, crate::barcode::Code::Matrix { .. }) { w } else { *height };
                let x = match align {
                    Align::Left | Align::Justify => 0.0,
                    Align::Center => (self.w - w) / 2.0,
                    Align::Right => self.w - w,
                };
                code_ops(&mut a.ops, code, x, 0.0, w, h);
                a.h = h;
                if let Some(t) = text {
                    let st = Style { spacing: 1.0, ..self.base() };
                    a.h += 1.0 * MM + self.para(&mut a.ops, &[vec![Run { text: t.clone(), bold: false }]], x, h + 1.0 * MM, w, Align::Center, st);
                }
                items.push(Item::Atom(a));
            }
            Block::Table { columns, rows, totals, style } => self.table(columns, rows, totals, style, items, headers),
        }
    }

    fn small_picture(&mut self, image: &SmallImage, max_width: f32) -> (f32, Atom) {
        let mut a = Atom::default();
        let mut w = 0.0;
        if let Some(title) = &image.img.placeholder {
            w = max_width.min(45.0 * MM);
            a.h = self.placeholder(title, 0.0, 0.0, w, image.height, &mut a.ops);
        } else if let Some(idx) = self.picture(&image.img) {
            (w, a.h) = self.fit(idx, None, Some(image.height), max_width, image.height);
            a.ops.push(Op::Image { idx, x: 0.0, y: 0.0, w, h: a.h });
        }
        (w, a)
    }

    fn running_header(&mut self, h: &PageHeader) -> Atom {
        let (lw, image) = h.logo.as_ref().map(|logo| self.small_picture(logo, self.w * 0.4)).unwrap_or_default();
        let left = if lw > 0.0 { lw + 3.0 * MM } else { 0.0 };
        let mut a = Atom::default();
        let text = self.para(&mut a.ops, &h.lines, left, 0.0, (self.w - left).max(1.0), Align::Right,
            Style { size: h.style.size.unwrap_or(8.5), color: h.style.color.unwrap_or(INK), ..self.base() });
        if let Some(ink) = h.bold_color {
            for op in &mut a.ops {
                if let Op::Text { bold: true, color, .. } = op {
                    *color = ink;
                }
            }
        }
        a.h = text.max(image.h);
        let offset = (a.h - text) / 2.0;
        if offset > 0.0 {
            a.ops = a.ops.iter().map(|op| op.moved(0.0, offset)).collect();
        }
        a.ops.extend(image.ops.into_iter().map(|op| op.moved(0.0, (a.h - image.h) / 2.0)));
        if h.rule {
            a.h += h.style.rule_gap.unwrap_or(2.0 * MM);
            a.ops.push(Op::Rule { x1: 0.0, y1: a.h, x2: self.w, y2: a.h, color: h.style.rule_color.unwrap_or([0x80; 3]), width: HAIR });
            a.h += HAIR;
        }
        a
    }

    fn running_footer(&self, page: &str, pages: &str) -> Atom {
        let mut a = Atom::default();
        let Some(f) = &self.d.page_footer else { return a };
        if f.rule {
            a.ops.push(Op::Rule { x1: 0.0, y1: HAIR / 2.0, x2: self.w, y2: HAIR / 2.0, color: f.style.rule_color.unwrap_or([0x80; 3]), width: HAIR });
            a.h = f.style.rule_gap.unwrap_or(2.0 * MM) + HAIR;
        }
        let text = f.text.replace("{pages}", pages).replace("{page}", page);
        if !text.trim().is_empty() {
            a.h += self.para(&mut a.ops, &[vec![Run { text, bold: false }]], 0.0, a.h, self.w, f.align,
                Style { size: f.style.size.unwrap_or(8.0), color: f.style.color.unwrap_or(MUTED), ..self.base() });
        }
        a
    }

    /// A title bar's fill and text style: `color` with white text, or the
    /// light `style.fill` with dark text.
    fn bar(&self) -> (Rgb, Style) {
        match self.d.fill {
            Some(f) => (f, Style { size: 8.0, color: INK, spacing: 0.5, bold: true, italic: false }),
            None => (self.d.color, Style { size: 8.0, color: WHITE, spacing: 0.75, bold: true, italic: false }),
        }
    }

    /// The colour of box and grid borders: dark on a light fill or a grid, else `color`.
    fn frame(&self) -> Rgb {
        if self.d.fill.is_some() || self.d.grid {
            INK
        } else {
            self.d.color
        }
    }

    fn bottom_blocks(&mut self, headers: &mut Vec<Atom>, padding: f32) -> Vec<Item> {
        let mut items = vec![];
        for (i, b) in self.d.bottom.iter().enumerate() {
            if i > 0 {
                items.push(Item::BlockGap);
            }
            match b {
                Block::Boxes(boxes) => items.push(Item::Atom(self.boxes(boxes, padding))),
                _ => self.block(b, &mut items, headers),
            }
        }
        items
    }

    fn boxes(&mut self, boxes: &[BoxDef], py: f32) -> Atom {
        let gap = 5.0 * MM;
        // a box and the boxes joined to it make one group: no gap between them, one height
        let groups = boxes.iter().filter(|b| !b.joined).count().max(1) as f32;
        let shares: f32 = boxes.iter().map(|b| b.share.max(0.01)).sum();
        let free = self.w - gap * (groups - 1.0);
        let (bar_fill, bar) = self.bar();
        let bar_h = self.line_h(8.0) + 3.0 * MM;
        let stroke = self.frame();
        let mut a = Atom::default();
        let mut x = 0.0;
        let mut frames = vec![];
        for (i, b) in boxes.iter().enumerate() {
            if i > 0 && !b.joined {
                x += gap;
            }
            let bw = free * b.share.max(0.01) / shares;
            let px = b.appearance.padding.map(|p| p.min((bw - 1.0).max(0.0) / 2.0)).unwrap_or(2.0 * MM);
            let py = b.appearance.padding.unwrap_or(py);
            let body = Style { color: b.color.unwrap_or(INK), ..self.base() };
            let bar = Style { color: b.color.unwrap_or(bar.color), ..bar };
            let mut y = 0.0;
            if b.panel {
                y += 1.0 * MM;
            }
            if let Some(entries) = &b.appearance.entries {
                y += py;
                let content_w = (bw - 2.0 * px).max(1.0);
                for entry in entries {
                    y += entry.space_above;
                    if let Some(color) = entry.rule_above {
                        let width = entry.rule_width.unwrap_or(HAIR);
                        a.ops.push(Op::Rule { x1: x + px, y1: y + width / 2.0, x2: x + bw - px, y2: y + width / 2.0, color, width });
                        y += width + entry.rule_gap;
                    }
                    let mut h = 0.0;
                    if let Some(image) = &entry.image {
                        let (iw, picture) = self.small_picture(image, content_w);
                        let dx = (content_w - iw) * align_fraction(b.align);
                        let dy = (entry.min_height - picture.h).max(0.0) / 2.0;
                        a.ops.extend(picture.ops.into_iter().map(|op| op.moved(x + px + dx, y + dy)));
                        h = picture.h + 2.0 * dy;
                    }
                    let st = Style { color: entry.color.unwrap_or(body.color), size: entry.size.unwrap_or(body.size), ..body };
                    let start = a.ops.len();
                    h += self.para(&mut a.ops, &entry.lines, x + px, y + h, content_w, b.align, st);
                    if entry.align_bottom && h < entry.min_height {
                        for op in &mut a.ops[start..] {
                            *op = op.moved(0.0, entry.min_height - h);
                        }
                    }
                    y += h.max(entry.min_height);
                }
                frames.push((x, bw, y + py));
                x += bw;
                continue;
            }
            for s in &b.sections {
                if let Some(t) = &s.title {
                    let mut text = vec![];
                    if b.panel {
                        // the title as coloured text; the section's lines follow below it
                        let st = Style { size: 8.5, color: b.color.unwrap_or(self.d.color), spacing: 0.5, bold: true, italic: false };
                        y += self.para(&mut text, &[vec![Run { text: t.clone(), bold: true }]], x + px, y + py, bw - 2.0 * px, b.align, st);
                        a.ops.extend(text);
                        y += self.para(&mut a.ops, &s.lines, x + px, y + py, bw - 2.0 * px, b.align, body) + 2.0 * py;
                        continue;
                    }
                    let th = self.para(&mut text, &[vec![Run { text: t.clone(), bold: true }]], x + px, y + 1.5 * MM, bw - 2.0 * px, b.align, bar);
                    let h = bar_h.max(th + 3.0 * MM);
                    a.ops.push(Op::Rect { x, y, w: bw, h, fill: Some(bar_fill), stroke: None, dash: false });
                    if self.d.fill.is_some() {
                        a.ops.push(Op::Rule { x1: x, y1: y + h, x2: x + bw, y2: y + h, color: stroke, width: HAIR });
                    }
                    a.ops.extend(text);
                    y += h;
                }
                y += self.para(&mut a.ops, &s.lines, x + px, y + py, bw - 2.0 * px, b.align, body) + 2.0 * py;
            }
            if let Some(image) = &b.image {
                let image = self.small_picture(image, (bw - 2.0 * px).max(1.0));
                let dx = (bw - 2.0 * px - image.0) * align_fraction(b.align);
                a.ops.extend(image.1.ops.into_iter().map(|op| op.moved(x + px + dx, y)));
                if image.1.h > 0.0 {
                    y += image.1.h + py;
                }
            }
            frames.push((x, bw, y));
            x += bw;
        }
        // every box as tall as the tallest; on a grid, as tall as the tallest of its group
        let all = frames.iter().map(|f| f.2).fold(0.0, f32::max);
        a.h = all;
        let mut under = vec![];
        let mut offset = 0;
        for group in boxes.chunk_by(|_, next| next.joined) {
            let frames = &frames[offset..offset + group.len()];
            offset += group.len();
            let h = if self.d.grid { frames.iter().map(|f| f.2).fold(0.0, f32::max) } else { all };
            for (b, &(x, bw, _)) in group.iter().zip(frames) {
                if b.panel {
                    let fill = b.fill.or(self.d.fill).unwrap_or(SHADE);
                    under.push(Op::Rect { x, y: 0.0, w: bw, h, fill: Some(fill), stroke: None, dash: false });
                    under.push(Op::Rule { x1: x, y1: 0.5, x2: x + bw, y2: 0.5, color: self.d.color, width: 1.0 });
                } else {
                    if let Some(fill) = b.fill {
                        under.push(Op::Rect { x, y: 0.0, w: bw, h, fill: Some(fill), stroke: None, dash: false });
                    }
                    if !b.appearance.borderless {
                        a.ops.push(Op::Rect { x, y: 0.0, w: bw, h, fill: None, stroke: Some((stroke, HAIR)), dash: false });
                    }
                }
            }
            let x = frames[0].0;
            let w = frames.iter().map(|f| f.1).sum();
            let mut y = h;
            for b in group.iter().filter(|b| !b.note.is_empty()) {
                y += 1.5 * MM;
                y += self.para(&mut a.ops, &b.note, x, y, w, Align::Left, Style { color: b.color.unwrap_or(INK), ..self.base() });
            }
            a.h = a.h.max(y);
        }
        // a panel's tint goes under its text
        if !under.is_empty() {
            under.append(&mut a.ops);
            a.ops = under;
        }
        a
    }

    fn col_widths(&self, columns: &[Column], rows: &[Vec<Cell>], totals: &[TotalRow], style: &TableStyle) -> Vec<f32> {
        let px = style.padding_x.unwrap_or(2.0 * MM);
        let head = Style { size: style.header_size.unwrap_or(8.0), color: WHITE, spacing: 0.0, bold: true, italic: false };
        let mut ws: Vec<f32> = vec![0.0; columns.len()];
        let (mut fixed, mut auto, mut shares) = (0.0, 0.0, 0.0);
        for (i, c) in columns.iter().enumerate() {
            match c.width {
                Width::Fixed(f) => {
                    ws[i] = f;
                    fixed += f;
                }
                Width::Percent(p) => {
                    ws[i] = p * self.w;
                    fixed += ws[i];
                }
                Width::Auto => {
                    let mut m = if style.hide_header { 0.0 } else { c.title.split('\n').map(|line| self.text_w(line, head)).fold(0.0, f32::max) };
                    for r in rows {
                        for l in &r[i].lines {
                            m = m.max(l.line.iter().map(|run| self.f.width(&run.text, run.bold, l.size.unwrap_or(self.d.size), 0.0, false)).sum());
                        }
                    }
                    for t in totals {
                        if let Some(v) = t.cells.get(i).and_then(Option::as_ref) {
                            m = m.max(self.f.width(v, t.bold, t.size.unwrap_or(self.d.size), 0.0, false));
                        }
                    }
                    ws[i] = m + 2.0 * px + 0.5;
                    auto += ws[i];
                }
                Width::Share(s) => shares += s,
            }
        }
        // the shared columns get what is left, at least a quarter of the table
        let room = (self.w - fixed - auto).max(if shares > 0.0 { self.w * 0.2 } else { 0.0 });
        if auto > 0.0 && fixed + auto + room > self.w {
            let k = ((self.w - fixed - room) / auto).max(0.1);
            for (i, c) in columns.iter().enumerate() {
                if c.width == Width::Auto {
                    ws[i] *= k;
                }
            }
        }
        let used: f32 = ws.iter().sum();
        for (i, c) in columns.iter().enumerate() {
            if let Width::Share(s) = c.width {
                ws[i] = (self.w - used).max(0.0) * s / shares;
            }
        }
        // no shared column: the fitted ones fill the table, as a browser does
        if shares == 0.0 {
            let sum: f32 = ws.iter().sum();
            if sum > 0.0 {
                ws.iter_mut().for_each(|w| *w *= self.w / sum);
            }
        }
        ws
    }

    fn table(&self, columns: &[Column], rows: &[Vec<Cell>], totals: &[TotalRow], style: &TableStyle, items: &mut Vec<Item>, headers: &mut Vec<Atom>) {
        if columns.is_empty() {
            return;
        }
        let ws = self.col_widths(columns, rows, totals, style);
        let xs: Vec<f32> = ws.iter().scan(0.0, |acc, w| {
            let x = *acc;
            *acc += w;
            Some(x)
        }).collect();
        let px = style.padding_x.unwrap_or(2.0 * MM);
        let py = style.padding_y.unwrap_or(2.0 * MM);
        // the header, drawn again on every page the table continues on
        let (head_fill, bar) = self.bar();
        let head = Style { size: style.header_size.unwrap_or(bar.size), spacing: 0.0, ..bar };
        let grid = self.d.grid;
        let frame = style.grid_color.unwrap_or_else(|| self.frame());
        // a grid: every cell bordered
        let cells = |ops: &mut Vec<Op>, h: f32| {
            for (x, w) in xs.iter().zip(&ws) {
                ops.push(Op::Rect { x: *x, y: 0.0, w: *w, h, fill: None, stroke: Some((frame, HAIR)), dash: false });
            }
        };
        let hi = if style.hide_header {
            None
        } else {
            let hpy = style.padding_y.unwrap_or(1.5 * MM);
            let mut h = Atom { keep_next: true, ..Default::default() };
            let mut text = vec![];
            let mut heights = Vec::new();
            let mut th = self.line_h(head.size);
            for (i, c) in columns.iter().enumerate() {
                let align = c.header_align.or(style.header_align).unwrap_or(if grid { Align::Center } else if c.align == Align::Justify { Align::Left } else { c.align });
                let lines: Vec<Line> = c.title.split('\n').map(|line| vec![Run { text: line.into(), bold: true }]).collect();
                let start = text.len();
                let height = self.para(&mut text, &lines, xs[i] + px, hpy, ws[i] - 2.0 * px, align, head);
                th = th.max(height);
                if style.middle { heights.push((start..text.len(), height)); }
            }
            for (range, height) in heights {
                for op in &mut text[range] {
                    *op = op.moved(0.0, (th - height) / 2.0);
                }
            }
            h.h = th + 2.0 * hpy;
            h.ops.push(Op::Rect { x: 0.0, y: 0.0, w: self.w, h: h.h, fill: Some(head_fill), stroke: None, dash: false });
            if grid {
                cells(&mut h.ops, h.h);
            }
            h.ops.extend(text);
            headers.push(h.clone());
            items.push(Item::Atom(h));
            Some(headers.len() - 1)
        };
        let base = self.base();
        // Give fixed-width figures more room on the left while keeping their right edge.
        let left_pads: Vec<f32> = columns.iter().map(|c| {
            if style.padding_x.is_none() && c.align == Align::Right && matches!(c.width, Width::Fixed(_)) { 1.5 * MM } else { px }
        }).collect();
        let first_body = items.len();
        for row in table_rows(rows, totals) {
            let (index, r) = match row {
                TableRow::Body(index, row) => (index, row),
                TableRow::Total(TotalRow { label, cells, bold, fill, color, size, keep_with_previous, .. }, first_total) => {
                    if *keep_with_previous && items.len() > first_body {
                        if let Some(Item::Atom(previous)) = items.last_mut() {
                            previous.keep_next = true;
                        }
                    }
                    let ink = Style { bold: *bold, color: color.unwrap_or(INK), size: size.unwrap_or(base.size), ..base };
                    let first = cells.iter().position(|c| c.is_some()).unwrap_or(cells.len());
                    let mut a = Atom { header: hi, h: self.line_h(ink.size) + 2.0 * py, ..Default::default() };
                    // the rule above the first total row only; the rows after it follow on
                    if first_total && !grid {
                        a.ops.push(Op::Rule { x1: 0.0, y1: 0.75, x2: self.w, y2: 0.75, color: style.grid_color.unwrap_or(self.d.color), width: 1.5 });
                    }
                    // on a grid the label sits right-aligned beside its sums, the first column left empty
                    let (lx, align) = if grid && first >= 2 { (ws[0], Align::Right) } else { (0.0, Align::Left) };
                    let lw: f32 = if first > 0 { ws[..first].iter().sum::<f32>() - lx } else { self.w };
                    let mut y = py;
                    let mut middles = Vec::new();
                    if first > 0 || cells.iter().all(|c| c.is_none()) {
                        let start = a.ops.len();
                        y += self.para(&mut a.ops, &[vec![Run { text: label.clone(), bold: *bold }]], lx + px, py, lw - 2.0 * px, align, ink);
                        if style.middle { middles.push((start..a.ops.len(), y + py)); }
                    }
                    for (i, v) in cells.iter().enumerate().skip(first) {
                        if let Some(v) = v {
                            let left = left_pads[i];
                            let start = a.ops.len();
                            let height = self.para(&mut a.ops, &[vec![Run { text: v.clone(), bold: *bold }]], xs[i] + left, py, ws[i] - left - px, columns[i].align, ink);
                            y = y.max(py + height);
                            if style.middle { middles.push((start..a.ops.len(), height + 2.0 * py)); }
                        }
                    }
                    a.h = a.h.max(y + py);
                    for (range, height) in middles {
                        for op in &mut a.ops[range] {
                            *op = op.moved(0.0, (a.h - height) / 2.0);
                        }
                    }
                    if let Some(fill) = fill {
                        a.ops.insert(0, Op::Rect { x: 0.0, y: 0.0, w: self.w, h: a.h, fill: Some(*fill), stroke: None, dash: false });
                    }
                    if grid {
                        // the empty first cell, the label's cell, then one cell per column from the first sum
                        let mut spans: Vec<(f32, f32)> = vec![];
                        if first >= cells.len() {
                            spans.push((0.0, self.w));
                        } else {
                            if lx > 0.0 {
                                spans.push((0.0, lx));
                            }
                            if first > 0 {
                                spans.push((lx, lw));
                            }
                            spans.extend(xs.iter().zip(&ws).skip(first).map(|(x, w)| (*x, *w)));
                        }
                        for (sx, sw) in spans {
                            a.ops.push(Op::Rect { x: sx, y: 0.0, w: sw, h: a.h, fill: None, stroke: Some((frame, HAIR)), dash: false });
                        }
                    }
                    items.push(Item::Atom(a));
                    continue;
                }
            };
            let mut a = Atom { header: hi, ..Default::default() };
            let mut bottom: f32 = 0.0;
            let mut middles = Vec::new();
            for (i, (c, cell)) in columns.iter().zip(r).enumerate() {
                let left = left_pads[i];
                let cw = ws[i] - left - px;
                let mut top = py;
                let base = Style { color: c.color.unwrap_or(INK), ..base };
                let op_start = a.ops.len();
                if let Some(code) = &cell.code {
                    let (w, h) = cell_code_size(code);
                    let k = (cw / w).min(1.0);
                    let (w, h) = if matches!(code, crate::barcode::Code::Matrix { .. }) { (w * k, h * k) } else { (w * k, h) };
                    let x = xs[i] + left + match c.align {
                        Align::Left | Align::Justify => 0.0,
                        Align::Center => (cw - w) / 2.0,
                        Align::Right => cw - w,
                    };
                    code_ops(&mut a.ops, code, x, top, w, h);
                    top += h + 0.8 * MM;
                }
                let mut y = top;
                for l in &cell.lines {
                    let st = Style { size: l.size.unwrap_or(base.size), color: l.color.unwrap_or(base.color), ..base };
                    for v in self.wrap(&l.line, st, cw) {
                        self.draw_line(&mut a.ops, &v, xs[i] + left, y, cw, c.align, st);
                        y += self.line_h(st.size);
                    }
                    y += l.space_after.unwrap_or(0.0);
                }
                let mut y = top + (y - top);
                if !cell.bullets.is_empty() {
                    y += 1.0 * MM;
                    let indent = 4.0 * MM;
                    for b in &cell.bullets {
                        let vs = self.wrap(&vec![Run { text: b.clone(), bold: false }], base, cw - indent);
                        a.ops.push(Op::Text { x: xs[i] + left + indent - 3.0 * MM, y: y + self.baseline(base.size), size: base.size, bold: false, color: base.color, spacing: 0.0, italic: false, text: "•".into() });
                        for v in vs {
                            self.draw_line(&mut a.ops, &v, xs[i] + left + indent, y, cw - indent, Align::Left, base);
                            y += self.line_h(base.size);
                        }
                    }
                }
                bottom = bottom.max(y + py);
                if c.middle || style.middle {
                    middles.push((op_start..a.ops.len(), y + py));
                }
            }
            a.h = bottom.max(self.line_h(base.size) + 2.0 * py);
            for (range, height) in middles {
                for op in &mut a.ops[range] {
                    *op = op.moved(0.0, (a.h - height) / 2.0);
                }
            }
            let fills = columns.iter().enumerate().filter_map(|(i, c)| {
                c.row_fill(index).map(|fill| Op::Rect { x: xs[i], y: 0.0, w: ws[i], h: a.h, fill: Some(fill), stroke: None, dash: false })
            });
            a.ops.splice(..0, fills);
            if grid {
                cells(&mut a.ops, a.h);
            } else {
                a.ops.push(Op::Rule { x1: 0.0, y1: a.h - HAIR / 2.0, x2: self.w, y2: a.h - HAIR / 2.0, color: style.grid_color.unwrap_or(RULE), width: HAIR });
            }
            items.push(Item::Atom(a));
        }
    }
}

// ---- pages

const BAND_GAP: f32 = 3.0 * MM;

fn band_space(h: f32) -> f32 {
    if h > 0.0 { h + BAND_GAP } else { 0.0 }
}

fn align_fraction(align: Align) -> f32 {
    match align {
        Align::Left | Align::Justify => 0.0,
        Align::Center => 0.5,
        Align::Right => 1.0,
    }
}

struct PageBands {
    header: Atom,
    skip_first: bool,
    footer: f32,
    header_offset: Option<f32>,
    footer_offset: Option<f32>,
}

impl PageBands {
    fn top(&self, margin: f32) -> f32 {
        band_margin(self.header.h, margin, self.header_offset)
    }

    fn bottom(&self, margin: f32) -> f32 {
        band_margin(self.footer, margin, self.footer_offset)
    }

    fn measure(lay: &mut Lay) -> Result<Self, String> {
        let d = lay.d;
        let text_bytes = d.page_header.iter().flat_map(|h| h.lines.iter().flatten()).map(|run| run.text.len()).sum::<usize>()
            + d.page_footer.as_ref().map_or(0, |f| f.text.len());
        if text_bytes > MAX_CHARS {
            return Err(too_much(format!("{text_bytes} characters in page headers and footers, more than {MAX_CHARS}")));
        }
        let header = d.page_header.as_ref().map(|h| lay.running_header(h)).unwrap_or_default();
        let skip_first = d.page_header.as_ref().is_some_and(|h| h.skip_first);
        // Reserve for the widest possible counters even with a custom font.
        let footer = if d.page_footer.is_some() {
            let digit = ('0'..='9').max_by(|a, b| lay.f.glyph(*a, false, false).2.total_cmp(&lay.f.glyph(*b, false, false).2)).unwrap();
            let counter = digit.to_string().repeat(MAX_PAGES.to_string().len());
            lay.running_footer(&counter, &counter).h
        } else {
            0.0
        };
        let bands = Self {
            header, skip_first, footer,
            header_offset: d.page_header.as_ref().and_then(|h| h.style.offset),
            footer_offset: d.page_footer.as_ref().and_then(|f| f.style.offset),
        };
        let height = if d.page.1 > 0.0 { d.page.1 } else { MAX_PAGE_H };
        if (bands.header.h > 0.0 || footer > 0.0) && height - bands.top(d.margin[0]) - bands.bottom(d.margin[2]) < 1.0 {
            return Err("page.header and page.footer leave no room for the document".into());
        }
        Ok(bands)
    }
}

fn band_margin(height: f32, margin: f32, offset: Option<f32>) -> f32 {
    if height <= 0.0 {
        margin
    } else if let Some(offset) = offset {
        margin.max(offset + band_space(height))
    } else {
        margin + band_space(height)
    }
}

pub(crate) struct PrintBands {
    pub header_svg: Option<String>,
    pub top: f32,
    pub bottom: f32,
    pub footer_visible: bool,
}

/// The browser uses the same header geometry and reserves the same space.
pub(crate) fn print_bands(d: &Doc) -> Result<PrintBands, String> {
    use crate::blocks::{esc, hex};
    use std::fmt::Write;

    let fonts = Fonts::new(d.font.as_ref().map(|f| f.bytes.as_slice()))?;
    let w = (d.page.0 - d.margin[1] - d.margin[3]).max(20.0);
    let mut lay = Lay { f: &fonts, d, w, pics: vec![], pic_of: HashMap::new(), pixels: 0, warnings: vec![] };
    let bands = PageBands::measure(&mut lay)?;
    let h = bands.header.h;
    let header_svg = (h > 0.0).then(|| {
        let mut svg = format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}pt\" height=\"{h}pt\" viewBox=\"0 0 {w} {h}\">");
        for op in &bands.header.ops {
            match op {
                Op::Text { x, y, size, bold, color, text, .. } => {
                    let weight = if *bold { "bold" } else { "normal" };
                    let _ = write!(svg, "<text x=\"{x}\" y=\"{y}\" font-family=\"Arial, Helvetica, sans-serif\" font-size=\"{size}\" font-weight=\"{weight}\" fill=\"{}\" xml:space=\"preserve\">{}</text>", hex(*color), esc(text));
                }
                Op::Rule { x1, y1, x2, y2, color, width } => {
                    let _ = write!(svg, "<line x1=\"{x1}\" y1=\"{y1}\" x2=\"{x2}\" y2=\"{y2}\" stroke=\"{}\" stroke-width=\"{width}\"/>", hex(*color));
                }
                Op::Image { x, y, w, h, .. } => {
                    let logo = &d.page_header.as_ref().unwrap().logo.as_ref().unwrap().img;
                    let url = crate::assets::data_url(&logo.mime, &logo.bytes);
                    let _ = write!(svg, "<image x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" href=\"{url}\"/>");
                }
                Op::Rect { x, y, w, h, fill: Some(color), .. } => {
                    let _ = write!(svg, "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" fill=\"{}\"/>", hex(*color));
                }
                _ => {}
            }
        }
        svg.push_str("</svg>");
        svg
    });
    Ok(PrintBands { header_svg, top: bands.top(d.margin[0]), bottom: bands.bottom(d.margin[2]), footer_visible: bands.footer > 0.0 })
}

struct Pager {
    pages: Vec<Vec<Op>>,
    y: f32,
    top: f32,
    next_top: f32,
    bottom: f32,
    left: f32,
    width: f32,
    fresh: bool,
    /// Drawing commands placed so far (`MAX_OPS`).
    ops: usize,
}

impl Pager {
    fn new_page(&mut self) -> Result<(), String> {
        if self.pages.len() >= MAX_PAGES {
            return Err(format!("the document would have more than {} pages", MAX_PAGES));
        }
        if !self.pages.is_empty() {
            self.top = self.next_top;
        }
        self.pages.push(vec![]);
        self.y = self.top;
        self.fresh = true;
        Ok(())
    }

    fn count(&mut self, n: usize) -> Result<(), String> {
        self.ops += n;
        if self.ops > MAX_OPS {
            return Err(too_many_ops());
        }
        Ok(())
    }

    fn emit(&mut self, a: &Atom, dy: f32) -> Result<(), String> {
        self.count(a.ops.len())?;
        let (left, y) = (self.left, self.y);
        self.pages.last_mut().unwrap().extend(a.ops.iter().map(|o| o.moved(left, y - dy)));
        Ok(())
    }

    fn place(&mut self, a: &Atom, headers: &[Atom]) -> Result<(), String> {
        if !self.fresh && self.y + a.h > self.bottom + 0.01 {
            self.new_page()?;
            self.repeat(a, headers)?;
        }
        if self.y + a.h <= self.bottom + 0.01 {
            self.emit(a, 0.0)?;
            self.y += a.h;
            self.fresh = false;
            return Ok(());
        }
        self.place_tall(a, headers)
    }

    /// Something taller than a page (a box or a row with a long text) goes
    /// across pages, cut between its lines of text where it can be. Each
    /// page draws only what falls on it, clipped to it, so the work grows
    /// with the content, not with content times pages.
    fn place_tall(&mut self, a: &Atom, headers: &[Atom]) -> Result<(), String> {
        // every command's reach, by where it starts
        let mut ext: Vec<(f32, f32, usize)> = a.ops.iter().enumerate().map(|(i, o)| {
            let (t, b) = o.extent();
            (t, b, i)
        }).collect();
        ext.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.2.cmp(&y.2)));
        let (mut next, mut active, mut done) = (0usize, Vec::<usize>::new(), 0.0f32);
        loop {
            let room = self.bottom - self.y;
            if room < 1.0 {
                return Err("a table header leaves no room on the page for its rows".into());
            }
            let last = done + room >= a.h - 0.01;
            let mut end = if last { a.h } else { done + room };
            while next < ext.len() && ext[next].0 < end {
                active.push(next);
                next += 1;
            }
            if !last {
                // a line of text the page end would cut goes to the next page
                // whole, when that leaves at least half the page used
                // (again from where it moved: another line may reach past that)
                loop {
                    let cut = active.iter().map(|k| ext[*k]).filter(|(t, b, i)| matches!(a.ops[*i], Op::Text { .. }) && *t < end && *b > end + 0.01 && *t > done + room / 2.0).map(|e| e.0).fold(end, f32::min);
                    if cut >= end {
                        break;
                    }
                    end = cut;
                }
            }
            let used = end - done;
            // in the order they were made: fills under text
            let mut here: Vec<usize> = active.iter().map(|k| ext[*k]).filter(|(t, b, _)| *t < end && *b > done).map(|e| e.2).collect();
            here.sort_unstable();
            self.count(here.len() + 2)?;
            let (left, y) = (self.left, self.y);
            let page = self.pages.last_mut().unwrap();
            page.push(Op::Clip { x: left - 2.0, y, w: self.width + 4.0, h: used });
            page.extend(here.iter().map(|i| a.ops[*i].moved(left, y - done)));
            page.push(Op::Unclip);
            done = end;
            if last {
                self.y += used;
                self.fresh = false;
                return Ok(());
            }
            active.retain(|k| ext[*k].1 > end);
            self.new_page()?;
            self.repeat(a, headers)?;
        }
    }

    /// A table's header above a row that starts a new page.
    fn repeat(&mut self, a: &Atom, headers: &[Atom]) -> Result<(), String> {
        if let Some(h) = a.header.and_then(|i| headers.get(i)) {
            self.emit(h, 0.0)?;
            self.y += h.h;
        }
        Ok(())
    }
}

fn too_much(what: String) -> String {
    format!("the document is too large to draw: {}; split it into smaller documents", what)
}

fn too_many_ops() -> String {
    too_much(format!("more than {} drawing commands (lines of text, rules, boxes, barcode rectangles)", MAX_OPS))
}

/// Spend the drawing budget for a barcode before constructing any rectangles.
pub(crate) fn charge_barcode(remaining: &mut usize, code: &crate::barcode::Code) -> Result<(), String> {
    *remaining = remaining.checked_sub(crate::barcode::rect_count(code)).ok_or_else(too_many_ops)?;
    Ok(())
}

/// A barcode or QR code as black rectangles in a `w` by `h` box.
fn code_ops(ops: &mut Vec<Op>, code: &crate::barcode::Code, x: f32, y: f32, w: f32, h: f32) {
    for (rx, ry, rw, rh) in crate::barcode::rects(code, w, h) {
        ops.push(Op::Rect { x: x + rx, y: y + ry, w: rw, h: rh, fill: Some([0, 0, 0]), stroke: None, dash: false });
    }
}

fn chars(d: &Doc) -> usize {
    let lines = |ls: &[Line]| -> usize { ls.iter().flatten().map(|r| r.text.len()).sum() };
    let block = |b: &Block| -> usize {
        match b {
            Block::Header { title, lines: ls, .. } => title.len() + lines(ls),
            Block::Boxes(bs) => bs.iter().map(|b| {
                lines(&b.note) + b.sections.iter().map(|s| s.title.as_ref().map(|t| t.len()).unwrap_or(0) + lines(&s.lines)).sum::<usize>()
                    + b.appearance.entries.iter().flatten().map(|entry| lines(&entry.lines)).sum::<usize>()
            }).sum(),
            Block::Text { lines: ls, .. } => lines(ls),
            Block::Table { columns, rows, totals, .. } => {
                columns.iter().map(|c| c.title.len()).sum::<usize>()
                    + rows.iter().flatten().map(|c| c.lines.iter().map(|l| l.line.iter().map(|r| r.text.len()).sum::<usize>()).sum::<usize>()
                        + c.bullets.iter().map(|b| b.len()).sum::<usize>()).sum::<usize>()
                    + totals.iter().map(|t| t.label.len() + t.cells.iter().flatten().map(|c| c.len()).sum::<usize>()).sum::<usize>()
            }
            Block::Terms { title, rows, .. } => title.as_ref().map(|t| t.len()).unwrap_or(0) + rows.iter().map(|(l, v)| l.len() + lines(v)).sum::<usize>(),
            Block::Barcode { text, .. } => text.as_ref().map(|t| t.len()).unwrap_or(0),
            Block::Image { .. } | Block::Spacer(_) | Block::PageBreak => 0,
        }
    };
    d.blocks.iter().chain(&d.bottom).map(block).sum::<usize>() + d.footer.as_ref().map(|f| f.len()).unwrap_or(0)
        + d.page_header.as_ref().map(|h| lines(&h.lines)).unwrap_or(0)
        + d.page_footer.as_ref().map(|f| f.text.len()).unwrap_or(0)
}

fn sum_h(items: &[Item], gap: f32) -> f32 {
    items
        .iter()
        .map(|i| match i {
            Item::Atom(a) => a.h,
            Item::BlockGap => gap,
            Item::Gap(g) => *g,
            Item::Break => 0.0,
        })
        .sum()
}

fn paginate(d: &Doc, width: f32, items: &[Item], bottom_items: &[Item], headers: &[Atom], gap: f32, bands: &PageBands) -> Result<(Pager, bool), String> {
    let [mt, _, mb, ml] = d.margin;
    let roll = d.page.1 <= 0.0;
    // A receipt roll is as long as its content, up to the longest page there is.
    let next_top = bands.top(mt);
    let top = if bands.skip_first { mt } else { next_top };
    let bottom = if bands.footer_offset.is_some() {
        (if roll { MAX_PAGE_H } else { d.page.1 }) - bands.bottom(mb)
    } else {
        (if roll { MAX_PAGE_H } else { d.page.1 }) - mb - band_space(bands.footer)
    };
    let mut pager = Pager { pages: vec![], y: top, top, next_top, bottom, left: ml, width, fresh: true, ops: 0 };
    pager.new_page()?;
    place_all(&mut pager, items, headers, gap)?;
    if bottom_items.is_empty() {
        return Ok((pager, false));
    }
    let flow_page = pager.pages.len() - 1;
    let flow_ops = pager.pages[flow_page].len();
    let h = sum_h(bottom_items, gap);
    if !roll {
        if !pager.fresh && pager.y + gap + h > pager.bottom {
            pager.new_page()?;
        }
        // Pinned to the foot of the page, when it fits on one.
        if h <= pager.bottom - pager.top {
            pager.y = pager.bottom - h;
            pager.fresh = false;
        }
    } else if !pager.fresh {
        pager.y += gap;
    }
    place_all(&mut pager, bottom_items, headers, gap)?;
    // A spacer can leave a page with no drawing, even when it is no longer fresh.
    let orphaned = (flow_page > 0 && flow_ops == 0)
        || (pager.pages.len() > flow_page + 1 && pager.pages[flow_page].len() == flow_ops);
    Ok((pager, orphaned))
}

/// Draws a document as a PDF.
pub fn render(d: &Doc) -> Result<Output, String> {
    // refused before any of it is laid out (bytes of UTF-8, which is at least the characters)
    let n = chars(d);
    if n > MAX_CHARS {
        return Err(too_much(format!("{} characters of text, more than {}", n, MAX_CHARS)));
    }
    let mut remaining = MAX_OPS;
    for b in d.blocks.iter().chain(&d.bottom) {
        match b {
            Block::Barcode { code, .. } => charge_barcode(&mut remaining, code)?,
            Block::Table { rows, .. } => {
                for code in rows.iter().flatten().filter_map(|c| c.code.as_ref()) {
                    charge_barcode(&mut remaining, code)?;
                }
            }
            _ => {}
        }
    }
    let italic = d.blocks.iter().any(|b| matches!(b, Block::Text { style, .. } if style.italic));
    let fonts = Fonts::with_italics(d.font.as_ref().map(|f| f.bytes.as_slice()), italic)?;
    let drawing = draw(d, &fonts)?;
    let bytes = write(&fonts, &drawing.pages, &drawing.heights, &drawing.pics, d.page.0, &d.title)?;
    Ok(Output { bytes, pages: drawing.pages.len(), warnings: drawing.warnings })
}

struct Drawing {
    pages: Vec<Vec<Op>>,
    heights: Vec<f32>,
    pics: Vec<Picture>,
    warnings: Vec<String>,
}

fn draw(d: &Doc, fonts: &Fonts) -> Result<Drawing, String> {
    let (pw, ph) = d.page;
    let [mt, mr, mb, ml] = d.margin;
    let width = (pw - ml - mr).max(20.0);
    let normal_gap = d.gap.unwrap_or(5.0 * MM);
    let mut lay = Lay { f: fonts, d, w: width, pics: vec![], pic_of: HashMap::new(), pixels: 0, warnings: vec![] };
    let bands = PageBands::measure(&mut lay)?;
    let mut items: Vec<Item> = vec![];
    let mut headers: Vec<Atom> = vec![];
    let mut margin_banner = None;
    if d.draft {
        const BANNER_TOP: f32 = 8.0;
        let text = vec![Run { text: DRAFT_TEXT.into(), bold: true }];
        let red = [0xb4, 0x23, 0x18];
        let st = Style { size: 9.0, color: red, spacing: 0.0, bold: true, italic: false };
        let lines = lay.wrap(&text, st, width - 18.0);
        let text_h = lines.len() as f32 * lay.line_h(st.size);
        let h = (text_h + 4.0).max(20.0);
        let banner_room = bands.header_offset.map_or(mt, |offset| mt.min(offset));
        if banner_room >= BANNER_TOP + h + 3.0 {
            let mut ops = vec![Op::Rect { x: ml, y: BANNER_TOP, w: width, h, fill: Some([0xf8, 0xe9, 0xe8]), stroke: Some((red, HAIR)), dash: false }];
            for (i, line) in lines.iter().enumerate() {
                let top = BANNER_TOP + (h - text_h) / 2.0 + i as f32 * lay.line_h(st.size);
                lay.draw_line(&mut ops, line, ml + 9.0, top, width - 18.0, Align::Center, st);
            }
            margin_banner = Some(ops);
        } else {
            let st = Style { size: 10.5, color: [0x5c, 0x44, 0x00], spacing: 0.0, bold: true, italic: false };
            let mut a = Atom::default();
            let th = lay.para(&mut a.ops, &[text], 9.0, 6.0, width - 18.0, Align::Center, st);
            a.h = th + 12.0;
            a.ops.insert(0, Op::Rect { x: 0.75, y: 0.75, w: width - 1.5, h: a.h - 1.5, fill: Some([0xff, 0xf4, 0xce]), stroke: Some(([0xb3, 0x86, 0x00], 1.5)), dash: true });
            items.push(Item::Atom(a));
            items.push(Item::Gap(4.0 * MM));
        }
    }
    let mut last_block = None;
    for b in &d.blocks {
        let text_style = match b {
            Block::Text { style, .. } => Some(style),
            _ => None,
        };
        if let Some(above) = text_style.and_then(|s| s.space_above) {
            if matches!(items.last(), Some(Item::BlockGap | Item::Gap(_))) {
                let gap = items.last_mut().unwrap();
                *gap = Item::Gap(above);
            }
        }
        let start = items.len();
        lay.block(b, &mut items, &mut headers);
        if matches!(b, Block::Table { style, .. } if style.keep_together) {
            let body_height = (if ph > 0.0 { ph } else { MAX_PAGE_H }) - bands.top(mt) - bands.bottom(mb);
            let height = sum_h(&items[start..], 0.0);
            if height > 0.0 && height <= body_height + 0.01 {
                let mut table = Atom { keep_whole: true, ..Default::default() };
                for item in items.drain(start..) {
                    if let Item::Atom(a) = item {
                        table.ops.extend(a.ops.into_iter().map(|op| op.moved(0.0, table.h)));
                        table.h += a.h;
                    }
                }
                items.push(Item::Atom(table));
            }
        }
        if text_style.is_some_and(|style| style.keep_with_previous) {
            if let Some(previous) = last_block {
                if let Some(prev) = items[previous..start].iter_mut().rev().find_map(|item| match item {
                    Item::Atom(a) if !a.ops.is_empty() => Some(a),
                    _ => None,
                }) {
                    prev.keep_block = true;
                }
            }
        }
        if matches!(b, Block::PageBreak) {
            // Only pull content from after the last explicit page break.
            last_block = None;
        } else {
            if items[start..].iter().any(|i| matches!(i, Item::Atom(a) if !a.ops.is_empty())) {
                last_block = Some(start);
            }
            items.push(text_style.and_then(|s| s.space_below).map(Item::Gap).unwrap_or(Item::BlockGap));
        }
    }
    // The bottom blocks keep one gap from the last block in the flow.
    if !d.bottom.is_empty() && matches!(items.last(), Some(Item::BlockGap | Item::Gap(_))) {
        items.pop();
    }
    let mut bottom_items = lay.bottom_blocks(&mut headers, 2.0 * MM);
    let laid: usize = items.iter().chain(&bottom_items).map(|i| if let Item::Atom(a) = i { a.ops.len() } else { 0 }).sum();
    if laid > MAX_OPS {
        return Err(too_many_ops());
    }
    let mut gap = normal_gap;
    let (mut pager, mut orphaned) = paginate(d, width, &items, &bottom_items, &headers, gap, &bands)?;
    if pager.pages.len() > 1 {
        // Reuse the measured blocks. Only the tightest attempt changes box padding.
        for (factor, padding) in [(0.6, None), (0.3, Some(1.5 * MM))] {
            let tighter_bottom = padding.map(|py| lay.bottom_blocks(&mut headers, py));
            let tighter_gap = normal_gap * factor;
            let bottom = tighter_bottom.as_deref().unwrap_or(&bottom_items);
            if let Ok((candidate, candidate_orphaned)) = paginate(d, width, &items, bottom, &headers, tighter_gap, &bands) {
                if candidate.pages.len() < pager.pages.len() {
                    (pager, orphaned, gap) = (candidate, candidate_orphaned, tighter_gap);
                    if let Some(bottom) = tighter_bottom {
                        bottom_items = bottom;
                    }
                    break;
                }
            }
        }
    }
    if let Some(start) = last_block.filter(|_| orphaned) {
        let together = sum_h(&items[start..], gap) + gap + sum_h(&bottom_items, gap);
        if together <= pager.bottom - pager.top {
            items.insert(start, Item::Break);
            if let Ok((joined, false)) = paginate(d, width, &items, &bottom_items, &headers, gap, &bands) {
                pager = joined;
            }
        }
    }

    let roll = ph <= 0.0;
    let n = pager.pages.len();
    // every page of a roll is full length but its last
    let heights: Vec<f32> = (0..n).map(|i| if !roll { ph } else if i + 1 < n { MAX_PAGE_H } else {
        let end = if bands.footer_offset.is_some() { pager.y + bands.bottom(mb) } else { pager.y + mb + band_space(bands.footer) };
        end.clamp(pw, MAX_PAGE_H)
    }).collect();
    if d.draft {
        pager.count(n * (1 + margin_banner.as_ref().map_or(0, Vec::len)))?;
        let mark = "DRAFT";
        let size = 120.0 * (width / fonts.width(mark, true, 120.0, 0.0, false)).min(1.0);
        let x = ml + (width - fonts.width(mark, true, size, 0.0, false)) / 2.0;
        for (page, &h) in pager.pages.iter_mut().zip(&heights) {
            page.insert(0, Op::Text { x, y: h / 2.0 + size / 3.0, size, bold: true, color: [0xf6, 0xe5, 0xe3], spacing: 0.0, italic: false, text: mark.into() });
            if let Some(ops) = &margin_banner {
                page.extend(ops.iter().cloned());
            }
        }
    }
    // footers, now that the page count is known
    if let Some(f) = &d.footer {
        let st = Style { size: 8.0, color: MUTED, spacing: 0.0, bold: false, italic: false };
        for (i, page) in pager.pages.iter_mut().enumerate() {
            let text = f.replace("{pages}", &n.to_string()).replace("{page}", &(i + 1).to_string());
            let w = lay.text_w(&text, st);
            let top = heights[i] - mb + (mb - lay.line_h(8.0)) / 2.0;
            let y = top + lay.baseline(8.0);
            page.push(Op::Text { x: pw - mr - w, y, size: 8.0, bold: false, color: MUTED, spacing: 0.0, italic: false, text });
        }
    }
    if bands.header.h > 0.0 {
        pager.count((n - usize::from(bands.skip_first)) * bands.header.ops.len())?;
        for page in pager.pages.iter_mut().skip(usize::from(bands.skip_first)) {
            page.splice(..0, bands.header.ops.iter().map(|op| op.moved(ml, bands.header_offset.unwrap_or(mt))));
        }
    }
    if bands.footer > 0.0 {
        let pages = n.to_string();
        for (i, h) in heights.iter().enumerate() {
            let footer = lay.running_footer(&(i + 1).to_string(), &pages);
            pager.count(footer.ops.len())?;
            pager.pages[i].extend(footer.ops.into_iter().map(|op| op.moved(ml, h - bands.footer_offset.unwrap_or(mb) - bands.footer)));
        }
    }
    let missing: Vec<char> = fonts.missing.borrow().iter().copied().collect();
    if !missing.is_empty() {
        let list: Vec<String> = missing.iter().take(12).map(|c| format!("U+{:04X}", *c as u32)).collect();
        lay.warnings.push(format!(
            "{} character(s) are not in the document's font and show as empty boxes ({}{}); declare a font asset (kind: font) that has them and name it in style: {{ font: ... }}",
            missing.len(),
            list.join(" "),
            if missing.len() > 12 { " ..." } else { "" }
        ));
    }
    Ok(Drawing { pages: pager.pages, heights, pics: lay.pics, warnings: lay.warnings })
}

fn place_all(pager: &mut Pager, items: &[Item], headers: &[Atom], gap: f32) -> Result<(), String> {
    let mut split_with_heading = None;
    for (i, it) in items.iter().enumerate() {
        match it {
            Item::Break => {
                if !pager.fresh {
                    pager.new_page()?;
                }
            }
            Item::BlockGap | Item::Gap(_) => {
                if !pager.fresh {
                    pager.y += if let Item::Gap(g) = it { *g } else { gap };
                }
            }
            Item::Atom(a) => {
                if a.keep_block {
                    if let Some((next, prefix, body)) = keep_target(items, i, a.h, gap, pager.bottom - pager.top.min(pager.next_top)) {
                        let full = prefix + body.h;
                        let repeated = a.header.map_or(0.0, |header| headers[header].h);
                        let next_room = pager.bottom - pager.next_top - repeated;
                        if pager.y + full > pager.bottom + 0.01 {
                            if !pager.fresh && full <= next_room + 0.01 {
                                pager.new_page()?;
                                pager.repeat(a, headers)?;
                            } else if full > next_room && !body.keep_whole {
                                // If a whole block cannot follow the heading,
                                // keep at least its first line on the same page.
                                let first = body.ops.iter().filter(|op| matches!(op, Op::Text { .. }))
                                    .map(|op| op.extent().1).min_by(f32::total_cmp).unwrap_or(body.h.min(12.0));
                                let needed = prefix + first.min(body.h);
                                if !pager.fresh && needed <= next_room && pager.y + needed > pager.bottom + 0.01 {
                                    pager.new_page()?;
                                    pager.repeat(a, headers)?;
                                }
                                if pager.y + needed <= pager.bottom + 0.01 {
                                    split_with_heading = Some(next);
                                }
                            }
                        }
                    }
                }
                // a heading or table header goes with what follows it
                if a.keep_next && !pager.fresh && split_with_heading.is_none() {
                    if let Some((following, first)) = keep_next_height(&items[i + 1..], gap) {
                        let (repeated, top) = a.header.map_or((0.0, pager.top), |header| (headers[header].h, pager.next_top));
                        let room = pager.bottom - top - repeated;
                        // If the full chain is too tall, keep the original pair when it fits.
                        let next = if a.h + following <= room { following } else { first };
                        if pager.y + a.h + next > pager.bottom && a.h + next <= room {
                            pager.new_page()?;
                            pager.repeat(a, headers)?;
                        }
                    }
                }
                if split_with_heading == Some(i) {
                    split_with_heading = None;
                    if pager.y + a.h > pager.bottom + 0.01 {
                        pager.place_tall(a, headers)?;
                        continue;
                    }
                }
                pager.place(a, headers)?;
            }
        }
    }
    Ok(())
}

/// Follow rows that are attached to the next row. Retain the first row's
/// height so a chain taller than the page can still keep its first pair.
fn keep_next_height(items: &[Item], gap: f32) -> Option<(f32, f32)> {
    let mut first = None;
    let mut height = 0.0;
    for (i, item) in items.iter().enumerate() {
        match item {
            Item::Atom(a) => {
                height += a.h;
                let first = *first.get_or_insert(a.h);
                if a.keep_block {
                    if let Some((_, prefix, body)) = keep_target(items, i, height, gap, f32::INFINITY) {
                        return Some((prefix + body.h, first));
                    }
                }
                if !a.keep_next || a.header.is_none() {
                    return Some((height, first));
                }
            }
            Item::Break => return Some((height, first.unwrap_or(0.0))),
            Item::BlockGap | Item::Gap(_) => {}
        }
    }
    first.map(|first| (height, first))
}

fn keep_target(items: &[Item], i: usize, mut prefix: f32, gap: f32, room: f32) -> Option<(usize, f32, &Atom)> {
    for (j, next) in items.iter().enumerate().skip(i + 1) {
        match next {
            Item::Break => break,
            Item::BlockGap => prefix += gap,
            Item::Gap(h) => prefix += h,
            Item::Atom(a) if a.keep_block || a.keep_next || a.ops.is_empty() => prefix += a.h,
            Item::Atom(a) => return Some((j, prefix, a)),
        }
        if prefix >= room {
            break;
        }
    }
    None
}

// ---- writing the file

fn rgb(c: Rgb) -> (f32, f32, f32) {
    (c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0)
}

struct Refs(i32);

impl Refs {
    fn next(&mut self) -> Ref {
        self.0 += 1;
        Ref::new(self.0)
    }
}

fn write(fonts: &Fonts, pages: &[Vec<Op>], heights: &[f32], pics: &[Picture], pw: f32, title: &str) -> Result<Vec<u8>, String> {
    let mut refs = Refs(0);
    let catalog = refs.next();
    let tree = refs.next();
    let info = refs.next();
    let mut pdf = Pdf::new();
    let mut remap: Vec<subsetter::GlyphRemapper> = (0..fonts.faces.len()).map(|_| subsetter::GlyphRemapper::new()).collect();
    let mut unicode: Vec<BTreeMap<u16, char>> = vec![BTreeMap::new(); fonts.faces.len()];
    let mut used_fonts = BTreeSet::new();
    let mut used_pics = BTreeSet::new();
    let mut streams = vec![];
    for (ops, &ph) in pages.iter().zip(heights) {
        let mut c = Content::new();
        for op in ops {
            match op {
                Op::Rect { x, y, w, h, fill, stroke, dash } => {
                    c.save_state();
                    if let Some(f) = fill {
                        let (r, g, b) = rgb(*f);
                        c.set_fill_rgb(r, g, b);
                    }
                    if let Some((s, lw)) = stroke {
                        let (r, g, b) = rgb(*s);
                        c.set_stroke_rgb(r, g, b);
                        c.set_line_width(*lw);
                        if *dash {
                            c.set_dash_pattern([4.0, 3.0], 0.0);
                        }
                    }
                    c.rect(*x, ph - y - h, *w, *h);
                    match (fill.is_some(), stroke.is_some()) {
                        (true, true) => c.fill_nonzero_and_stroke(),
                        (true, false) => c.fill_nonzero(),
                        _ => c.stroke(),
                    };
                    c.restore_state();
                }
                Op::Rule { x1, y1, x2, y2, color, width } => {
                    let (r, g, b) = rgb(*color);
                    c.save_state();
                    c.set_stroke_rgb(r, g, b);
                    c.set_line_width(*width);
                    c.move_to(*x1, ph - y1);
                    c.line_to(*x2, ph - y2);
                    c.stroke();
                    c.restore_state();
                }
                Op::Image { idx, x, y, w, h } => {
                    used_pics.insert(*idx);
                    c.save_state();
                    c.transform([*w, 0.0, 0.0, *h, *x, ph - y - h]);
                    c.x_object(Name(format!("Im{}", idx).as_bytes()));
                    c.restore_state();
                }
                Op::Clip { x, y, w, h } => {
                    c.save_state();
                    c.rect(*x, ph - y - h, *w, *h);
                    c.clip_nonzero();
                    c.end_path();
                }
                Op::Unclip => {
                    c.restore_state();
                }
                Op::Text { x, y, size, bold, color, spacing, italic, text } => {
                    let (r, g, b) = rgb(*color);
                    c.save_state();
                    c.set_fill_rgb(r, g, b);
                    c.set_stroke_rgb(r, g, b);
                    c.begin_text();
                    if *spacing != 0.0 {
                        c.set_char_spacing(*spacing);
                    }
                    c.set_text_matrix([1.0, 0.0, 0.0, 1.0, *x, ph - y]);
                    // runs of glyphs in one face
                    let mut run: Vec<u8> = vec![];
                    let mut face: Option<(usize, bool)> = None;
                    let positioned = *italic && fonts.custom;
                    let mut next_x = *x;
                    let mut run_x = *x;
                    let flush = |c: &mut Content, run: &mut Vec<u8>, face: Option<(usize, bool)>, run_x| {
                        if let Some((i, fake)) = face {
                            if !run.is_empty() {
                                if positioned {
                                    c.set_text_matrix([1.0, 0.0, if i == 2 { 0.21 } else { 0.0 }, 1.0, run_x, ph - y]);
                                }
                                c.set_font(Name(format!("F{}", i).as_bytes()), *size);
                                c.set_text_rendering_mode(if fake { TextRenderingMode::FillStroke } else { TextRenderingMode::Fill });
                                if fake {
                                    c.set_line_width(size * 0.035);
                                }
                                c.show(Str(run));
                                run.clear();
                            }
                        }
                    };
                    for ch in text.chars().filter(|c| !c.is_control()) {
                        let (i, gid, advance) = fonts.glyph(ch, *bold, *italic);
                        let fake = *bold && fonts.custom && i == 2;
                        if face != Some((i, fake)) {
                            flush(&mut c, &mut run, face, run_x);
                            face = Some((i, fake));
                            run_x = next_x;
                        }
                        next_x += advance * size + spacing;
                        used_fonts.insert(i);
                        let new = remap[i].remap(gid);
                        // the empty box stands for every character no font has: it
                        // reads as U+FFFD, not as the first of them
                        unicode[i].entry(new).or_insert(if gid == 0 { '\u{fffd}' } else if ch == '\t' || ch == '\u{a0}' { ' ' } else { ch });
                        run.extend_from_slice(&new.to_be_bytes());
                    }
                    flush(&mut c, &mut run, face, run_x);
                    c.end_text();
                    c.restore_state();
                }
            }
        }
        streams.push(deflate(&c.finish()));
    }
    // fonts
    let mut font_refs = BTreeMap::new();
    for &i in &used_fonts {
        let face = &fonts.faces[i];
        let t0 = refs.next();
        let cid = refs.next();
        let desc = refs.next();
        let file = refs.next();
        let cmap_ref = refs.next();
        font_refs.insert(i, t0);
        let sub = subsetter::subset(fonts.data[i], 0, &remap[i]).map_err(|e| format!("the font could not be embedded: {}", e))?;
        let ps = face
            .names()
            .into_iter()
            .find(|n| n.name_id == ttf_parser::name_id::POST_SCRIPT_NAME && n.is_unicode())
            .and_then(|n| n.to_string())
            .unwrap_or_else(|| ["KeelsonSans-Regular", "KeelsonSans-Bold", "Font"][i.min(2)].to_string());
        let ps: String = ps.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(60).collect();
        let tag: String = {
            use sha2::Digest;
            let h = sha2::Sha256::digest(remap[i].remapped_gids().flat_map(|g| g.to_be_bytes()).collect::<Vec<_>>());
            h.iter().take(6).map(|b| (b'A' + b % 26) as char).collect()
        };
        let base = format!("{}+{}", tag, ps);
        let cff = face.tables().cff.is_some();
        pdf.type0_font(t0).base_font(Name(base.as_bytes())).encoding_predefined(Name(b"Identity-H")).descendant_font(cid).to_unicode(cmap_ref);
        let em = face.units_per_em() as f32;
        let widths: Vec<f32> = remap[i].remapped_gids().map(|g| fonts.advance(i, g) * 1000.0).collect();
        let mut cf = pdf.cid_font(cid);
        cf.subtype(if cff { CidFontType::Type0 } else { CidFontType::Type2 });
        cf.base_font(Name(base.as_bytes()));
        cf.system_info(SystemInfo { registry: Str(b"Adobe"), ordering: Str(b"Identity"), supplement: 0 });
        cf.font_descriptor(desc);
        cf.default_width(0.0);
        cf.widths().consecutive(0, widths);
        if !cff {
            cf.cid_to_gid_map_predefined(Name(b"Identity"));
        }
        cf.finish();
        let bb = face.global_bounding_box();
        let s = |v: i16| v as f32 * 1000.0 / em;
        let mut fd = pdf.font_descriptor(desc);
        let italic = i >= 2 + usize::from(fonts.custom);
        fd.name(Name(base.as_bytes()))
            .flags(if italic { FontFlags::NON_SYMBOLIC | FontFlags::ITALIC } else { FontFlags::NON_SYMBOLIC })
            .bbox(Rect::new(s(bb.x_min), s(bb.y_min), s(bb.x_max), s(bb.y_max)))
            .italic_angle(if italic { face.italic_angle() } else { 0.0 })
            .ascent(s(face.ascender()))
            .descent(s(face.descender()))
            .cap_height(s(face.capital_height().unwrap_or(face.ascender())))
            .stem_v(80.0);
        if cff {
            fd.font_file3(file);
        } else {
            fd.font_file2(file);
        }
        fd.finish();
        let packed = deflate(&sub);
        let mut st = pdf.stream(file, &packed);
        st.filter(Filter::FlateDecode);
        if cff {
            st.pair(Name(b"Subtype"), Name(b"OpenType"));
        } else {
            st.pair(Name(b"Length1"), sub.len() as i32);
        }
        st.finish();
        let mut cmap = UnicodeCmap::new(Name(b"Custom"), SystemInfo { registry: Str(b"Adobe"), ordering: Str(b"UCS"), supplement: 0 });
        for (g, ch) in &unicode[i] {
            cmap.pair(*g, *ch);
        }
        let cmap_data = cmap.finish();
        pdf.cmap(cmap_ref, &cmap_data);
    }
    // images
    let mut pic_refs = BTreeMap::new();
    for &i in &used_pics {
        let p = &pics[i];
        let id = refs.next();
        pic_refs.insert(i, id);
        match &p.kind {
            PicKind::Jpeg { data, comps } => {
                let mut im = pdf.image_xobject(id, data);
                im.filter(Filter::DctDecode);
                im.width(p.w as i32).height(p.h as i32).bits_per_component(8);
                match comps {
                    1 => im.color_space().device_gray(),
                    4 => {
                        im.decode([1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0]);
                        im.color_space().device_cmyk()
                    }
                    _ => im.color_space().device_rgb(),
                }
                im.finish();
            }
            PicKind::Raw { data, gray, alpha } => {
                let mask = alpha.as_ref().map(|_| refs.next());
                let mut im = pdf.image_xobject(id, data);
                im.filter(Filter::FlateDecode);
                im.decode_parms().predictor(Predictor::PngOptimum).colors(if *gray { 1 } else { 3 }).bits_per_component(8).columns(p.w as i32);
                im.width(p.w as i32).height(p.h as i32).bits_per_component(8);
                if *gray {
                    im.color_space().device_gray();
                } else {
                    im.color_space().device_rgb();
                }
                if let Some(m) = mask {
                    im.s_mask(m);
                }
                im.finish();
                if let (Some(m), Some(a)) = (mask, alpha) {
                    let mut sm = pdf.image_xobject(m, a);
                    sm.filter(Filter::FlateDecode);
                    sm.decode_parms().predictor(Predictor::PngOptimum).colors(1).bits_per_component(8).columns(p.w as i32);
                    sm.width(p.w as i32).height(p.h as i32).bits_per_component(8);
                    sm.color_space().device_gray();
                    sm.finish();
                }
            }
        }
    }
    // pages
    let page_refs: Vec<(Ref, Ref)> = streams.iter().map(|_| (refs.next(), refs.next())).collect();
    pdf.catalog(catalog).pages(tree);
    pdf.pages(tree).kids(page_refs.iter().map(|p| p.0)).count(page_refs.len() as i32);
    for (((page, content), data), &ph) in page_refs.iter().zip(&streams).zip(heights) {
        let mut pg = pdf.page(*page);
        pg.media_box(Rect::new(0.0, 0.0, pw, ph)).parent(tree).contents(*content);
        let mut res = pg.resources();
        let mut fs = res.fonts();
        for (i, r) in &font_refs {
            fs.pair(Name(format!("F{}", i).as_bytes()), *r);
        }
        fs.finish();
        let mut xs = res.x_objects();
        for (i, r) in &pic_refs {
            xs.pair(Name(format!("Im{}", i).as_bytes()), *r);
        }
        xs.finish();
        res.finish();
        pg.finish();
        pdf.stream(*content, data).filter(Filter::FlateDecode);
    }
    pdf.document_info(info).title(TextStr(title)).producer(TextStr("Keelson"));
    Ok(pdf.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blocks::{page_size, Section};
    use crate::documents::Embeds;
    use serde_json::json;

    fn doc(blocks: Vec<Block>) -> Doc {
        Doc { title: "T".into(), page: page_size("A4"), margin: [40.0; 4], footer: Some("Page {page} of {pages}".into()), page_header: None, page_footer: None, color: [0x1d, 0x35, 0x57], fill: None, grid: false, leading: 1.4, gap: None, size: 9.5, font: None, blocks, bottom: vec![], draft: false }
    }

    fn text(s: &str) -> Block {
        Block::Text { lines: vec![vec![Run { text: s.into(), bold: false }]], size: None, align: Align::Left, color: None, style: Default::default() }
    }

    #[test]
    fn offset_bands_leave_the_body_margins_available() {
        let def = json!({
            "page": {
                "margin": "31mm 21mm 22mm",
                "header": {
                    "logo": {"asset": "test", "height": "10mm"}, "text": "**Running title** | Reference",
                    "size": 8, "color": "#888", "bold_color": "#1b4f8a", "rule": true,
                    "rule_color": "#1b4f8a", "rule_gap": "1mm", "offset": "12mm"
                },
                "footer": {
                    "text": "Page {page} of {pages}", "size": 8, "color": "#888", "rule": true,
                    "rule_color": "#1b4f8a", "rule_gap": "0.6mm", "offset": "12.7mm"
                }
            },
            "style": {"leading": 1.19},
            "layout": [
                {"text": {"text": "Heading", "space_above": "8mm", "space_below": "4mm", "rule_color": "#1b4f8a", "keep_with_next": true}},
                {"text": "Body"}
            ]
        });
        let mut embeds = Embeds::default();
        embeds.assets.insert("test".into(), ("image/png".into(),
            std::sync::Arc::new(include_bytes!("../../keelson/tests-fixtures/logo.png").to_vec())));
        let doc = crate::blocks::resolve(&def, &json!({}), &embeds, false).unwrap();
        let fonts = Fonts::new(None).unwrap();
        let drawing = draw(&doc, &fonts).unwrap();
        let page = &drawing.pages[0];
        let blue = [0x1b, 0x4f, 0x8a];
        let close = |a: f32, b: f32| assert!((a - b).abs() < 0.02, "{a} != {b}");
        let Some(Op::Image { y, .. }) = page.iter().find(|op| matches!(op, Op::Image { .. })) else { panic!("missing logo") };
        close(*y, 12.0 * MM);
        let rules: Vec<_> = page.iter().filter_map(|op| match op {
            Op::Rule { y1, color, .. } if *color == blue => Some(*y1),
            _ => None,
        }).collect();
        assert_eq!(rules.len(), 3);
        close(rules[0], 23.0 * MM);
        close(rules[1], 31.0 * MM + doc.size * doc.leading);
        close(doc.page.1 - rules[2], 13.3 * MM + 8.0 * doc.leading + HAIR / 2.0);
        let find = |needle| page.iter().find(|op| matches!(op, Op::Text { text, .. } if text.trim_end() == needle))
            .unwrap_or_else(|| panic!("missing text: {needle}"));
        assert!(matches!(find("Running title"), Op::Text { size: 8.0, color, bold: true, .. } if *color == blue));
        assert!(matches!(find("Page 1 of 1"), Op::Text { size: 8.0, color: [0x88, 0x88, 0x88], .. }));
        let (Op::Text { y: heading, .. }, Op::Text { y: body, .. }) = (find("Heading"), find("Body")) else { unreachable!() };
        close(body - heading, doc.size * doc.leading + HAIR / 2.0 + 4.0 * MM);
    }

    #[test]
    fn attached_total_follows_its_last_row_to_the_next_page() {
        let def = json!({
            "page": {"size": "A5", "margin": "12pt"},
            "style": {"gap": "0mm", "grid": true},
            "layout": [{"spacer": "500pt"}, {"table": {
                "rows": "lines", "columns": [
                    {"title": "Work", "value": "item"},
                    {"title": "Amount", "value": "amount", "money": "accounting"}
                ],
                "total": {"label": "Total", "sums": {"amount": "sum"}, "prefix": "{currency}", "size": 11, "keep_with_previous": true}
            }}]
        });
        let data = json!({"record": {"currency": "EX"}, "lines": [{"item": "First", "amount": 5}, {"item": "Last", "amount": -10}]});
        let doc = crate::blocks::resolve(&def, &data, &Embeds::default(), false).unwrap();
        let drawing = draw(&doc, &Fonts::new(None).unwrap()).unwrap();
        let [first, second] = drawing.pages.as_slice() else { panic!("expected two pages") };
        assert!(first.iter().any(|op| matches!(op, Op::Text { text, .. } if text == "First")));
        assert!(!first.iter().any(|op| matches!(op, Op::Text { text, .. } if text == "Last")));
        for label in ["Work", "Last", "Total"] {
            assert!(second.iter().any(|op| matches!(op, Op::Text { text, .. } if text == label)), "missing {label}");
        }
        assert!(second.iter().any(|op| matches!(op, Op::Text { size: 11.0, text, .. } if text == "(EX 5.00)")));
        assert!(!second.iter().any(|op| matches!(op, Op::Clip { .. })));
    }

    #[test]
    fn note_keeps_the_total_and_its_attached_row_on_the_same_page() {
        let mut def = json!({
            "page": {"size": "A5", "margin": "12pt"},
            "style": {"gap": "8pt", "grid": true},
            "layout": [
                {"spacer": "461pt"},
                {"table": {
                    "rows": "lines", "columns": [
                        {"title": "Work", "value": "item"}, {"title": "Amount", "value": "amount"}
                    ],
                    "total": {"label": "Total", "sums": {"amount": "sum"}, "size": 11, "keep_with_previous": true}
                }},
                {"text": {"text": ["Fees exclude tax.", "Changes are billed separately."], "size": 9}}
            ]
        });
        let data = json!({"lines": [{"item": "First", "amount": 5}, {"item": "Last", "amount": 10}]});
        let fonts = Fonts::new(None).unwrap();
        for keep in [false, true] {
            def["layout"][2]["text"]["keep_with_previous"] = json!(keep);
            let doc = crate::blocks::resolve(&def, &data, &Embeds::default(), false).unwrap();
            let drawing = draw(&doc, &fonts).unwrap();
            assert_eq!(drawing.pages.len(), 2);
            let on = |label| drawing.pages.iter().position(|page| page.iter().any(|op| matches!(op, Op::Text { text, .. } if text == label)));
            assert_eq!(on("First"), Some(0));
            assert_eq!(on("Last"), Some(usize::from(keep)));
            assert_eq!(on("Total"), on("Last"));
            assert_eq!(on("Changes are billed separately."), Some(1));
            assert_eq!(on("Fees exclude tax."), Some(1));
            for page in &drawing.pages {
                assert!(page.iter().any(|op| matches!(op, Op::Text { text, .. } if text == "Work")) || !keep);
                assert!(!page.iter().any(|op| matches!(op, Op::Clip { .. })));
            }
        }
    }

    #[test]
    fn keep_together_uses_the_next_page_for_short_tables_and_repeats_headers_for_tall_ones() {
        let mut def = json!({
            "page": {"size": "A5", "margin": "12pt"},
            "style": {"gap": "0mm", "size": 10},
            "layout": [
                {"spacer": "518pt"},
                {"table": {
                    "rows": "lines", "padding_y": "4pt",
                    "columns": [{"title": "Phase", "value": "item"}]
                }}
            ]
        });
        let fonts = Fonts::new(None).unwrap();
        for (keep, count, first_page) in [(false, 5, 0), (true, 5, 1), (true, 40, 0)] {
            def["layout"][1]["table"]["keep_together"] = json!(keep);
            let lines: Vec<_> = (1..=count).map(|n| json!({"item": format!("Phase {n:02}")})).collect();
            let doc = crate::blocks::resolve(&def, &json!({"lines": lines}), &Embeds::default(), false).unwrap();
            let drawing = draw(&doc, &fonts).unwrap();
            let has = |page: &[Op], label: &str| page.iter().any(|op| matches!(op, Op::Text { text, .. } if text == label));
            assert!(has(&drawing.pages[first_page], "Phase 01"));
            assert_eq!(has(&drawing.pages[0], "Phase 01"), first_page == 0);
            assert!(has(drawing.pages.last().unwrap(), &format!("Phase {count:02}")));
            for page in &drawing.pages[first_page..] {
                assert!(has(page, "Phase"));
                assert!(!page.iter().any(|op| matches!(op, Op::Clip { .. })));
            }
        }
    }

    #[test]
    fn layout_options_running_bands_reserve_page_space() {
        let mut def = json!({
            "page": {
                "size": "A5", "margin": "12pt",
                "header": { "logo": {"asset": "test", "height": "20pt"}, "text": "**Running title**", "rule": true, "skip_first": true },
                "footer": { "text": "Page {page} of {pages}", "align": "center", "rule": true },
            },
            "layout": [
                {"text": "Cover page"}, "page_break",
                {"table": {"rows": "lines", "header_align": "right", "columns": [{"title":"Running table","value":"item"}]}},
            ]
        });
        let mut embeds = Embeds::default();
        embeds.assets.insert("test".into(), ("image/png".into(),
            std::sync::Arc::new(include_bytes!("../../keelson/tests-fixtures/logo.png").to_vec())));
        let lines: Vec<_> = (1..=70).map(|n| json!({"item": format!("Row {n:03}")})).collect();
        let data = json!({"lines": lines});
        let fonts = Fonts::new(None).unwrap();
        for skip in [true, false] {
            def["page"]["header"]["skip_first"] = json!(skip);
            let doc = crate::blocks::resolve(&def, &data, &embeds, false).unwrap();
            let drawing = draw(&doc, &fonts).unwrap();
            assert!(drawing.pages.len() > 3);
            let mut seen = Vec::new();
            for (index, page) in drawing.pages.iter().enumerate() {
                let with_header = !skip || index != 0;
                let footer = format!("Page {} of {}", index + 1, drawing.pages.len());
                let find = |needle| page.iter().find(|op| matches!(op, Op::Text { text, .. } if text == needle));
                assert_eq!(find("Running title").is_some(), with_header);
                assert_eq!(page.iter().filter(|op| matches!(op, Op::Image { h, .. } if (*h - 20.0).abs() < 0.01)).count(), usize::from(with_header));
                assert_eq!(page.iter().filter(|op| matches!(op, Op::Rule { color, .. } if *color == [0x80; 3])).count(), 1 + usize::from(with_header));
                let Some(Op::Text { x, y: footer_y, .. }) = find(&footer) else { panic!("missing footer {footer}") };
                assert!((*x + fonts.width(&footer, false, 8.0, 0.0, false) / 2.0 - doc.page.0 / 2.0).abs() < 0.01);
                if index > 0 {
                    let Some(Op::Text { x, y: table_y, .. }) = find("Running table") else { panic!("missing table header") };
                    let Some(Op::Text { y: header_y, .. }) = find("Running title") else { panic!("missing running title") };
                    assert!(*x > doc.page.0 / 2.0);
                    assert!(header_y < table_y && table_y < footer_y);
                    for op in page {
                        if let Op::Text { y, text, .. } = op {
                            if text.starts_with("Row ") {
                                assert!(table_y < y && y < footer_y);
                                seen.push(text.clone());
                            }
                        }
                    }
                }
            }
            assert_eq!(seen, (1..=70).map(|n| format!("Row {n:03}")).collect::<Vec<_>>());
        }
    }

    #[test]
    fn layout_options_draw_the_requested_table_styles_and_totals() {
        let def = json!({"style": {"grid": true}, "layout": [
            {"table": {
                "rows": [["Middle", ["Tall", {"text": "Small", "size": 6, "color": "#136"}]], ["Other", "Second"]],
                "columns": [{"fill":"#abc", "alternate_fill":"#def", "valign":"middle", "color":"#234"}, {"width":2}],
                "header":false, "grid_color":"#567", "padding_y":"8pt",
            }},
            {"table":{
                "rows":"lines",
                "columns":[{"title":"Work", "value":"item"}, {"title":"Net", "value":"net", "money":"accounting"}],
                "total": {"label":"{group} subtotal", "group":"group", "placement":"after_group", "sums":{"net":"sum"}, "fill":"#789", "color":"#fff"},
            }}
        ]});
        let data = json!({"record": {}, "lines":[{"item":"Credit", "net":-5, "group":"Work"},{"item":"Adjustment","net":-10}]});
        let doc = crate::blocks::resolve(&def, &data, &Embeds::default(), false).unwrap();
        let fonts = Fonts::new(None).unwrap();
        let drawing = draw(&doc, &fonts).unwrap();
        assert_eq!(drawing.pages.len(), 1);
        let page = &drawing.pages[0];
        let text = |word| page.iter().enumerate().find(|(_, op)| matches!(op, Op::Text { text, .. } if text == word))
            .unwrap_or_else(|| panic!("missing {word}"));
        let (_, Op::Text { y: middle, color, .. }) = text("Middle") else { unreachable!() };
        let (_, Op::Text { y: tall, .. }) = text("Tall") else { unreachable!() };
        let (_, Op::Text { y: small, size, color: small_color, .. }) = text("Small") else { unreachable!() };
        assert!(tall < middle && middle < small);
        assert_eq!(*color, [0x22, 0x33, 0x44]);
        assert_eq!((*size, *small_color), (6.0, [0x11, 0x33, 0x66]));
        for expected in [[0xaa, 0xbb, 0xcc], [0xdd, 0xee, 0xff], [0x77, 0x88, 0x99]] {
            assert!(page.iter().any(|op| matches!(op, Op::Rect { fill: Some(c), .. } if *c == expected)));
        }
        assert!(page.iter().any(|op| matches!(op, Op::Rect { stroke: Some((c, _)), h, .. }
            if *c == [0x55, 0x66, 0x77] && (*h - (16.0 + (doc.size + 6.0) * doc.leading)).abs() < 0.01)));
        let (subtotal, Op::Text { color: total_color, .. }) = text("Work subtotal") else { unreachable!() };
        assert_eq!(*total_color, WHITE);
        assert!(text("Credit").0 < subtotal && subtotal < text("Adjustment").0);
        assert_eq!(page.iter().filter(|op| matches!(op, Op::Text { text, .. } if text == "(5.00)")).count(), 2);
    }

    #[test]
    fn layout_options_justify_only_wrapped_lines_and_keep_headings() {
        let def = json!({"page": {"size":"A5","margin":"12pt","footer":{"text":"Page {page} of {pages}"}},
            "style":{"gap":"3mm"}, "layout": [
                {"text":"Cover"}, {"spacer":"495pt"},
                {"text":{"text":"Project approval","size":18,"keep_with_next":true}},
                {"text":{"text":"{missing}","list":"bullet","italic":true}},
                {"text":"Send the signed copy"},
            ]});
        let doc = crate::blocks::resolve(&def, &json!({}), &Embeds::default(), false).unwrap();
        let fonts = Fonts::new(None).unwrap();
        let drawing = draw(&doc, &fonts).unwrap();
        let contains = |i: usize, s| drawing.pages[i].iter().any(|op| matches!(op, Op::Text {text, ..} if text == s));
        assert_eq!(drawing.pages.len(), 2);
        assert!(!contains(0, "Project approval"));
        assert!(contains(1, "Project approval") && contains(1, "Send the signed copy"));

        let lay = Lay { f: &fonts, d: &doc, w: 100.0, pics: vec![], pic_of: HashMap::new(), pixels: 0, warnings: vec![] };
        let line = vec![Run { text: "Several words sit here, with a short last line".into(), bold: false }];
        let style = lay.base();
        let wrapped = lay.wrap(&line, style, lay.w);
        assert!(wrapped.len() > 1);
        for v in &wrapped {
            let mut left = Vec::new();
            let mut justified = Vec::new();
            lay.draw_line(&mut left, v, 0.0, 0.0, lay.w, Align::Left, style);
            lay.draw_line(&mut justified, v, 0.0, 0.0, lay.w, Align::Justify, style);
            let right = |ops: &[Op]| match ops.last().unwrap() {
                Op::Text { x, size, bold, text, .. } => x + fonts.width(text, *bold, *size, 0.0, false),
                _ => unreachable!(),
            };
            if v.last {
                assert_eq!(right(&left), right(&justified));
            } else {
                assert!(right(&left) < right(&justified) && (right(&justified) - lay.w).abs() < 0.01);
            }
        }
    }

    #[test]
    fn a_short_document_is_one_valid_page() {
        let out = render(&doc(vec![text("Hello Q-2026-0001"), Block::Boxes(vec![BoxDef { share: 1.0, sections: vec![Section { title: Some("ADDRESS".into()), lines: vec![] }], align: Align::Left, joined: false, panel: false, note: vec![], fill: None, color: None, image: None, appearance: Default::default() }])])).unwrap();
        assert!(out.bytes.starts_with(b"%PDF-1.7") && out.bytes.ends_with(b"%%EOF\n") || out.bytes.ends_with(b"%%EOF"));
        assert_eq!(out.pages, 1);
        assert!(out.warnings.is_empty());
        assert!(out.bytes.len() < 30_000, "{} bytes", out.bytes.len());
        // deterministic
        assert_eq!(render(&doc(vec![text("Hello Q-2026-0001")])).unwrap().bytes, render(&doc(vec![text("Hello Q-2026-0001")])).unwrap().bytes);
    }

    #[test]
    fn creates_review_barcode_budget_is_checked_before_layout() {
        // A synthetic resolved code, with a font that would stop layout if
        // rendering reached it. No barcode rectangles are laid out.
        let code = crate::barcode::Code::Bars([true, false].repeat(MAX_OPS + 1));
        let mut d = doc(vec![Block::Barcode { code, width: 80.0, height: 30.0, align: Align::Left, text: None }]);
        d.font = Some(crate::blocks::Img { name: "invalid".into(), mime: "font/ttf".into(), bytes: std::sync::Arc::new(vec![]), placeholder: None });
        let error = render(&d).err().unwrap();
        assert!(error.contains("too large to draw") && error.contains("drawing commands"), "{error}");
    }

    #[test]
    fn long_text_wraps_and_breaks_pages() {
        let f = Fonts::new(None).unwrap();
        let d = doc(vec![]);
        let lay = Lay { f: &f, d: &d, w: 100.0, pics: vec![], pic_of: HashMap::new(), pixels: 0, warnings: vec![] };
        let st = Style { size: 10.0, color: INK, spacing: 0.0, bold: false, italic: false };
        let v = lay.wrap(&vec![Run { text: "one two three four five six seven eight nine ten".into(), bold: false }], st, 100.0);
        assert!(v.len() > 2 && v.iter().all(|l| l.w <= 100.01), "{}", v.len());
        let v = lay.wrap(&vec![Run { text: "x".repeat(200), bold: false }], st, 100.0);
        assert!(v.len() > 5 && v.iter().all(|l| l.w <= 100.01));
        let out = render(&doc((0..200).map(|i| text(&format!("line {}", i))).collect())).unwrap();
        assert!(out.pages > 3, "{}", out.pages);
    }

    #[test]
    fn missing_letters_are_reported_not_questioned() {
        let out = render(&doc(vec![text("报价 abc")])).unwrap();
        assert_eq!(out.warnings.len(), 1, "{:?}", out.warnings);
        assert!(out.warnings[0].contains("U+62A5"), "{:?}", out.warnings);
    }

    /// Samples as a PDF reader sees them: inflated, the PNG predictors undone.
    fn unpredict(data: &[u8], w: usize, comps: usize) -> Vec<u8> {
        let z = miniz_oxide::inflate::decompress_to_vec_zlib(data).unwrap();
        let stride = w * comps;
        assert_eq!(z.len() % (stride + 1), 0);
        let mut out: Vec<u8> = vec![];
        for (y, row) in z.chunks(stride + 1).enumerate() {
            for x in 0..stride {
                let a = if x >= comps { out[y * stride + x - comps] } else { 0 };
                let up = if y > 0 { out[(y - 1) * stride + x] } else { 0 };
                let c = if y > 0 && x >= comps { out[(y - 1) * stride + x - comps] } else { 0 };
                out.push(row[1 + x].wrapping_add(png_pred(row[0], a, up, c)));
            }
        }
        out
    }

    fn lines_box(n: usize) -> Block {
        let lines = (0..n).map(|i| vec![Run { text: format!("w{}", i), bold: false }]).collect();
        Block::Boxes(vec![BoxDef { share: 1.0, sections: vec![Section { title: Some("NOTES".into()), lines }], align: Align::Left, joined: false, panel: false, note: vec![], fill: None, color: None, image: None, appearance: Default::default() }])
    }

    #[test]
    fn a_box_taller_than_a_page_draws_each_page_once() {
        // 40,000 lines in one box: each page draws only its own lines (was
        // every line on every page: 66 s, 3 GB and a 228 MB PDF)
        let out = render(&doc(vec![lines_box(40_000)])).unwrap();
        assert!(out.pages > 600 && out.pages < 800, "{}", out.pages);
        assert!(out.bytes.len() < 2_000_000, "{} bytes", out.bytes.len());
        // each line is drawn once, whole, on one page: never cut by the page end
        let f = Fonts::new(None).unwrap();
        let d = doc(vec![]);
        let mut lay = Lay { f: &f, d: &d, w: 500.0, pics: vec![], pic_of: HashMap::new(), pixels: 0, warnings: vec![] };
        let (mut items, mut headers) = (vec![], vec![]);
        lay.block(&lines_box(120), &mut items, &mut headers);
        let mut pager = Pager { pages: vec![], y: 40.0, top: 40.0, next_top: 40.0, bottom: 800.0, left: 40.0, width: 500.0, fresh: true, ops: 0 };
        pager.new_page().unwrap();
        place_all(&mut pager, &items, &headers, 5.0 * MM).unwrap();
        assert_eq!(pager.pages.len(), 3);
        let mut texts = 0;
        for page in &pager.pages {
            let Some(Op::Clip { y, h, .. }) = page.first() else { panic!("clipped") };
            for o in page.iter().filter(|o| matches!(o, Op::Text { .. })) {
                let (t, b) = o.extent();
                assert!(t >= y - 0.01 && b <= y + h + 0.01, "a line cut at a page end: {:?} in {}..{}", o, y, y + h);
                texts += 1;
            }
        }
        assert_eq!(texts, 121, "the title and 120 lines, once each");
        // too much text is refused before it is laid out
        let e = render(&doc(vec![text(&"x".repeat(MAX_CHARS + 1))])).err().unwrap();
        assert!(e.contains("too large to draw") && e.contains("characters"), "{}", e);
        // and a document over the page cap says so
        let e = render(&doc(vec![lines_box(150_000)])).err().unwrap();
        assert!(e.contains("more than 2000 pages"), "{}", e);
    }

    #[test]
    fn a_receipt_roll_stops_at_the_longest_page_readers_show() {
        let mut d = doc((0..5000).map(|i| text(&format!("line {}", i))).collect());
        d.page = page_size("80mm");
        let out = render(&d).unwrap();
        let s = String::from_utf8_lossy(&out.bytes);
        let full = s.matches("/MediaBox [0 0 226.77167 14400]").count();
        assert!(out.pages > 1 && full == out.pages - 1, "{} pages, {} full", out.pages, full);
        assert_eq!(s.matches("/MediaBox").count(), out.pages);
        // a short one is still one page as long as its content
        d.blocks.truncate(10);
        let out = render(&d).unwrap();
        assert_eq!(out.pages, 1);
        assert!(!String::from_utf8_lossy(&out.bytes).contains(" 14400]"));
    }

    #[test]
    fn the_empty_box_reads_as_a_replacement_character() {
        // 报 and 价 are both drawn as glyph 0; neither may claim it (报价 read as 报报)
        let out = render(&doc(vec![text("报价 abc")])).unwrap();
        let s = String::from_utf8_lossy(&out.bytes);
        assert!(s.contains("<0000> <FFFD>"), "{}", &s[s.find("beginbfchar").unwrap_or(0)..][..200]);
        assert!(!s.contains("<62A5>") && !s.contains("<4EF7>"));
    }

    fn png_of(w: u32, h: u32, depth: u8, ctype: u8, idat: &[u8]) -> Vec<u8> {
        let chunk = |kind: &[u8], data: &[u8]| {
            let mut v = (data.len() as u32).to_be_bytes().to_vec();
            v.extend(kind);
            v.extend(data);
            v.extend([0; 4]);
            v
        };
        let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut hd = w.to_be_bytes().to_vec();
        hd.extend(h.to_be_bytes());
        hd.extend([depth, ctype, 0, 0, 0]);
        b.extend(chunk(b"IHDR", &hd));
        b.extend(chunk(b"IDAT", idat));
        b.extend(chunk(b"IEND", &[]));
        b
    }

    #[test]
    fn a_png_too_large_to_draw_is_refused_before_it_is_inflated() {
        // 6000x6000 16-bit RGBA: 288 MB of samples from a 280 KB file (was ~714 MB per view)
        let e = decode_png(&png_of(6000, 6000, 16, 6, &deflate(&[0; 1000]))).err().unwrap();
        assert!(e.contains("6000x6000") && e.contains("16 million"), "{}", e);
        // under the cap, but its data cannot hold the rows it promises
        let e = decode_png(&png_of(4096, 4096, 16, 6, &deflate(&[0; 1000]))).err().unwrap();
        assert!(e.contains("short"), "{}", e);
        // a JPEG is held to the same size
        let jpeg = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8, 0x17, 0x70, 0x17, 0x70, 3, 0, 0, 0, 0];
        let e = decode(&Img { name: "j".into(), mime: "image/jpeg".into(), bytes: std::sync::Arc::new(jpeg), placeholder: None }).err().unwrap();
        assert!(e.contains("6000x6000"), "{}", e);
        // a large one that is allowed is decoded a row at a time and comes out compressed
        let (w, h) = (1500usize, 1000usize);
        let mut rows = vec![];
        for y in 0..h {
            rows.push(2u8);
            rows.extend((0..w * 8).map(|x| if y == 0 { (x % 251) as u8 } else { 0 }));
        }
        let p = decode_png(&png_of(w as u32, h as u32, 16, 6, &deflate(&rows))).unwrap();
        let PicKind::Raw { data, alpha, .. } = &p.kind else { panic!() };
        assert!(data.len() < 100_000 && alpha.as_ref().unwrap().len() < 100_000);
        let (px, a, _) = raw(p);
        assert_eq!((px.len(), a.unwrap().len()), (w * h * 3, w * h));
        assert_eq!(&px[w * 3..w * 3 + 3], &px[..3], "the Up filter carried the first row down");
    }

    fn raw(p: Picture) -> (Vec<u8>, Option<Vec<u8>>, bool) {
        let w = p.w as usize;
        match p.kind {
            PicKind::Raw { data, gray, alpha } => (unpredict(&data, w, if gray { 1 } else { 3 }), alpha.map(|a| unpredict(&a, w, 1)), gray),
            _ => panic!("not raw"),
        }
    }

    #[test]
    fn png_kinds_decode_to_8_bit_samples() {
        // RGB 8-bit, and RGBA 8-bit with real transparency
        let (px, a, gray) = raw(decode_png(include_bytes!("../../keelson/tests-fixtures/logo.png")).unwrap());
        assert!(!gray && a.is_none() && px[..3] == [255, 255, 255]);
        let p = decode_png(include_bytes!("../../keelson/tests-fixtures/stamp.png")).unwrap();
        assert_eq!((p.w, p.h), (220, 220));
        let (_, a, _) = raw(p);
        assert_eq!(a.unwrap()[0], 0, "a transparent corner");
        // a 2-bit palette with a transparent entry
        let (px, a, gray) = raw(decode_png(include_bytes!("../../keelson/tests-fixtures/pal.png")).unwrap());
        assert!(!gray);
        assert_eq!(&px[..6], &[255, 0, 0, 0, 255, 0]);
        assert_eq!(&a.unwrap()[..2], &[255, 0]);
        // 16-bit gray
        let (px, a, gray) = raw(decode_png(include_bytes!("../../keelson/tests-fixtures/gray16.png")).unwrap());
        assert!(gray && a.is_none());
        assert_eq!(&px[..4], &[0, 78, 156, 234]);
        assert!(decode_png(b"\x89PNG\r\n\x1a\nnope").is_err());
    }

    #[test]
    fn jpeg_frame_header() {
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0, 0xFF, 0xC0, 0, 11, 8, 0, 20, 0, 30, 3, 0, 0, 0, 0];
        b.extend([0; 8]);
        assert_eq!(jpeg_info(&b), Some((30, 20, 3)));
    }
}
