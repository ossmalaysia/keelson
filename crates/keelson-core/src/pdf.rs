//! Keelson's own PDF writer for block layouts: no browser, the same code on
//! every host, the Cloudflare Worker (WebAssembly) included.
//!
//! - It draws a resolved `blocks::Doc`: blocks are laid out into atoms
//!   (pieces that are not split: a line of text, a table row, a box), and
//!   atoms are placed on pages. A table's header is drawn again on each page
//!   it continues on; a row that does not fit goes to the next page whole,
//!   and only a row taller than a page is cut (drawn across pages, clipped).
//!   `at: bottom` boxes go at the foot of the last page; the footer gets its
//!   page numbers once the page count is known. An `80mm` page is a receipt
//!   roll: one page as long as its content.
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
use crate::blocks::{Align, Block, BoxDef, Cell, Column, Doc, Img, Line, Run, Width, DRAFT_TEXT, MM};
use pdf_writer::types::{CidFontType, FontFlags, SystemInfo, TextRenderingMode, UnicodeCmap};
use pdf_writer::{Content, Filter, Finish, Name, Pdf, Rect, Ref, Str, TextStr};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

static REGULAR: &[u8] = include_bytes!("../fonts/KeelsonSans-Regular.ttf");
static BOLD: &[u8] = include_bytes!("../fonts/KeelsonSans-Bold.ttf");

/// The most pages a document may have.
pub const MAX_PAGES: usize = 2000;
/// The largest image decoded, in pixels.
const MAX_PIXELS: u64 = 40_000_000;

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
const LH: f32 = 1.4;
const HAIR: f32 = 0.75;

// ---- fonts

/// The face, glyph id and advance (per em) a character is drawn with.
type Glyph = (usize, u16, f32);

/// The faces a document draws with: 0 regular, 1 bold, 2 the contract's font.
struct Fonts<'a> {
    faces: Vec<ttf_parser::Face<'a>>,
    data: Vec<&'a [u8]>,
    custom: bool,
    cache: RefCell<HashMap<(char, bool), Glyph>>,
    missing: RefCell<BTreeSet<char>>,
    /// Ascent and descent of the built-in font, per em.
    asc: f32,
    desc: f32,
}

