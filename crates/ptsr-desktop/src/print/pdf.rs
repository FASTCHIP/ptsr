//! Offline export of the exact validated PRN1 text preview. All content is
//! encoded as hex CIDs. No PDF data, path or executable commands from the peer.
use std::fmt::Write as _;
use std::io::Write as _;

// Unicode cmap (3,1) of egui's built-in, unmodified Hack-Regular.ttf:
// U+0020..007E, U+0410..044F, U+0401, U+0451. Reject a changed font instead
// of printing a different glyph. No font or other file is read from the host.
const FONT_SHA: [u8; 32] = [
    21, 245, 92, 192, 200, 90, 41, 136, 210, 180, 179, 168, 205, 181, 215, 127, 223, 186, 243, 25,
    225, 187, 83, 9, 215, 37, 219, 152, 24, 251, 113, 37,
];
const GLYPHS: [u16; 161] = [
    3, 588, 596, 591, 711, 773, 1395, 597, 629, 630, 579, 776, 584, 656, 592, 599, 555, 556, 557,
    558, 559, 560, 561, 562, 563, 564, 583, 598, 761, 750, 754, 593, 1394, 1425, 12, 13, 18, 22,
    31, 32, 37, 39, 48, 49, 51, 56, 57, 63, 75, 77, 78, 82, 87, 91, 102, 103, 108, 109, 114, 623,
    580, 624, 1402, 600, 1418, 118, 129, 130, 135, 139, 150, 151, 156, 158, 169, 170, 172, 177,
    178, 184, 198, 200, 201, 205, 211, 215, 226, 227, 232, 233, 238, 621, 1392, 622, 742, 245, 246,
    247, 248, 251, 252, 255, 256, 257, 258, 260, 262, 263, 264, 265, 266, 267, 268, 269, 270, 272,
    273, 275, 274, 276, 277, 281, 282, 280, 287, 292, 279, 336, 337, 338, 339, 342, 343, 346, 347,
    348, 349, 351, 353, 354, 355, 356, 357, 358, 359, 360, 361, 363, 364, 366, 365, 367, 368, 372,
    373, 371, 378, 383, 370, 254, 345,
];

fn stream(bytes: &[u8], extra: &str) -> Vec<u8> {
    let mut object = format!("<< /Length {} {extra} >>\nstream\n", bytes.len()).into_bytes();
    object.extend_from_slice(bytes);
    object.extend_from_slice(b"\nendstream");
    object
}

/// The validator rejects control sequences, overlong lines, raw printer
/// languages, unsupported alphabets and excessive page counts before export.
pub(crate) fn render(data: &[u8]) -> Option<Vec<u8>> {
    let pages = super::preview::layout(data)?;
    let fonts = eframe::egui::FontDefinitions::default();
    let font = fonts.font_data.get("Hack")?.font.as_ref();
    if ring::digest::digest(&ring::digest::SHA256, font).as_ref() != FONT_SHA {
        return None;
    }
    let mut map = vec![0u8; 2 * 0x452];
    let letters = (' '..='~').chain('А'..='я').chain(['Ё', 'ё']);
    for (ch, gid) in letters.zip(GLYPHS) {
        let i = 2 * ch as usize;
        map[i..i + 2].copy_from_slice(&gid.to_be_bytes());
    }
    let cmap=b"/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /PTSR-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n4 beginbfrange\n<0020> <007E> <0020>\n<0401> <0401> <0401>\n<0410> <044F> <0410>\n<0451> <0451> <0451>\nendbfrange\nendcmap\nCMapName currentdict /CMap defineresource pop\nend\nend";
    let mut objects=vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),Vec::new(),
        b"<< /Type /Font /Subtype /Type0 /BaseFont /Hack-Regular /Encoding /Identity-H /DescendantFonts [4 0 R] /ToUnicode 8 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Hack-Regular /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 5 0 R /DW 602 /CIDToGIDMap 7 0 R >>".to_vec(),
        b"<< /Type /FontDescriptor /FontName /Hack-Regular /Flags 5 /FontBBox [-466 -295 662 990] /ItalicAngle 0 /Ascent 928 /Descent -236 /CapHeight 730 /StemV 80 /FontFile2 6 0 R >>".to_vec(),
        stream(font,&format!("/Length1 {}",font.len())),stream(&map,""),stream(cmap,"")];
    let mut kids = String::new();
    for page in &pages {
        let id = objects.len() + 1;
        write!(kids, "{id} 0 R ").ok()?;
        let mut content = String::from("BT\n/F1 11 Tf\n15 TL\n54 786 Td\n");
        for row in page.lines() {
            content.push('<');
            for ch in row.chars() {
                let cp = ch as usize;
                if map.get(2 * cp..2 * cp + 2)? == [0, 0] {
                    return None;
                }
                write!(content, "{cp:04X}").ok()?;
            }
            content.push_str("> Tj T*\n");
        }
        content.push_str("ET\n");
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",id+1).into_bytes());
        objects.push(stream(content.as_bytes(), ""));
    }
    objects[1] = format!("<< /Type /Pages /Count {} /Kids [{kids}] >>", pages.len()).into_bytes();
    let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
    let size = objects.len() + 1;
    let mut xref = format!("xref\n0 {size}\n0000000000 65535 f \n");
    for (i, obj) in objects.iter().enumerate() {
        writeln!(xref, "{:010} 00000 n ", out.len()).ok()?;
        writeln!(out, "{} 0 obj", i + 1).ok()?;
        out.extend(obj);
        out.extend_from_slice(b"\nendobj\n");
    }
    let offset = out.len();
    writeln!(
        out,
        "{xref}trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{offset}\n%%EOF"
    )
    .ok()?;
    (out.len() <= 1024 * 1024).then_some(out)
}
