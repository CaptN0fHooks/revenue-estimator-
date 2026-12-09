//! A small PDF writer: Helvetica text, rectangles, lines and JPEG images.
//!
//! Enough for a printable report without pulling a PDF library into the
//! WebAssembly build. Text uses the standard Helvetica fonts with
//! WinAnsiEncoding, so no fonts are embedded and the file stays small.

use crate::pdf_widths::{W_BOLD, W_REG};
use std::fmt::Write;

pub const PAGE_W: f32 = 612.0; // US Letter
pub const PAGE_H: f32 = 792.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgb(pub f32, pub f32, pub f32);

impl Rgb {
    pub const fn hex(v: u32) -> Rgb {
        Rgb(((v >> 16) & 255) as f32 / 255.0, ((v >> 8) & 255) as f32 / 255.0, (v & 255) as f32 / 255.0)
    }
}

/// Map a Unicode character to a WinAnsiEncoding byte (None = drop it).
fn win_ansi(c: char) -> Option<u8> {
    let u = c as u32;
    Some(match c {
        '\u{20}'..='\u{7e}' => u as u8,
        '\u{a0}'..='\u{ff}' => u as u8,
        '€' => 0x80,
        '‚' => 0x82,
        '„' => 0x84,
        '…' => 0x85,
        '†' => 0x86,
        '‡' => 0x87,
        '‰' => 0x89,
        '‘' => 0x91,
        '’' => 0x92,
        '“' => 0x93,
        '”' => 0x94,
        '•' => 0x95,
        '–' => 0x96,
        '—' => 0x97,
        '™' => 0x99,
        '−' | '‑' => b'-',
        '✓' | '✔' => b'v',
        '\t' => b' ',
        _ => return None,
    })
}

pub fn encode(s: &str) -> Vec<u8> {
    s.chars().filter_map(win_ansi).collect()
}

/// Width of `s` in points.
pub fn width(s: &str, size: f32, bold: bool) -> f32 {
    let t = if bold { &W_BOLD } else { &W_REG };
    encode(s).iter().map(|&b| t[b as usize] as f32).sum::<f32>() * size / 1000.0
}

