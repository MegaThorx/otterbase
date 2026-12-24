//! Values as bytes, pictures, and lines of hex.

use gpui_kit::ImageFormat;

/// The digits of a binary value, such as `\x00ff` or, on MySQL, `0x00FF`.
fn digits(text: &str) -> Option<&str> {
    text.strip_prefix("\\x").or_else(|| text.strip_prefix("0x"))
}

pub fn is_hex(text: &str) -> bool {
    digits(text).is_some()
}

/// The bytes behind the text of a binary value.
pub fn decode(text: &str) -> Option<Vec<u8>> {
    let digits = digits(text)?.as_bytes();
    let digit = |byte: u8| (byte as char).to_digit(16).map(|digit| digit as u8);
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    let (pairs, _) = digits.as_chunks::<2>();
    pairs
        .iter()
        .map(|[high, low]| Some(digit(*high)? << 4 | digit(*low)?))
        .collect()
}

/// `prefix` is [`Dialect::bytes_prefix`](otterbase_core::Dialect::bytes_prefix).
pub fn encode(bytes: &[u8], prefix: &str) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str(prefix);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 15)] as char);
    }
    out
}

/// What kind of picture these bytes are, by how they start.
pub fn picture(bytes: &[u8]) -> Option<ImageFormat> {
    Some(match bytes {
        [0x89, b'P', b'N', b'G', ..] => ImageFormat::Png,
        [0xff, 0xd8, 0xff, ..] => ImageFormat::Jpeg,
        [b'G', b'I', b'F', b'8', ..] => ImageFormat::Gif,
        [b'B', b'M', ..] if bytes.len() > 26 => ImageFormat::Bmp,
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => ImageFormat::Webp,
        _ => return None,
    })
}

/// The end of a file name for these bytes.
pub fn extension(bytes: &[u8]) -> &'static str {
    match picture(bytes) {
        Some(ImageFormat::Png) => "png",
        Some(ImageFormat::Jpeg) => "jpg",
        Some(ImageFormat::Gif) => "gif",
        Some(ImageFormat::Bmp) => "bmp",
        Some(ImageFormat::Webp) => "webp",
        _ if bytes.starts_with(b"%PDF") => "pdf",
        _ if bytes.starts_with(b"PK\x03\x04") => "zip",
        _ => "bin",
    }
}

/// Bytes in one line of hex.
pub const PER_LINE: usize = 8;

/// `00000008  48 65 6c 6c 6f …  Hello…`. Short enough for the side panel.
pub fn hex_line(bytes: &[u8], line: usize) -> String {
    let start = line * PER_LINE;
    let bytes = &bytes[start..bytes.len().min(start + PER_LINE)];
    let mut out = format!("{start:08x}  ");
    for ix in 0..PER_LINE {
        match bytes.get(ix) {
            Some(byte) => out.push_str(&format!("{byte:02x} ")),
            None => out.push_str("   "),
        }
    }
    out.push(' ');
    out.extend(bytes.iter().map(|byte| match byte {
        0x20..=0x7e => *byte as char,
        _ => '.',
    }));
    out
}

/// `1.5 MB`, `312 bytes`.
pub fn size(bytes: usize) -> String {
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    if bytes < 1024 {
        return super::super::count(bytes, "byte", "bytes");
    }
    let mut size = bytes as f64 / 1024.;
    let mut unit = 0;
    while size >= 1024. && unit < UNITS.len() - 1 {
        size /= 1024.;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_survive_as_text() {
        let bytes: Vec<u8> = (0..=255).collect();
        for prefix in ["\\x", "0x"] {
            assert_eq!(decode(&encode(&bytes, prefix)).as_ref(), Some(&bytes));
        }
        assert_eq!(decode("\\x"), Some(Vec::new()));
        assert_eq!(decode("\\xABcd"), Some(vec![0xab, 0xcd]));
        for wrong in ["", "00", "0x0", "\\x0", "\\xzz", "\\xé0"] {
            assert_eq!(decode(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn hex_has_columns() {
        let bytes = b"Hello, otter!\x00\xff...";
        assert_eq!(
            hex_line(bytes, 0),
            "00000000  48 65 6c 6c 6f 2c 20 6f  Hello, o"
        );
        assert_eq!(
            hex_line(bytes, 1),
            "00000008  74 74 65 72 21 00 ff 2e  tter!..."
        );
        assert_eq!(hex_line(bytes, 2), "00000010  2e 2e                    ..");
    }

    #[test]
    fn knows_pictures() {
        assert_eq!(picture(b"\x89PNG\r\n\x1a\n"), Some(ImageFormat::Png));
        assert_eq!(picture(b"RIFF1234WEBPVP8 "), Some(ImageFormat::Webp));
        assert_eq!(picture(b"BM"), None);
        assert_eq!(extension(b"%PDF-1.7"), "pdf");
        assert_eq!(size(1), "1 byte");
        assert_eq!(size(1536), "1.5 KB");
        assert_eq!(size(5 << 20), "5.0 MB");
    }
}
