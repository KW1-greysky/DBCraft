//! Text files read in chunks (SQL files, CSV import): UTF-8, or UTF-8 / UTF-16 with a byte
//! order mark. Characters split between two chunks are carried over. Other encodings (e.g.
//! Windows-1252) end with a clear error instead of garbled text (KONZEPT 9.12).

use dbcraft_i18n::{tr, trf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Utf16Le,
    Utf16Be,
}

impl Encoding {
    /// File bytes per byte of UTF-8 text, roughly (for progress).
    pub fn bytes_per_text_byte(self) -> u64 {
        match self {
            Self::Utf8 => 1,
            Self::Utf16Le | Self::Utf16Be => 2,
        }
    }
}

/// Turns file bytes into text, chunk by chunk.
#[derive(Debug, Default)]
pub struct Decoder {
    enc: Option<Encoding>,
    carry: Vec<u8>,
    /// File bytes turned into text so far (for error positions).
    offset: u64,
}

fn not_utf8(at: u64) -> String {
    trf(
        "The file is not UTF-8 (byte {at}). Save it as UTF-8 or as UTF-16 with byte order mark.",
        &[("at", &at.to_string())],
    )
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Known after the first bytes.
    pub fn encoding(&self) -> Option<Encoding> {
        self.enc
    }

    /// Decode `bytes` (the next chunk) and append the text to `out`. `eof`: no more bytes come.
    pub fn decode(&mut self, bytes: &[u8], eof: bool, out: &mut String) -> Result<(), String> {
        let mut data = std::mem::take(&mut self.carry);
        data.extend_from_slice(bytes);
        let mut rest: &[u8] = &data;
        if self.enc.is_none() {
            if rest.len() < 3 && !eof {
                self.carry = data;
                return Ok(());
            }
            let (enc, bom) = match rest {
                [0xEF, 0xBB, 0xBF, ..] => (Encoding::Utf8, 3),
                [0xFF, 0xFE, ..] => (Encoding::Utf16Le, 2),
                [0xFE, 0xFF, ..] => (Encoding::Utf16Be, 2),
                _ => {
                    // UTF-16 without a mark: every other byte of ASCII text is 0.
                    if rest.iter().take(4096).any(|b| *b == 0) {
                        return Err(tr(
                            "The file contains zero bytes: probably UTF-16 without byte order mark. Save it as UTF-8 or as UTF-16 with byte order mark.",
                        )
                        .into());
                    }
                    (Encoding::Utf8, 0)
                }
            };
            self.enc = Some(enc);
            rest = rest.get(bom..).unwrap_or(&[]);
            self.offset += bom as u64;
        }
        match self.enc.unwrap_or(Encoding::Utf8) {
            Encoding::Utf8 => match std::str::from_utf8(rest) {
                Ok(s) => {
                    out.push_str(s);
                    self.offset += rest.len() as u64;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    let (good, tail) = rest.split_at(valid);
                    if let Ok(s) = std::str::from_utf8(good) {
                        out.push_str(s);
                    }
                    self.offset += valid as u64;
                    // A character cut by the chunk end comes complete with the next chunk.
                    if e.error_len().is_none() && !eof {
                        self.carry = tail.to_vec();
                    } else {
                        return Err(not_utf8(self.offset));
                    }
                }
            },
            enc @ (Encoding::Utf16Le | Encoding::Utf16Be) => {
                let mut units: Vec<u16> = rest
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|p| match enc {
                        Encoding::Utf16Be => u16::from_be_bytes(*p),
                        _ => u16::from_le_bytes(*p),
                    })
                    .collect();
                let mut keep = rest.len() % 2;
                // A high surrogate at the end waits for its partner.
                if !eof && units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
                    units.pop();
                    keep += 2;
                }
                if eof && keep > 0 {
                    return Err(trf(
                        "The UTF-16 file ends in the middle of a character (byte {at}).",
                        &[("at", &(self.offset + rest.len() as u64).to_string())],
                    ));
                }
                for (i, c) in char::decode_utf16(units.iter().copied()).enumerate() {
                    match c {
                        Ok(c) => out.push(c),
                        Err(_) => {
                            return Err(trf(
                                "The UTF-16 file has an invalid character (byte {at}).",
                                &[("at", &(self.offset + 2 * i as u64).to_string())],
                            ));
                        }
                    }
                }
                let used = rest.len() - keep;
                self.offset += used as u64;
                self.carry = rest.get(used..).unwrap_or(&[]).to_vec();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(bytes: &[u8], chunk: usize) -> Result<String, String> {
        let mut d = Decoder::new();
        let mut out = String::new();
        let parts: Vec<&[u8]> = bytes.chunks(chunk.max(1)).collect();
        if parts.is_empty() {
            d.decode(&[], true, &mut out)?;
        }
        for (i, p) in parts.iter().enumerate() {
            d.decode(p, i + 1 == parts.len(), &mut out)?;
        }
        Ok(out)
    }

    #[test]
    fn utf8_and_utf16_in_any_chunk_size() -> Result<(), String> {
        let text = "SELECT 'Grüße 😀';\r\nx";
        let mut bom8 = vec![0xEF, 0xBB, 0xBF];
        bom8.extend_from_slice(text.as_bytes());
        let mut le = vec![0xFF, 0xFE];
        let mut be = vec![0xFE, 0xFF];
        for u in text.encode_utf16() {
            le.extend_from_slice(&u.to_le_bytes());
            be.extend_from_slice(&u.to_be_bytes());
        }
        for chunk in [1, 2, 3, 5, 1000] {
            assert_eq!(all(text.as_bytes(), chunk)?, text, "plain, chunk {chunk}");
            assert_eq!(all(&bom8, chunk)?, text, "bom, chunk {chunk}");
            assert_eq!(all(&le, chunk)?, text, "le, chunk {chunk}");
            assert_eq!(all(&be, chunk)?, text, "be, chunk {chunk}");
        }
        assert_eq!(all(b"", 4)?, "");
        assert_eq!(all(b"a", 4)?, "a");
        Ok(())
    }

    #[test]
    fn other_encodings_are_refused() {
        // Windows-1252 "Grüße": 0xFC is no UTF-8.
        let e = all(b"Gr\xFC\xDFe", 2).err().unwrap_or_default();
        assert!(e.contains("not UTF-8") && e.contains("byte 2"), "{e}");
        // UTF-16 without byte order mark.
        let e = all(b"S\0E\0L\0", 4).err().unwrap_or_default();
        assert!(e.contains("UTF-16"), "{e}");
        // Cut in the middle of a character at the end.
        assert!(all(b"ab\xC3", 2).is_err());
        assert!(all(&[0xFF, 0xFE, 0x41], 2).is_err());
        // A lone surrogate.
        assert!(all(&[0xFF, 0xFE, 0x00, 0xDC, 0x41, 0x00], 2).is_err());
    }
}