/// Greedy word wrap to `maxw` points. Honors '\n'; breaks overlong words.
pub fn wrap(s: &str, maxw: f32, size: f32, bold: bool) -> Vec<String> {
    let mut out = Vec::new();
    for para in s.split('\n') {
        let mut line = String::new();
        for word in para.split(' ').filter(|w| !w.is_empty()) {
            let cand = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if width(&cand, size, bold) <= maxw {
                line = cand;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            // a single word wider than the line: split it
            let mut piece = String::new();
            for ch in word.chars() {
                piece.push(ch);
                if width(&piece, size, bold) > maxw && piece.chars().count() > 1 {
                    piece.pop();
                    out.push(std::mem::take(&mut piece));
                    piece.push(ch);
                }
            }
            line = piece;
        }
        out.push(line);
    }
    out
}

/// Width, height and color components of a baseline or progressive JPEG.
pub fn jpeg_info(d: &[u8]) -> Option<(u32, u32, u8)> {
    if d.len() < 4 || d[0] != 0xFF || d[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    while i + 9 < d.len() {
        if d[i] != 0xFF {
            i += 1;
            continue;
        }
        let m = d[i + 1];
        if m == 0xFF || m == 0x01 || (0xD0..=0xD9).contains(&m) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        if (0xC0..=0xCF).contains(&m) && m != 0xC4 && m != 0xC8 && m != 0xCC {
            let h = u16::from_be_bytes([d[i + 5], d[i + 6]]) as u32;
            let w = u16::from_be_bytes([d[i + 7], d[i + 8]]) as u32;
            let c = d[i + 9];
            return (w > 0 && h > 0).then_some((w, h, c));
        }
        i += 2 + len;
    }
    None
}

struct Image {
    w: u32,
    h: u32,
    comps: u8,
    data: Vec<u8>,
}

pub struct Pdf {
    pages: Vec<String>,
    images: Vec<Image>,
    cur: usize,
    title: String,
}

fn n(v: f32) -> String {
    let s = format!("{:.2}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" {
        "0".into()
    } else {
        s.into()
    }
}

fn color(c: Rgb) -> String {
    format!("{} {} {}", n(c.0), n(c.1), n(c.2))
}

fn pdf_string(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() + 2);
    s.push('(');
    for &b in bytes {
        match b {
            b'(' | b')' | b'\\' => {
                s.push('\\');
                s.push(b as char);
            }
            0x20..=0x7e => s.push(b as char),
            _ => {
                let _ = write!(s, "\\{:03o}", b);
            }
        }
    }
    s.push(')');
    s
}

impl Pdf {
    pub fn new(title: &str) -> Pdf {
        Pdf { pages: Vec::new(), images: Vec::new(), cur: 0, title: title.into() }
    }

    pub fn add_page(&mut self) -> usize {
        self.pages.push(String::new());
        self.cur = self.pages.len() - 1;
        self.cur
    }

    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn set_page(&mut self, i: usize) {
        self.cur = i;
    }

    fn ops(&mut self) -> &mut String {
        if self.pages.is_empty() {
            self.add_page();
        }
        &mut self.pages[self.cur]
    }

    /// Draw text with its baseline at (x, y).
    pub fn text(&mut self, x: f32, y: f32, size: f32, bold: bool, c: Rgb, s: &str) {
        let bytes = encode(s);
        if bytes.is_empty() {
            return;
        }
        let op = format!("BT /{} {} Tf {} rg {} {} Td {} Tj ET\n", if bold { "F2" } else { "F1" }, n(size), color(c), n(x), n(y), pdf_string(&bytes));
        self.ops().push_str(&op);
    }

    pub fn text_right(&mut self, right: f32, y: f32, size: f32, bold: bool, c: Rgb, s: &str) {
        let w = width(s, size, bold);
        self.text(right - w, y, size, bold, c, s);
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgb) {
        let op = format!("{} rg {} {} {} {} re f\n", color(c), n(x), n(y), n(w), n(h));
        self.ops().push_str(&op);
    }

    pub fn stroke_rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgb, lw: f32) {
        let op = format!("{} RG {} w {} {} {} {} re S\n", color(c), n(lw), n(x), n(y), n(w), n(h));
        self.ops().push_str(&op);
    }

    pub fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, c: Rgb, lw: f32) {
        let op = format!("{} RG {} w {} {} m {} {} l S\n", color(c), n(lw), n(x1), n(y1), n(x2), n(y2));
        self.ops().push_str(&op);
    }

    /// Register a JPEG; returns its index and pixel size. Grayscale and RGB only.
    pub fn add_jpeg(&mut self, data: &[u8]) -> Option<(usize, u32, u32)> {
        let (w, h, comps) = jpeg_info(data)?;
        if comps != 1 && comps != 3 {
            return None;
        }
        self.images.push(Image { w, h, comps, data: data.to_vec() });
        Some((self.images.len() - 1, w, h))
    }

    /// Draw image `idx` with its lower-left corner at (x, y).
    pub fn image(&mut self, idx: usize, x: f32, y: f32, w: f32, h: f32) {
        let op = format!("q {} 0 0 {} {} {} cm /Im{} Do Q\n", n(w), n(h), n(x), n(y), idx);
        self.ops().push_str(&op);
    }

    pub fn finish(mut self, created: &str) -> Vec<u8> {
        if self.pages.is_empty() {
            self.add_page();
        }
        let mut out: Vec<u8> = Vec::new();
        let mut offsets: Vec<usize> = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
        let np = self.pages.len();
        let ni = self.images.len();
        // object numbers: 1 catalog, 2 pages, 3 F1, 4 F2, 5 info, images, then (page, content) pairs
        let img0 = 6;
        let page0 = img0 + ni;
        let obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]| {
            offsets.push(out.len());
            let num = offsets.len();
            out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        };
        obj(&mut out, &mut offsets, b"<< /Type /Catalog /Pages 2 0 R >>");
        let kids: Vec<String> = (0..np).map(|i| format!("{} 0 R", page0 + i * 2)).collect();
        obj(&mut out, &mut offsets, format!("<< /Type /Pages /Count {np} /Kids [{}] >>", kids.join(" ")).as_bytes());
        obj(&mut out, &mut offsets, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
        obj(&mut out, &mut offsets, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>");
        obj(
            &mut out,
            &mut offsets,
            format!("<< /Title {} /Producer (Revenue Estimator) /CreationDate (D:{}) >>", pdf_string(&encode(&self.title)), created).as_bytes(),
        );
        for im in &self.images {
            let mut body = format!(
                "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /{} /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
                im.w,
                im.h,
                if im.comps == 1 { "DeviceGray" } else { "DeviceRGB" },
                im.data.len()
            )
            .into_bytes();
            body.extend_from_slice(&im.data);
            body.extend_from_slice(b"\nendstream");
            obj(&mut out, &mut offsets, &body);
        }
        let xobjects: String = (0..ni).map(|i| format!("/Im{i} {} 0 R ", img0 + i)).collect();
        for (i, content) in self.pages.iter().enumerate() {
            let resources = format!("<< /Font << /F1 3 0 R /F2 4 0 R >>{} >>", if ni > 0 { format!(" /XObject << {xobjects}>>") } else { String::new() });
            obj(
                &mut out,
                &mut offsets,
                format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources {} /Contents {} 0 R >>",
                    n(PAGE_W),
                    n(PAGE_H),
                    resources,
                    page0 + i * 2 + 1
                )
                .as_bytes(),
            );
            let mut body = format!("<< /Length {} >>\nstream\n", content.len()).into_bytes();
            body.extend_from_slice(content.as_bytes());
            body.extend_from_slice(b"endstream");
            obj(&mut out, &mut offsets, &body);
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1).as_bytes());
        for o in &offsets {
            out.extend_from_slice(format!("{:010} 00000 n \n", o).as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R /Info 5 0 R >>\nstartxref\n{}\n%%EOF\n", offsets.len() + 1, xref).as_bytes());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_and_wrap() {
        assert!((width("A", 10.0, false) - 6.67).abs() < 0.01);
        assert!(width("Hello", 10.0, true) > width("Hello", 10.0, false));
        let lines = wrap("one two three four five six seven", 50.0, 10.0, false);
        assert!(lines.len() > 1);
        assert!(lines.iter().all(|l| width(l, 10.0, false) <= 50.0));
        assert_eq!(encode("a–b § ×"), vec![b'a', 0x96, b'b', b' ', 0xA7, b' ', 0xD7]);
    }

    #[test]
    fn jpeg_header() {
        // SOI, APP0 (len 4), SOF0 for 3x2 RGB
        let d = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00, 0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x02, 0x00, 0x03, 0x03, 0, 0, 0, 0];
        assert_eq!(jpeg_info(&d), Some((3, 2, 3)));
        assert_eq!(jpeg_info(b"not a jpeg"), None);
    }

    #[test]
    fn writes_valid_structure() {
        let mut p = Pdf::new("Test");
        p.add_page();
        p.text(50.0, 700.0, 12.0, true, Rgb(0.0, 0.0, 0.0), "Hello (world) – §");
        p.add_page();
        p.fill_rect(50.0, 50.0, 100.0, 20.0, Rgb::hex(0xeeeeee));
        let b = p.finish("20261209000000");
        let s = String::from_utf8_lossy(&b);
        assert!(s.starts_with("%PDF-1.4"));
        assert!(s.contains("/Count 2"));
        assert!(s.contains("(Hello \\(world\\) \\226 \\247) Tj"));
        // xref offsets point at the objects
        let start: usize = s.rsplit("startxref\n").next().unwrap().lines().next().unwrap().parse().unwrap();
        let tail = std::str::from_utf8(&b[start..]).unwrap();
        assert!(tail.starts_with("xref"));
        let off: usize = tail.lines().nth(3).unwrap()[..10].parse().unwrap();
        assert!(b[off..].starts_with(b"1 0 obj"));
    }
}
