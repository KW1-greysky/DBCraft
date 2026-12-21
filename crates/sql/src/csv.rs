//! CSV reading for the import (RFC 4180): quoted fields may hold the delimiter, `""` and line
//! breaks; records end with LF or CRLF. Resumable like [`crate::script::split_script`]: the
//! caller hands in the text read so far and gets the complete records plus how much text they
//! used; a record cut by the chunk end waits for the next chunk. No IO.

/// One field and whether it was quoted (an unquoted empty field can mean NULL, `""` cannot).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub text: String,
    pub quoted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Line the record starts on (1-based, counted from the `line` handed to [`parse`]).
    pub line: u64,
    pub fields: Vec<Field>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub records: Vec<Record>,
    /// Bytes of the text used by `records` (and skipped empty lines).
    pub consumed: usize,
    /// Line of the first byte after `consumed`.
    pub next_line: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CsvError {
    /// A closing quote followed by something other than the delimiter or a line break.
    TextAfterQuote { line: u64 },
    /// The file ends inside a quoted field.
    Unterminated { line: u64 },
}

/// Delimiters the import knows; all ASCII.
pub const DELIMITERS: [u8; 4] = *b",;\t|";

/// The delimiter of a file from its first line: the candidate seen most often outside quotes
/// (`,` when none is seen).
pub fn guess_delimiter(text: &str) -> u8 {
    let mut counts = [0usize; DELIMITERS.len()];
    let mut quoted = false;
    for b in text.bytes() {
        match b {
            b'"' => quoted = !quoted,
            b'\n' if !quoted => break,
            _ if !quoted => {
                if let Some(i) = DELIMITERS.iter().position(|d| *d == b)
                    && let Some(c) = counts.get_mut(i)
                {
                    *c += 1;
                }
            }
            _ => {}
        }
    }
    let mut best = (b',', 0);
    for (d, n) in DELIMITERS.iter().zip(counts) {
        if n > best.1 {
            best = (*d, n);
        }
    }
    best.0
}

fn newlines(s: &str) -> u64 {
    s.bytes().filter(|b| *b == b'\n').count() as u64
}

