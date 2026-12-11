//! Barcodes and QR codes for documents: a value encoded as dark modules,
//! drawn by the PDF and HTML renderers as plain rectangles (no images), so
//! they stay sharp on label printers at any size.

/// The symbologies a document can draw.
pub const KINDS: [&str; 3] = ["code128", "ean13", "qr"];

/// The most characters a code takes: past this a 1D code is too wide to scan
/// from a label, and a QR code too dense.
pub const MAX_LEN: usize = 300;

#[derive(Debug, Clone, PartialEq)]
pub enum Code {
    /// A row of modules, `true` for a bar.
    Bars(Vec<bool>),
    /// A square of modules, row by row, `true` for dark.
    Matrix { size: usize, dark: Vec<bool> },
}

/// Encodes a value, or says why it cannot be.
pub fn encode(kind: &str, value: &str) -> Result<Code, String> {
    if value.is_empty() {
        return Err("there is no value to encode".into());
    }
    if value.chars().count() > MAX_LEN {
        return Err(format!("the value is longer than {} characters", MAX_LEN));
    }
    match kind {
        "ean13" => ean13(value).map(Code::Bars),
        "qr" => qr(value),
        _ => code128(value).map(Code::Bars),
    }
}

/// Dark rectangles `(x, y, w, h)` that draw a code into a `w` by `h` box,
/// adjacent bars merged. A 1D code fills the box; a QR code is the largest
/// square that fits, at its top left.
pub fn rects(code: &Code, w: f32, h: f32) -> Vec<(f32, f32, f32, f32)> {
    let mut out = vec![];
    match code {
        Code::Bars(bars) => {
            let m = w / bars.len().max(1) as f32;
            for (start, len) in runs(bars) {
                out.push((start as f32 * m, 0.0, len as f32 * m, h));
            }
        }
        Code::Matrix { size, dark } => {
            let m = w.min(h) / (*size).max(1) as f32;
            for (r, row) in dark.chunks(*size).enumerate() {
                for (start, len) in runs(row) {
                    out.push((start as f32 * m, r as f32 * m, len as f32 * m, m));
                }
            }
        }
    }
    out
}

/// How many drawing commands the code uses, without building its rectangles.
pub fn rect_count(code: &Code) -> usize {
    match code {
        Code::Bars(bars) => runs(bars).count(),
        Code::Matrix { size, dark } => dark.chunks(*size).map(|row| runs(row).count()).sum(),
    }
}

/// The shape of a code: modules across, and for a QR code modules down.
pub fn modules(code: &Code) -> (usize, usize) {
    match code {
        Code::Bars(b) => (b.len(), 0),
        Code::Matrix { size, .. } => (*size, *size),
    }
}

/// An SVG drawing of a code at `w` by `h` points.
pub fn svg(code: &Code, w: f32, h: f32) -> String {
    let mut d = String::new();
    for (x, y, rw, rh) in rects(code, w, h) {
        d.push_str(&format!("M{:.2} {:.2}h{:.2}v{:.2}h-{:.2}z", x, y, rw, rh, rw));
    }
    format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.1}pt\" height=\"{h:.1}pt\" viewBox=\"0 0 {w:.2} {h:.2}\" shape-rendering=\"crispEdges\"><path fill=\"#000\" d=\"{d}\"/></svg>")
}

/// `(start, length)` of each run of `true`.
fn runs(v: &[bool]) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < v.len() && !v[i] {
            i += 1;
        }
        if i == v.len() {
            return None;
        }
        let start = i;
        while i < v.len() && v[i] {
            i += 1;
        }
        Some((start, i - start))
    })
}

/// Appends a pattern of alternating bar and space widths, starting with a bar.
fn widths(out: &mut Vec<bool>, pattern: &str) {
    for (i, c) in pattern.bytes().enumerate() {
        for _ in 0..(c - b'0') {
            out.push(i % 2 == 0);
        }
    }
}

/// Appends a pattern of widths that starts with a space.
fn spaced(out: &mut Vec<bool>, pattern: &str) {
    for (i, c) in pattern.bytes().enumerate() {
        for _ in 0..(c - b'0') {
            out.push(i % 2 == 1);
        }
    }
}

