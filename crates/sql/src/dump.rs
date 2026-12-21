//! Text helpers for SQL dumps: definitions as the server shows them are made portable and put
//! in an order the restore can follow.

use crate::{Dialect, quote_ident};

/// MySQL: remove `DEFINER=user@host` from a `CREATE … VIEW/PROCEDURE/FUNCTION/TRIGGER/EVENT`
/// head. A dump carries no users (KONZEPT 9.12); the object then belongs to whoever restores
/// it, and the restore needs no SUPER privilege. Text without a definer comes back unchanged.
pub fn strip_definer(ddl: &str) -> String {
    let upper = ddl.to_ascii_uppercase();
    // Only in the head: before the body a definer clause can stand nowhere else.
    let head_end = ["VIEW", "PROCEDURE", "FUNCTION", "TRIGGER", "EVENT"]
        .iter()
        .filter_map(|k| find_word(&upper, k))
        .min()
        .unwrap_or(0);
    let Some(start) = upper.get(..head_end).and_then(|h| h.find("DEFINER")) else {
        return ddl.to_string();
    };
    let bytes = ddl.as_bytes();
    let mut i = start + "DEFINER".len();
    i = skip_space(bytes, i);
    if bytes.get(i) != Some(&b'=') {
        return ddl.to_string();
    }
    i = skip_space(bytes, i + 1);
    // user[@host]; each part quoted (`x`, 'x', "x") or plain; or CURRENT_USER[()].
    i = skip_name(bytes, i);
    if bytes.get(i) == Some(&b'(') && bytes.get(i + 1) == Some(&b')') {
        i += 2;
    }
    if bytes.get(i) == Some(&b'@') {
        i = skip_name(bytes, i + 1);
    }
    let end = skip_space(bytes, i);
    match (ddl.get(..start), ddl.get(end..)) {
        (Some(a), Some(b)) => format!("{a}{b}"),
        _ => ddl.to_string(),
    }
}

/// Byte position of `word` standing alone (not part of a longer name).
fn find_word(upper: &str, word: &str) -> Option<usize> {
    let b = upper.as_bytes();
    let is_name = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
    let mut from = 0;
    while let Some(p) = upper.get(from..).and_then(|s| s.find(word)) {
        let at = from + p;
        let end = at + word.len();
        let before = at == 0 || !is_name(b[at - 1]);
        let after = end >= b.len() || !is_name(b[end]);
        if before && after {
            return Some(at);
        }
        from = end;
    }
    None
}

fn skip_space(b: &[u8], mut i: usize) -> usize {
    while b.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

fn skip_name(b: &[u8], mut i: usize) -> usize {
    match b.get(i) {
        Some(&q @ (b'`' | b'\'' | b'"')) => {
            i += 1;
            while let Some(&c) = b.get(i) {
                i += 1;
                if c == q {
                    // A doubled quote stands for itself.
                    if b.get(i) == Some(&q) {
                        i += 1;
                    } else {
                        break;
                    }
                }
            }
            i
        }
        _ => {
            while b
                .get(i)
                .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'.' | b'%' | b'-'))
            {
                i += 1;
            }
            i
        }
    }
}

/// Views in an order where each comes after the views it reads (MySQL shows no dependency list
/// on every version): a view goes first when its text names no view still waiting. Cycles or
/// look-alike names fall back to the given order.
pub fn order_views(views: Vec<(String, String)>, d: Dialect) -> Vec<(String, String)> {
    let mut waiting = views;
    let mut out = Vec::with_capacity(waiting.len());
    while !waiting.is_empty() {
        let pick = (0..waiting.len()).find(|&i| {
            let text = &waiting[i].1;
            !waiting
                .iter()
                .enumerate()
                .any(|(j, (name, _))| j != i && text.contains(&quote_ident(name, d)))
        });
        out.push(waiting.remove(pick.unwrap_or(0)));
    }
    out
}

/// MySQL: a body with `;` inside (procedure, function, trigger) between `DELIMITER` lines; the
/// delimiter is one the text does not contain.
pub fn delimited(body: &str) -> String {
    let delim = [";;", "$$", "//"]
        .into_iter()
        .find(|d| !body.contains(d))
        .unwrap_or("$$DBCRAFT$$");
    let body = body.trim_end().trim_end_matches(';').trim_end();
    format!("DELIMITER {delim}\n{body}{delim}\nDELIMITER ;\n")
}

/// A `-- ` comment; line breaks in `text` stay inside the comment.
pub fn comment(text: &str) -> String {
    text.lines()
        .map(|l| format!("-- {l}").trim_end().to_string())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definer_goes() {
        assert_eq!(
            strip_definer("CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`%` SQL SECURITY DEFINER VIEW `v` AS select 1"),
            "CREATE ALGORITHM=UNDEFINED SQL SECURITY DEFINER VIEW `v` AS select 1"
        );
        assert_eq!(
            strip_definer("CREATE DEFINER=`a``b`@`localhost` PROCEDURE `p`() BEGIN SELECT 'DEFINER=x'; END"),
            "CREATE PROCEDURE `p`() BEGIN SELECT 'DEFINER=x'; END"
        );
        assert_eq!(
            strip_definer("CREATE DEFINER=CURRENT_USER TRIGGER t BEFORE INSERT ON x FOR EACH ROW SET @a=1"),
            "CREATE TRIGGER t BEFORE INSERT ON x FOR EACH ROW SET @a=1"
        );
        assert_eq!(
            strip_definer("CREATE DEFINER=root@localhost FUNCTION f() RETURNS int RETURN 1"),
            "CREATE FUNCTION f() RETURNS int RETURN 1"
        );
        // Only the head counts; nothing to strip stays as it is.
        let body = "CREATE VIEW `v` AS select 'DEFINER=`x`@`y`' AS a";
        assert_eq!(strip_definer(body), body);
        assert_eq!(strip_definer(""), "");
        assert_eq!(strip_definer("CREATE DEFINER"), "CREATE DEFINER");
    }

    #[test]
    fn views_after_their_sources() {
        let v = |n: &str, t: &str| (n.to_string(), t.to_string());
        let out = order_views(
            vec![
                v("top", "select * from `mid`"),
                v("mid", "select * from `base`"),
                v("base", "select * from `t`"),
                v("loop_a", "select * from `loop_b`"),
                v("loop_b", "select * from `loop_a`"),
            ],
            Dialect::MySql,
        );
        let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["base", "mid", "top", "loop_a", "loop_b"]);
    }

    #[test]
    fn delimiter_not_in_body() {
        assert_eq!(
            delimited("CREATE PROCEDURE p() BEGIN SELECT 1; END;"),
            "DELIMITER ;;\nCREATE PROCEDURE p() BEGIN SELECT 1; END;;\nDELIMITER ;\n"
        );
        assert!(delimited("BEGIN SELECT ';;'; END").starts_with("DELIMITER $$\n"));
        assert_eq!(comment("a\n\nb"), "-- a\n--\n-- b\n");
    }
}