/// Parse the complete records of `text`. `line` = line of the first byte; `eof` = no more text
/// comes (the last record needs no line break then). Empty lines are skipped.
pub fn parse(text: &str, delimiter: u8, line: u64, eof: bool) -> Result<Parsed, CsvError> {
    let b = text.as_bytes();
    let len = b.len();
    let mut out = Parsed {
        records: Vec::new(),
        consumed: 0,
        next_line: line,
    };
    let mut pos = 0usize;
    let mut at_line = line;
    // Slices below start and end at ASCII bytes (delimiter, quote, line break), so they are
    // always on char boundaries.
    let slice = |a: usize, z: usize| text.get(a..z).unwrap_or("");
    'records: while pos < len {
        let start_line = at_line;
        let mut fields = Vec::new();
        let mut i = pos;
        let end = loop {
            if b.get(i) == Some(&b'"') {
                let mut s = String::new();
                let mut seg = i + 1;
                let mut j = i + 1;
                // Find the closing quote; `""` is one quote.
                let close = loop {
                    let Some(q) = b
                        .get(j..)
                        .and_then(|r| r.iter().position(|c| *c == b'"'))
                        .map(|q| q + j)
                    else {
                        if eof {
                            return Err(CsvError::Unterminated { line: start_line });
                        }
                        break 'records;
                    };
                    match b.get(q + 1) {
                        Some(b'"') => {
                            s.push_str(slice(seg, q + 1));
                            j = q + 2;
                            seg = j;
                        }
                        None if !eof => break 'records,
                        _ => {
                            s.push_str(slice(seg, q));
                            break q;
                        }
                    }
                };
                fields.push(Field { text: s, quoted: true });
                i = close + 1;
                match b.get(i) {
                    Some(c) if *c == delimiter => i += 1,
                    Some(b'\n') => break i + 1,
                    Some(b'\r') if b.get(i + 1) == Some(&b'\n') => break i + 2,
                    Some(b'\r') if i + 1 == len && !eof => break 'records,
                    Some(b'\r') if i + 1 == len => break len,
                    None if eof => break len,
                    None => break 'records,
                    Some(_) => {
                        return Err(CsvError::TextAfterQuote {
                            line: start_line + newlines(slice(pos, i)),
                        });
                    }
                }
            } else {
                let next = b
                    .get(i..)
                    .and_then(|r| r.iter().position(|c| *c == delimiter || *c == b'\n'))
                    .map(|k| k + i);
                match next {
                    Some(k) if b.get(k) == Some(&delimiter) => {
                        fields.push(Field {
                            text: slice(i, k).to_string(),
                            quoted: false,
                        });
                        i = k + 1;
                    }
                    Some(k) => {
                        let f = slice(i, k);
                        fields.push(Field {
                            text: f.strip_suffix('\r').unwrap_or(f).to_string(),
                            quoted: false,
                        });
                        break k + 1;
                    }
                    None if eof => {
                        let f = slice(i, len);
                        fields.push(Field {
                            text: f.strip_suffix('\r').unwrap_or(f).to_string(),
                            quoted: false,
                        });
                        break len;
                    }
                    None => break 'records,
                }
            }
        };
        at_line = start_line + newlines(slice(pos, end));
        pos = end;
        out.consumed = end;
        out.next_line = at_line;
        let blank = matches!(fields.as_slice(), [f] if f.text.is_empty() && !f.quoted);
        if !blank {
            out.records.push(Record {
                line: start_line,
                fields,
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(p: &Parsed) -> Vec<Vec<String>> {
        p.records
            .iter()
            .map(|r| r.fields.iter().map(|f| f.text.clone()).collect())
            .collect()
    }

    /// Parse in pieces of `chunk` bytes (on char boundaries), as the import does.
    fn chunked(text: &str, d: u8, chunk: usize) -> Result<Vec<Record>, CsvError> {
        let mut pending = String::new();
        let mut line = 1;
        let mut out = Vec::new();
        let mut rest = text;
        loop {
            let mut cut = chunk.min(rest.len());
            while !rest.is_char_boundary(cut) {
                cut += 1;
            }
            let (piece, tail) = rest.split_at(cut);
            pending.push_str(piece);
            rest = tail;
            let eof = rest.is_empty();
            let p = parse(&pending, d, line, eof)?;
            out.extend(p.records);
            pending.drain(..p.consumed);
            line = p.next_line;
            if eof {
                return Ok(out);
            }
        }
    }

    #[test]
    fn quotes_line_breaks_and_empty_fields() -> Result<(), CsvError> {
        let src = "id;note;x\r\n1;\"a;b \"\"c\"\"\";\r\n\r\n2;\"two\nlines\";\"\"\n3;plain\"quote;z";
        let p = parse(src, b';', 1, true)?;
        assert_eq!(
            texts(&p),
            vec![
                vec!["id", "note", "x"],
                vec!["1", "a;b \"c\"", ""],
                vec!["2", "two\nlines", ""],
                vec!["3", "plain\"quote", "z"],
            ]
        );
        let lines: Vec<u64> = p.records.iter().map(|r| r.line).collect();
        assert_eq!(lines, vec![1, 2, 4, 6]);
        // Empty unquoted vs. quoted empty.
        let r = p.records.get(2).map(|r| r.fields.clone()).unwrap_or_default();
        assert!(r.get(2).is_some_and(|f| f.quoted && f.text.is_empty()));
        let r = p.records.get(1).map(|r| r.fields.clone()).unwrap_or_default();
        assert!(r.get(2).is_some_and(|f| !f.quoted && f.text.is_empty()));
        for chunk in [1, 2, 3, 7, 100] {
            assert_eq!(chunked(src, b';', chunk)?, p.records, "chunk {chunk}");
        }
        Ok(())
    }

    #[test]
    fn incomplete_record_waits_for_more() -> Result<(), CsvError> {
        let p = parse("a,b\n1,\"x\ny", b',', 1, false)?;
        assert_eq!(texts(&p), vec![vec!["a", "b"]]);
        assert_eq!((p.consumed, p.next_line), (4, 2));
        // Without eof the last line may still grow.
        let p = parse("a,b\n1,2", b',', 1, false)?;
        assert_eq!(p.records.len(), 1);
        let p = parse("a,b\n1,2", b',', 1, true)?;
        assert_eq!(texts(&p), vec![vec!["a", "b"], vec!["1", "2"]]);
        // A trailing delimiter is one more empty field.
        let p = parse("1,\n", b',', 1, true)?;
        assert_eq!(texts(&p), vec![vec!["1", ""]]);
        Ok(())
    }

    #[test]
    fn errors_name_the_line() {
        assert_eq!(
            parse("a\n\"x\"y,1\n", b',', 1, true),
            Err(CsvError::TextAfterQuote { line: 2 })
        );
        assert_eq!(
            parse("a\n\"open\n", b',', 1, true),
            Err(CsvError::Unterminated { line: 2 })
        );
    }

    #[test]
    fn delimiter_is_guessed_from_the_first_line() {
        assert_eq!(guess_delimiter("a;b;c\n1,2,3,4,5"), b';');
        assert_eq!(guess_delimiter("a\tb\n"), b'\t');
        assert_eq!(guess_delimiter("\"x;y\",b"), b',');
        assert_eq!(guess_delimiter("single"), b',');
    }
}