/// Code 128 patterns by symbol value: bar, space, bar, space, bar, space widths.
const C128: [&str; 107] = [
    "212222", "222122", "222221", "121223", "121322", "131222", "122213", "122312", "132212", "221213", //
    "221312", "231212", "112232", "122132", "122231", "113222", "123122", "123221", "223211", "221132", //
    "221231", "213212", "223112", "312131", "311222", "321122", "321221", "312212", "322112", "322211", //
    "212123", "212321", "232121", "111323", "131123", "131321", "112313", "132113", "132311", "211313", //
    "231113", "231311", "112133", "112331", "132131", "113123", "113321", "133121", "313121", "211331", //
    "231131", "213113", "213311", "213131", "311123", "311321", "331121", "312113", "312311", "332111", //
    "314111", "221411", "431111", "111224", "111422", "121124", "121421", "141122", "141221", "112214", //
    "112412", "122114", "122411", "142112", "142211", "241211", "221114", "413111", "241112", "134111", //
    "111242", "121142", "121241", "114212", "124112", "124211", "411212", "421112", "421211", "212141", //
    "214121", "412121", "111143", "111341", "131141", "114113", "114311", "411113", "411311", "113141", //
    "114131", "311141", "411131", "211412", "211214", "211232", "2331112",
];
const START_B: usize = 104;
const START_C: usize = 105;
const CODE_B: usize = 100;
const CODE_C: usize = 99;
const STOP: usize = 106;

/// Code 128 symbol values for printable ASCII: code set C for runs of four
/// or more digits (two digits a symbol), B for the rest.
fn code128_values(value: &str) -> Result<Vec<usize>, String> {
    if let Some(c) = value.chars().find(|c| !(' '..='~').contains(c)) {
        return Err(format!("code128 takes printable ASCII only, not `{}`", c));
    }
    let b = value.as_bytes();
    let digits_from = |i: usize| b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    let mut out = vec![];
    let mut set_c = false;
    let mut i = 0;
    while i < b.len() {
        let run = digits_from(i);
        // C pays off for 4+ digits (or a whole value of 2+), in pairs
        let use_c = run >= 4 || (i == 0 && run == b.len() && run >= 2);
        if use_c {
            // an odd run: its first digit in B, the rest in pairs
            if run % 2 == 1 {
                if out.is_empty() {
                    out.push(START_B);
                } else if set_c {
                    out.push(CODE_B);
                    set_c = false;
                }
                out.push((b[i] - b' ') as usize);
                i += 1;
            }
            if out.is_empty() {
                out.push(START_C);
            } else if !set_c {
                out.push(CODE_C);
            }
            set_c = true;
            let end = i + run / 2 * 2;
            while i < end {
                out.push(((b[i] - b'0') * 10 + (b[i + 1] - b'0')) as usize);
                i += 2;
            }
        } else {
            if out.is_empty() {
                out.push(START_B);
            } else if set_c {
                out.push(CODE_B);
                set_c = false;
            }
            out.push((b[i] - b' ') as usize);
            i += 1;
        }
    }
    let check = out.iter().enumerate().map(|(k, v)| v * k.max(1)).sum::<usize>() % 103;
    out.push(check);
    out.push(STOP);
    Ok(out)
}

fn code128(value: &str) -> Result<Vec<bool>, String> {
    let mut out = vec![false; 10];
    for v in code128_values(value)? {
        widths(&mut out, C128[v]);
    }
    out.extend([false; 10]);
    Ok(out)
}

/// EAN-13 digit patterns, set L (odd parity); G is L's mirror image inverted, R is L inverted.
const EAN_L: [&str; 10] = ["3211", "2221", "2122", "1411", "1132", "1231", "1114", "1312", "1213", "3112"];
/// Which of digits 2..7 use set G, by the first digit (1 = G).
const EAN_PARITY: [&str; 10] = ["000000", "001011", "001101", "001110", "010011", "011001", "011100", "010101", "010110", "011010"];

/// The EAN-13 check digit of twelve digits.
pub fn ean_check(d: &[u8]) -> u8 {
    let s: u32 = d.iter().take(12).enumerate().map(|(i, &x)| x as u32 * if i % 2 == 0 { 1 } else { 3 }).sum();
    ((10 - s % 10) % 10) as u8
}

fn ean13(value: &str) -> Result<Vec<bool>, String> {
    if !value.bytes().all(|c| c.is_ascii_digit()) || !(value.len() == 12 || value.len() == 13) {
        return Err("ean13 takes 12 digits, or 13 with the check digit".into());
    }
    let mut d: Vec<u8> = value.bytes().map(|c| c - b'0').collect();
    let check = ean_check(&d);
    if d.len() == 13 && d[12] != check {
        return Err(format!("the EAN-13 check digit should be {}", check));
    }
    d.truncate(12);
    d.push(check);
    let mut out = vec![false; 11];
    widths(&mut out, "111");
    for (k, &x) in d[1..7].iter().enumerate() {
        let l = EAN_L[x as usize];
        // set G is set L's widths reversed; a left-hand digit starts with a space
        let p: String = if EAN_PARITY[d[0] as usize].as_bytes()[k] == b'1' { l.chars().rev().collect() } else { l.to_string() };
        spaced(&mut out, &p);
    }
    spaced(&mut out, "11111");
    for &x in &d[7..13] {
        // a right-hand digit starts with a bar
        widths(&mut out, EAN_L[x as usize]);
    }
    widths(&mut out, "111");
    out.extend([false; 7]);
    Ok(out)
}