impl<'a> Fonts<'a> {
    fn new(custom: Option<&'a [u8]>) -> Result<Self, String> {
        let mut data: Vec<&'a [u8]> = vec![REGULAR, BOLD];
        if let Some(c) = custom {
            data.push(c);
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
    fn glyph(&self, c: char, bold: bool) -> (usize, u16, f32) {
        let c = if c == '\t' || c == '\u{a0}' { ' ' } else { c };
        if let Some(g) = self.cache.borrow().get(&(c, bold)) {
            return *g;
        }
        let try_face = |i: usize| self.faces[i].glyph_index(c).filter(|g| g.0 != 0).map(|g| (i, g.0, self.advance(i, g.0)));
        let builtin = if bold { 1 } else { 0 };
        let g = if self.custom { try_face(2) } else { None }.or_else(|| try_face(builtin)).unwrap_or_else(|| {
            if !c.is_whitespace() && !c.is_control() {
                self.missing.borrow_mut().insert(c);
            }
            let i = if self.custom { 2 } else { builtin };
            (i, 0, self.advance(i, 0))
        });
        self.cache.borrow_mut().insert((c, bold), g);
        g
    }

    fn width(&self, s: &str, bold: bool, size: f32, spacing: f32) -> f32 {
        s.chars().filter(|c| !c.is_control()).map(|c| self.glyph(c, bold).2 * size + spacing).sum()
    }
}

// ---- what is drawn

#[derive(Debug, Clone)]
enum Op {
    /// `y` is the baseline.
    Text { x: f32, y: f32, size: f32, bold: bool, color: Rgb, spacing: f32, text: String },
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
}

enum Item {
    Atom(Atom),
    /// Space between blocks; none at the top of a page.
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

/// Decodes a PNG (any bit depth and colour type, not interlaced) into 8-bit
/// samples: a small reader of our own on `miniz_oxide`, rather than a whole
/// image crate in every build (WebAssembly included).
fn decode_png(b: &[u8]) -> Result<Picture, String> {
    if !b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("not a PNG".into());
    }
    let (mut i, mut hdr, mut plte, mut trns, mut idat) = (8, None, &b[0..0], &b[0..0], Vec::new());
    while i + 8 <= b.len() {
        let len = u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
        let kind = &b[i + 4..i + 8];
        let data = b.get(i + 8..i + 8 + len).ok_or("a PNG chunk runs past the end")?;
        match kind {
            b"IHDR" if len >= 13 => hdr = Some((u32::from_be_bytes([data[0], data[1], data[2], data[3]]), u32::from_be_bytes([data[4], data[5], data[6], data[7]]), data[8], data[9], data[12])),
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
    if w == 0 || h == 0 || w as u64 * h as u64 > MAX_PIXELS {
        return Err(format!("{}x{} pixels is not a size Keelson draws", w, h));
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
    let bits = chans * depth as usize;
    let stride = (w as usize * bits).div_ceil(8);
    let bpp = bits.div_ceil(8).max(1);
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&idat, (stride + 1) * h as usize).map_err(|_| "the PNG's image data is damaged")?;
    if raw.len() < (stride + 1) * h as usize {
        return Err("the PNG's image data is short".into());
    }
    // undo the row filters
    let mut px = vec![0u8; stride * h as usize];
    for y in 0..h as usize {
        let f = raw[y * (stride + 1)];
        let src = &raw[y * (stride + 1) + 1..(y + 1) * (stride + 1)];
        let (done, rest) = px.split_at_mut(y * stride);
        let prev = if y > 0 { &done[(y - 1) * stride..] } else { &[][..] };
        let row = &mut rest[..stride];
        for x in 0..stride {
            let a = if x >= bpp { row[x - bpp] as i32 } else { 0 };
            let up = prev.get(x).copied().unwrap_or(0) as i32;
            let c = if x >= bpp { prev.get(x - bpp).copied().unwrap_or(0) as i32 } else { 0 };
            let pred = match f {
                0 => 0,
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
                _ => return Err("the PNG has an unknown row filter".into()),
            };
            row[x] = (src[x] as i32 + pred) as u8;
        }
    }
    // to 8-bit gray or RGB, and alpha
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
    let (mut out, mut alpha) = (Vec::with_capacity((w * h) as usize * if gray { 1 } else { 3 }), Vec::new());
    for y in 0..h as usize {
        let row = &px[y * stride..(y + 1) * stride];
        for x in 0..w as usize {
            let s = |c: usize| sample(row, x * chans + c);
            match ctype {
                3 => {
                    let idx = s(0) as usize;
                    out.extend_from_slice(plte.get(idx * 3..idx * 3 + 3).unwrap_or(&[0, 0, 0]));
                    alpha.push(trns.get(idx).copied().unwrap_or(255));
                }
                0 => out.push(s(0)),
                4 => {
                    out.push(s(0));
                    alpha.push(s(1));
                }
                2 => out.extend_from_slice(&[s(0), s(1), s(2)]),
                _ => {
                    out.extend_from_slice(&[s(0), s(1), s(2)]);
                    alpha.push(s(3));
                }
            }
        }
    }
    let alpha = alpha.iter().any(|a| *a != 255).then(|| deflate(&alpha));
    Ok(Picture { w, h, kind: PicKind::Raw { data: deflate(&out), gray, alpha } })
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
}

struct Lay<'a> {
    f: &'a Fonts<'a>,
    d: &'a Doc,
    /// Content width.
    w: f32,
    pics: Vec<Picture>,
    pic_of: HashMap<usize, Option<usize>>,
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
        let sw = self.f.width(" ", st.bold, st.size, st.spacing);
        let mut out: Vec<VLine> = vec![];
        let mut cur = VLine { segs: vec![], w: 0.0 };
        let wid = |s: &str, b: bool| self.f.width(s, b, st.size, st.spacing);
        for wd in words {
            let ww: f32 = wd.parts.iter().map(|(t, b)| wid(t, *b)).sum();
            let gap = if wd.space && !cur.segs.is_empty() { sw } else { 0.0 };
            if !cur.segs.is_empty() && cur.w + gap + ww > width + 0.01 {
                out.push(std::mem::replace(&mut cur, VLine { segs: vec![], w: 0.0 }));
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
                            out.push(std::mem::replace(&mut cur, VLine { segs: vec![], w: 0.0 }));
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
        out.push(cur);
        out
    }

    fn line_h(&self, size: f32) -> f32 {
        size * LH
    }

    /// The baseline of a line of `size`, from the top of its line box.
    fn baseline(&self, size: f32) -> f32 {
        (size * LH - size * (self.f.asc + self.f.desc)) / 2.0 + size * self.f.asc
    }

    /// Draws one laid-out line at `(x, top)` in a box `width` wide.
    #[allow(clippy::too_many_arguments)]
    fn draw_line(&self, ops: &mut Vec<Op>, v: &VLine, x: f32, top: f32, width: f32, align: Align, st: Style) {
        let dx = match align {
            Align::Left => 0.0,
            Align::Center => (width - v.w) / 2.0,
            Align::Right => width - v.w,
        };
        let y = top + self.baseline(st.size);
        for (sx, t, b) in &v.segs {
            ops.push(Op::Text { x: x + dx + sx, y, size: st.size, bold: *b, color: st.color, spacing: st.spacing, text: t.clone() });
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
        self.f.width(s, st.bold, st.size, st.spacing)
    }

    fn base(&self) -> Style {
        Style { size: self.d.size, color: INK, spacing: 0.0, bold: false }
    }

    /// The index of a decoded image, or `None` (reported) when it cannot be drawn.
    fn picture(&mut self, img: &Img) -> Option<usize> {
        let key = std::sync::Arc::as_ptr(&img.bytes) as usize;
        if let Some(p) = self.pic_of.get(&key) {
            return *p;
        }
        let r = match decode(img) {
            Ok(p) => {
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

    // ---- blocks

    fn block(&mut self, b: &Block, items: &mut Vec<Item>, headers: &mut Vec<Atom>) {
        match b {
            Block::PageBreak => items.push(Item::Break),
            Block::Spacer(h) => items.push(Item::Atom(Atom { h: *h, ..Default::default() })),
            Block::Text { lines, size, align, color } => {
                let st = Style { size: size.unwrap_or(self.d.size), color: color.unwrap_or(INK), ..self.base() };
                for l in lines {
                    for v in self.wrap(l, st, self.w) {
                        let mut a = Atom { h: self.line_h(st.size), ..Default::default() };
                        self.draw_line(&mut a.ops, &v, 0.0, 0.0, self.w, *align, st);
                        items.push(Item::Atom(a));
                    }
                }
            }
            Block::Header { logo, title, lines } => {
                let mut a = Atom::default();
                let (mut lw, mut lh) = (0.0, 0.0);
                if let Some(idx) = logo.as_ref().and_then(|l| self.picture(l)) {
                    (lw, lh) = self.fit(idx, None, None, 60.0 * MM, 22.0 * MM);
                    a.ops.push(Op::Image { idx, x: 0.0, y: 0.0, w: lw, h: lh });
                }
                // on a narrow page (a receipt) the logo goes above the text
                let stacked = lw > 0.0 && self.w - lw - 8.0 * MM < self.w * 0.5;
                let rx = if lw > 0.0 && !stacked { lw + 8.0 * MM } else { 0.0 };
                let rw = self.w - rx;
                let mut y = if stacked { lh + 3.0 * MM } else { 0.0 };
                if !title.is_empty() {
                    let st = Style { size: 22.0, color: self.d.color, spacing: 2.25, bold: true };
                    y += self.para(&mut a.ops, &[vec![Run { text: title.clone(), bold: true }]], rx, y, rw, Align::Right, st) + 2.0 * MM;
                }
                y += self.para(&mut a.ops, lines, rx, y, rw, Align::Right, Style { size: 8.5, ..self.base() });
                a.h = y.max(lh);
                items.push(Item::Atom(a));
            }
            Block::Boxes(boxes) => items.push(Item::Atom(self.boxes(boxes))),
            Block::Terms { title, rows } => {
                if let Some(t) = title {
                    let mut a = Atom { keep_next: true, ..Default::default() };
                    let st = Style { size: 9.0, color: self.d.color, spacing: 0.75, bold: true };
                    a.h = self.para(&mut a.ops, &[vec![Run { text: t.clone(), bold: true }]], 0.0, 0.0, self.w, Align::Left, st) + 2.0 * MM;
                    items.push(Item::Atom(a));
                }
                let lw = self.w * 0.32;
                let (px, py) = (2.0 * MM, 1.5 * MM);
                for (label, value) in rows {
                    let mut a = Atom::default();
                    let mut text = vec![];
                    let h1 = self.para(&mut text, &[vec![Run { text: label.clone(), bold: true }]], px, py, lw - 2.0 * px, Align::Left, self.base());
                    let h2 = self.para(&mut text, value, lw + px, py, self.w - lw - 2.0 * px, Align::Left, self.base());
                    a.h = h1.max(h2) + 2.0 * py;
                    a.ops.push(Op::Rect { x: 0.0, y: 0.0, w: lw, h: a.h, fill: Some(SHADE), stroke: Some((RULE, HAIR)), dash: false });
                    a.ops.push(Op::Rect { x: lw, y: 0.0, w: self.w - lw, h: a.h, fill: None, stroke: Some((RULE, HAIR)), dash: false });
                    a.ops.extend(text);
                    items.push(Item::Atom(a));
                }
            }
            Block::Image { img, width, height, align } => {
                if let Some(idx) = self.picture(img) {
                    let (w, h) = self.fit(idx, *width, *height, self.w, f32::INFINITY);
                    let x = match align {
                        Align::Left => 0.0,
                        Align::Center => (self.w - w) / 2.0,
                        Align::Right => self.w - w,
                    };
                    items.push(Item::Atom(Atom { h, ops: vec![Op::Image { idx, x, y: 0.0, w, h }], ..Default::default() }));
                }
            }
            Block::Table { columns, rows, total } => self.table(columns, rows, total.as_ref(), items, headers),
        }
    }

    fn boxes(&self, boxes: &[BoxDef]) -> Atom {
        let gap = 5.0 * MM;
        let n = boxes.len().max(1) as f32;
        let shares: f32 = boxes.iter().map(|b| b.share.max(0.01)).sum();
        let free = self.w - gap * (n - 1.0);
        let (px, py) = (2.0 * MM, 2.0 * MM);
        let bar = Style { size: 8.0, color: WHITE, spacing: 0.75, bold: true };
        let bar_h = self.line_h(8.0) + 3.0 * MM;
        let mut a = Atom::default();
        let mut x = 0.0;
        let mut frames = vec![];
        for b in boxes {
            let bw = free * b.share.max(0.01) / shares;
            let mut y = 0.0;
            for s in &b.sections {
                if let Some(t) = &s.title {
                    let mut text = vec![];
                    let th = self.para(&mut text, &[vec![Run { text: t.clone(), bold: true }]], x + px, y + 1.5 * MM, bw - 2.0 * px, Align::Left, bar);
                    let h = bar_h.max(th + 3.0 * MM);
                    a.ops.push(Op::Rect { x, y, w: bw, h, fill: Some(self.d.color), stroke: None, dash: false });
                    a.ops.extend(text);
                    y += h;
                }
                y += self.para(&mut a.ops, &s.lines, x + px, y + py, bw - 2.0 * px, Align::Left, self.base()) + 2.0 * py;
            }
            frames.push((x, bw));
            a.h = a.h.max(y);
            x += bw + gap;
        }
        for (x, bw) in frames {
            a.ops.push(Op::Rect { x, y: 0.0, w: bw, h: a.h, fill: None, stroke: Some((self.d.color, HAIR)), dash: false });
        }
        a
    }

    fn col_widths(&self, columns: &[Column], rows: &[Vec<Cell>], total: Option<&(String, Vec<Option<String>>)>) -> Vec<f32> {
        let px = 2.0 * MM;
        let head = Style { size: 8.0, color: WHITE, spacing: 0.0, bold: true };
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
                    let mut m = self.text_w(&c.title, head);
                    for r in rows {
                        for l in &r[i].lines {
                            m = m.max(l.iter().map(|run| self.f.width(&run.text, run.bold, self.d.size, 0.0)).sum());
                        }
                    }
                    if let Some(v) = total.and_then(|t| t.1.get(i)).and_then(|v| v.as_ref()) {
                        m = m.max(self.f.width(v, true, self.d.size, 0.0));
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

    fn table(&mut self, columns: &[Column], rows: &[Vec<Cell>], total: Option<&(String, Vec<Option<String>>)>, items: &mut Vec<Item>, headers: &mut Vec<Atom>) {
        if columns.is_empty() {
            return;
        }
        let ws = self.col_widths(columns, rows, total);
        let xs: Vec<f32> = ws.iter().scan(0.0, |acc, w| {
            let x = *acc;
            *acc += w;
            Some(x)
        }).collect();
        let px = 2.0 * MM;
        // the header, drawn again on every page the table continues on
        let head = Style { size: 8.0, color: WHITE, spacing: 0.0, bold: true };
        let mut h = Atom { keep_next: true, ..Default::default() };
        let mut text = vec![];
        let mut th: f32 = self.line_h(8.0);
        for (i, c) in columns.iter().enumerate() {
            th = th.max(self.para(&mut text, &[vec![Run { text: c.title.clone(), bold: true }]], xs[i] + px, 1.5 * MM, ws[i] - 2.0 * px, c.align, head));
        }
        h.h = th + 3.0 * MM;
        h.ops.push(Op::Rect { x: 0.0, y: 0.0, w: self.w, h: h.h, fill: Some(self.d.color), stroke: None, dash: false });
        h.ops.extend(text);
        headers.push(h.clone());
        let hi = headers.len() - 1;
        items.push(Item::Atom(h));
        let base = self.base();
        for r in rows {
            let mut a = Atom { header: Some(hi), ..Default::default() };
            let mut bottom: f32 = 0.0;
            for (i, (c, cell)) in columns.iter().zip(r).enumerate() {
                let cw = ws[i] - 2.0 * px;
                let mut y = px + self.para(&mut a.ops, &cell.lines, xs[i] + px, px, cw, c.align, base);
                if !cell.bullets.is_empty() {
                    y += 1.0 * MM;
                    let indent = 4.0 * MM;
                    for b in &cell.bullets {
                        let vs = self.wrap(&vec![Run { text: b.clone(), bold: false }], base, cw - indent);
                        a.ops.push(Op::Text { x: xs[i] + px + indent - 3.0 * MM, y: y + self.baseline(base.size), size: base.size, bold: false, color: INK, spacing: 0.0, text: "•".into() });
                        for v in vs {
                            self.draw_line(&mut a.ops, &v, xs[i] + px + indent, y, cw - indent, Align::Left, base);
                            y += self.line_h(base.size);
                        }
                    }
                }
                bottom = bottom.max(y + px);
            }
            a.h = bottom.max(self.line_h(base.size) + 2.0 * px);
            a.ops.push(Op::Rule { x1: 0.0, y1: a.h - HAIR / 2.0, x2: self.w, y2: a.h - HAIR / 2.0, color: RULE, width: HAIR });
            items.push(Item::Atom(a));
        }
        if let Some((label, cells)) = total {
            let bold = Style { bold: true, ..base };
            let first = cells.iter().position(|c| c.is_some()).unwrap_or(cells.len());
            let mut a = Atom { header: Some(hi), h: self.line_h(base.size) + 2.0 * px, ..Default::default() };
            a.ops.push(Op::Rule { x1: 0.0, y1: 0.75, x2: self.w, y2: 0.75, color: self.d.color, width: 1.5 });
            let lw: f32 = if first > 0 { ws[..first].iter().sum() } else { self.w };
            let mut y = px;
            if first > 0 || cells.iter().all(|c| c.is_none()) {
                y += self.para(&mut a.ops, &[vec![Run { text: label.clone(), bold: true }]], px, px, lw - 2.0 * px, Align::Left, bold);
            }
            for (i, v) in cells.iter().enumerate().skip(first) {
                if let Some(v) = v {
                    self.para(&mut a.ops, &[vec![Run { text: v.clone(), bold: true }]], xs[i] + px, px, ws[i] - 2.0 * px, columns[i].align, bold);
                }
            }
            a.h = a.h.max(y + px);
            items.push(Item::Atom(a));
        }
    }
}

// ---- pages

struct Pager {
    pages: Vec<Vec<Op>>,
    y: f32,
    top: f32,
    bottom: f32,
    left: f32,
    width: f32,
    fresh: bool,
}

impl Pager {
    fn new_page(&mut self) -> Result<(), String> {
        if self.pages.len() >= MAX_PAGES {
            return Err(format!("the document would have more than {} pages", MAX_PAGES));
        }
        self.pages.push(vec![]);
        self.y = self.top;
        self.fresh = true;
        Ok(())
    }

    fn emit(&mut self, a: &Atom, dy: f32) {
        let (left, y) = (self.left, self.y);
        self.pages.last_mut().unwrap().extend(a.ops.iter().map(|o| o.moved(left, y - dy)));
    }

    fn place(&mut self, a: &Atom, headers: &[Atom]) -> Result<(), String> {
        if !self.fresh && self.y + a.h > self.bottom + 0.01 {
            self.new_page()?;
            self.repeat(a, headers)?;
        }
        if self.y + a.h <= self.bottom + 0.01 {
            self.emit(a, 0.0);
            self.y += a.h;
            self.fresh = false;
            return Ok(());
        }
        // taller than a page: drawn across pages, clipped to each
        let mut done = 0.0;
        loop {
            let room = self.bottom - self.y;
            let page = self.pages.last_mut().unwrap();
            page.push(Op::Clip { x: self.left - 2.0, y: self.y, w: self.width + 4.0, h: room });
            self.emit(a, done);
            self.pages.last_mut().unwrap().push(Op::Unclip);
            done += room;
            if done >= a.h {
                self.y += room - (done - a.h);
                self.fresh = false;
                return Ok(());
            }
            self.new_page()?;
            self.repeat(a, headers)?;
        }
    }

    /// A table's header above a row that starts a new page.
    fn repeat(&mut self, a: &Atom, headers: &[Atom]) -> Result<(), String> {
        if let Some(h) = a.header.and_then(|i| headers.get(i)) {
            self.emit(h, 0.0);
            self.y += h.h;
        }
        Ok(())
    }
}

fn sum_h(items: &[Item]) -> f32 {
    items
        .iter()
        .map(|i| match i {
            Item::Atom(a) => a.h,
            Item::Gap(g) => *g,
            Item::Break => 0.0,
        })
        .sum()
}

/// Draws a document as a PDF.
pub fn render(d: &Doc) -> Result<Output, String> {
    let fonts = Fonts::new(d.font.as_ref().map(|f| f.bytes.as_slice()))?;
    let (pw, ph) = d.page;
    let [mt, mr, mb, ml] = d.margin;
    let width = (pw - ml - mr).max(20.0);
    let mut lay = Lay { f: &fonts, d, w: width, pics: vec![], pic_of: HashMap::new(), warnings: vec![] };
    let mut items: Vec<Item> = vec![];
    let mut headers: Vec<Atom> = vec![];
    if d.draft {
        let st = Style { size: 10.5, color: [0x5c, 0x44, 0x00], spacing: 0.0, bold: true };
        let mut a = Atom::default();
        let th = lay.para(&mut a.ops, &[vec![Run { text: DRAFT_TEXT.into(), bold: true }]], 9.0, 6.0, width - 18.0, Align::Center, st);
        a.h = th + 12.0;
        a.ops.insert(0, Op::Rect { x: 0.75, y: 0.75, w: width - 1.5, h: a.h - 1.5, fill: Some([0xff, 0xf4, 0xce]), stroke: Some(([0xb3, 0x86, 0x00], 1.5)), dash: true });
        items.push(Item::Atom(a));
        items.push(Item::Gap(4.0 * MM));
    }
    for b in &d.blocks {
        lay.block(b, &mut items, &mut headers);
        if !matches!(b, Block::PageBreak) {
            items.push(Item::Gap(5.0 * MM));
        }
    }
    let mut bottom_items = vec![];
    for (i, b) in d.bottom.iter().enumerate() {
        if i > 0 {
            bottom_items.push(Item::Gap(5.0 * MM));
        }
        lay.block(b, &mut bottom_items, &mut headers);
    }
    let roll = ph <= 0.0;
    let mut pager = Pager { pages: vec![], y: mt, top: mt, bottom: if roll { f32::INFINITY } else { ph - mb }, left: ml, width, fresh: true };
    pager.new_page()?;
    place_all(&mut pager, &items, &headers)?;
    if !bottom_items.is_empty() {
        let h = sum_h(&bottom_items);
        if !roll {
            if !pager.fresh && pager.y + 5.0 * MM + h > pager.bottom {
                pager.new_page()?;
            }
            // pinned to the foot of the page, when it fits on one
            if h <= pager.bottom - pager.top {
                pager.y = pager.bottom - h;
                pager.fresh = false;
            }
        } else if !pager.fresh {
            pager.y += 5.0 * MM;
        }
        place_all(&mut pager, &bottom_items, &headers)?;
    }
    let page_h = if roll { (pager.y + mb).max(pw) } else { ph };
    let n = pager.pages.len();
    // footers, now that the page count is known
    if let Some(f) = &d.footer {
        let st = Style { size: 8.0, color: MUTED, spacing: 0.0, bold: false };
        for (i, page) in pager.pages.iter_mut().enumerate() {
            let text = f.replace("{pages}", &n.to_string()).replace("{page}", &(i + 1).to_string());
            let w = lay.text_w(&text, st);
            let top = page_h - mb + (mb - lay.line_h(8.0)) / 2.0;
            let y = top + lay.baseline(8.0);
            page.push(Op::Text { x: pw - mr - w, y, size: 8.0, bold: false, color: MUTED, spacing: 0.0, text });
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
    let pics = std::mem::take(&mut lay.pics);
    let warnings = std::mem::take(&mut lay.warnings);
    let bytes = write(&fonts, &pager.pages, &pics, pw, page_h, &d.title)?;
    Ok(Output { bytes, pages: n, warnings })
}

fn place_all(pager: &mut Pager, items: &[Item], headers: &[Atom]) -> Result<(), String> {
    for (i, it) in items.iter().enumerate() {
        match it {
            Item::Break => {
                if !pager.fresh {
                    pager.new_page()?;
                }
            }
            Item::Gap(g) => {
                if !pager.fresh {
                    pager.y += g;
                }
            }
            Item::Atom(a) => {
                // a heading or table header goes with what follows it
                if a.keep_next && !pager.fresh {
                    let next = items[i + 1..].iter().find_map(|x| match x {
                        Item::Atom(n) => Some(n.h),
                        Item::Break => Some(0.0),
                        Item::Gap(_) => None,
                    });
                    if let Some(nh) = next {
                        if pager.y + a.h + nh > pager.bottom && a.h + nh <= pager.bottom - pager.top {
                            pager.new_page()?;
                        }
                    }
                }
                pager.place(a, headers)?;
            }
        }
    }
    Ok(())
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

fn write(fonts: &Fonts, pages: &[Vec<Op>], pics: &[Picture], pw: f32, ph: f32, title: &str) -> Result<Vec<u8>, String> {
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
    for ops in pages {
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
                Op::Text { x, y, size, bold, color, spacing, text } => {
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
                    let flush = |c: &mut Content, run: &mut Vec<u8>, face: Option<(usize, bool)>| {
                        if let Some((i, fake)) = face {
                            if !run.is_empty() {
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
                        let (i, gid, _) = fonts.glyph(ch, *bold);
                        let fake = *bold && i == 2;
                        if face != Some((i, fake)) {
                            flush(&mut c, &mut run, face);
                            face = Some((i, fake));
                        }
                        used_fonts.insert(i);
                        let new = remap[i].remap(gid);
                        unicode[i].entry(new).or_insert(if ch == '\t' || ch == '\u{a0}' { ' ' } else { ch });
                        run.extend_from_slice(&new.to_be_bytes());
                    }
                    flush(&mut c, &mut run, face);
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
        fd.name(Name(base.as_bytes()))
            .flags(FontFlags::NON_SYMBOLIC)
            .bbox(Rect::new(s(bb.x_min), s(bb.y_min), s(bb.x_max), s(bb.y_max)))
            .italic_angle(0.0)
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
    for ((page, content), data) in page_refs.iter().zip(&streams) {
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

    fn doc(blocks: Vec<Block>) -> Doc {
        Doc { title: "T".into(), page: page_size("A4"), margin: [40.0; 4], footer: Some("Page {page} of {pages}".into()), color: [0x1d, 0x35, 0x57], size: 9.5, font: None, blocks, bottom: vec![], draft: false }
    }

    fn text(s: &str) -> Block {
        Block::Text { lines: vec![vec![Run { text: s.into(), bold: false }]], size: None, align: Align::Left, color: None }
    }

    #[test]
    fn a_short_document_is_one_valid_page() {
        let out = render(&doc(vec![text("Hello Q-2026-0001"), Block::Boxes(vec![BoxDef { share: 1.0, sections: vec![Section { title: Some("ADDRESS".into()), lines: vec![] }] }])])).unwrap();
        assert!(out.bytes.starts_with(b"%PDF-1.7") && out.bytes.ends_with(b"%%EOF\n") || out.bytes.ends_with(b"%%EOF"));
        assert_eq!(out.pages, 1);
        assert!(out.warnings.is_empty());
        assert!(out.bytes.len() < 30_000, "{} bytes", out.bytes.len());
        // deterministic
        assert_eq!(render(&doc(vec![text("Hello Q-2026-0001")])).unwrap().bytes, render(&doc(vec![text("Hello Q-2026-0001")])).unwrap().bytes);
    }

    #[test]
    fn long_text_wraps_and_breaks_pages() {
        let f = Fonts::new(None).unwrap();
        let d = doc(vec![]);
        let lay = Lay { f: &f, d: &d, w: 100.0, pics: vec![], pic_of: HashMap::new(), warnings: vec![] };
        let st = Style { size: 10.0, color: INK, spacing: 0.0, bold: false };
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

    fn raw(p: Picture) -> (Vec<u8>, Option<Vec<u8>>, bool) {
        match p.kind {
            PicKind::Raw { data, gray, alpha } => (miniz_oxide::inflate::decompress_to_vec_zlib(&data).unwrap(), alpha.map(|a| miniz_oxide::inflate::decompress_to_vec_zlib(&a).unwrap()), gray),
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