fn qr(value: &str) -> Result<Code, String> {
    use qrcodegen::{QrCode, QrCodeEcc};
    let q = QrCode::encode_text(value, QrCodeEcc::Medium).map_err(|_| "the value is too long for a QR code".to_string())?;
    // a quiet zone of four modules
    let n = q.size() as usize + 8;
    let mut dark = vec![false; n * n];
    for y in 0..q.size() {
        for x in 0..q.size() {
            dark[(y as usize + 4) * n + x as usize + 4] = q.get_module(x, y);
        }
    }
    Ok(Code::Matrix { size: n, dark })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn widths_of(bars: &[bool]) -> Vec<usize> {
        let mut out = vec![];
        let mut i = 0;
        while i < bars.len() {
            let s = i;
            while i < bars.len() && bars[i] == bars[s] {
                i += 1;
            }
            out.push(i - s);
        }
        out
    }

    #[test]
    fn code128_patterns_are_eleven_modules_and_distinct() {
        for (i, p) in C128.iter().enumerate() {
            let sum: u32 = p.bytes().map(|c| (c - b'0') as u32).sum();
            assert_eq!(sum, if i == STOP { 13 } else { 11 }, "pattern {}", i);
        }
        let mut seen: Vec<&str> = C128.to_vec();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 107);
    }

    #[test]
    fn code128_checksum_and_code_sets() {
        // "PJJ123C" in code set B: (104 + 48 + 2*42 + 3*42 + 4*17 + 5*18 + 6*19 + 7*35) mod 103 = 55
        let v = code128_values("PJJ123C").unwrap();
        assert_eq!(v[0], START_B);
        assert_eq!(v[v.len() - 2], 55);
        // a run of digits switches to C, in pairs
        assert_eq!(code128_values("A0001").unwrap()[..5], [START_B, 33, CODE_C, 0, 1]);
        // an all-digit value starts in C
        assert_eq!(code128_values("123456").unwrap()[..4], [START_C, 12, 34, 56]);
        // an odd run: its first digit in B
        assert_eq!(code128_values("12345").unwrap()[..4], [START_B, 17, CODE_C, 23]);
        assert!(code128("héllo").is_err());
        let bars = code128("BIN-A01").unwrap();
        assert!(!bars[0] && bars[10] && !bars[bars.len() - 1]);
    }

    #[test]
    fn ean13_draws_95_modules_and_checks_its_digit() {
        let bars = ean13("4006381333931").unwrap();
        assert_eq!(bars.len(), 11 + 95 + 7);
        assert_eq!(ean_check(&[4, 0, 0, 6, 3, 8, 1, 3, 3, 3, 9, 3]), 1);
        assert_eq!(ean13("400638133393").unwrap(), bars);
        assert!(ean13("4006381333932").unwrap_err().contains("should be 1"));
        assert!(ean13("12AB").is_err());
        // guards 1-1-1, then the first digit 0 (L parity: 3-2-1-1 as space, bar, space, bar)
        let w = widths_of(&bars[11..]);
        assert_eq!(&w[..7], &[1, 1, 1, 3, 2, 1, 1]);
        // the middle guard after six digits (3 guard + 24 runs): 1-1-1-1-1
        let w = widths_of(&bars[11 + 3 + 42..11 + 3 + 42 + 5]);
        assert_eq!(w, vec![1, 1, 1, 1, 1]);
    }

    #[test]
    fn qr_has_a_quiet_zone_and_finder_patterns() {
        let Code::Matrix { size, dark } = encode("qr", "BIN-A01-03").unwrap() else { panic!() };
        assert_eq!(size, 21 + 8);
        assert!(dark[..size * 4].iter().all(|d| !d));
        // the top-left finder's corner
        assert!(dark[4 * size + 4]);
        let r = rects(&Code::Matrix { size, dark }, 58.0, 100.0);
        assert!(r.iter().all(|(x, y, w, h)| x + w <= 58.01 && y + h <= 58.01));
    }

    #[test]
    fn rects_merge_adjacent_bars() {
        let r = rects(&Code::Bars(vec![false, true, true, false, true]), 50.0, 20.0);
        assert_eq!(r, vec![(10.0, 0.0, 20.0, 20.0), (40.0, 0.0, 10.0, 20.0)]);
        assert!(svg(&Code::Bars(vec![true]), 10.0, 5.0).contains("M0.00 0.00h10.00v5.00"));
        assert!(encode("code128", "").is_err());
    }
}
