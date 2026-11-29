//! Web-link detection in one line of text.
//!
//! A link starts at `http://` or `https://` (ASCII case-insensitive) and runs
//! forward over URL-safe characters. Nothing else is a link: no bare
//! `www.example.com`, no `mailto:`, `file:`, `ftp:` or other scheme.
//!
//! The forward scan accepts ASCII graphic characters other than `<`, `>`,
//! `"` and `` ` ``, and non-ASCII alphanumeric characters other than the four
//! invisible Hangul fillers (U+115F, U+1160, U+3164, U+FFA0). It stops at
//! whitespace, control characters, those delimiters and fillers, any other
//! non-ASCII character (curly quotes, symbols, bidi and zero-width format
//! characters), and at a `)`, `]` or `}` with no unmatched opener of its kind
//! earlier in the link. Trailing `.`, `,`, `;`, `:`, `!`, `?`, `'` and `*` are
//! then trimmed, repeatedly, and at least one character must remain after
//! `://`. A scheme inside a link starts no second link.
//!
//! All positions are char indices into the line, never byte offsets.

use std::ops::Range;

/// The recognised link schemes, including the `://` separator.
const SCHEMES: [&str; 2] = ["https://", "http://"];

/// Invisible Hangul filler characters. They are alphabetic, so the scan
/// stops on them explicitly before the alphanumeric accept.
const HANGUL_FILLERS: [char; 4] = ['\u{115F}', '\u{1160}', '\u{3164}', '\u{FFA0}'];

/// Returns the char range of every link in `line`, a single logical line
/// without its newline, in order of appearance.
pub fn find_links(line: &str) -> Vec<Range<usize>> {
    if !line.contains("://") {
        return Vec::new();
    }
    let chars: Vec<char> = line.chars().collect();
    let mut links = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let Some(scheme_len) = scheme_len_at(&chars, i) else {
            i += 1;
            continue;
        };
        let body_start = i + scheme_len;
        let scan_end = scan_link_body(&chars, body_start);
        let end = trim_trailing_punctuation(&chars, body_start, scan_end);
        if end > body_start {
            links.push(i..end);
        }
        i = scan_end;
    }
    links
}

/// Returns the link in `line` whose char range holds the column `col`.
///
/// The hit rule is `start <= col <= end`, where `end` is the column just
/// past the link's last char. A caret column rounds to the nearest char
/// boundary, so the inclusive end accepts a click on either half of the
/// link's first and last chars, and the near half of the char just outside
/// the link also hits. `col` is a char column within `line`; the function
/// knows nothing of screen rows or margins.
pub fn link_at(line: &str, col: usize) -> Option<&str> {
    let range = find_links(line)
        .into_iter()
        .find(|range| range.start <= col && col <= range.end)?;
    let start = byte_offset(line, range.start);
    let end = byte_offset(line, range.end);
    // Both offsets come from `char_indices`, so they are char boundaries and
    // `get` always returns the slice; `None` would mean no link to open.
    line.get(start..end)
}

/// Returns the length in chars of the scheme starting at `start`, or `None`
/// when no recognised scheme starts there.
fn scheme_len_at(chars: &[char], start: usize) -> Option<usize> {
    SCHEMES.iter().find_map(|scheme| {
        let candidate = chars.get(start..start + scheme.len())?;
        let matches = candidate
            .iter()
            .zip(scheme.chars())
            .all(|(have, want)| have.eq_ignore_ascii_case(&want));
        matches.then_some(scheme.len())
    })
}

/// Scans forward from `start` over link characters and returns the index of
/// the first char that ends the link (or the line length).
fn scan_link_body(chars: &[char], start: usize) -> usize {
    let mut open_parens = 0usize;
    let mut open_brackets = 0usize;
    let mut open_braces = 0usize;
    let mut i = start;
    while let Some(&ch) = chars.get(i) {
        let depth = match ch {
            ')' => Some(&mut open_parens),
            ']' => Some(&mut open_brackets),
            '}' => Some(&mut open_braces),
            _ => None,
        };
        if let Some(depth) = depth {
            if *depth == 0 {
                break;
            }
            *depth -= 1;
        } else if !is_link_char(ch) {
            break;
        }
        match ch {
            '(' => open_parens += 1,
            '[' => open_brackets += 1,
            '{' => open_braces += 1,
            _ => {}
        }
        i += 1;
    }
    i
}

/// Returns true when `ch` may appear inside a link body. Closing brackets
/// are handled by the caller, which tracks their openers.
fn is_link_char(ch: char) -> bool {
    if ch.is_ascii() {
        return ch.is_ascii_graphic() && !matches!(ch, '<' | '>' | '"' | '`');
    }
    !HANGUL_FILLERS.contains(&ch) && ch.is_alphanumeric()
}

/// Drops trailing sentence punctuation from `start..end`, repeatedly, and
/// returns the new end. Never moves before `start`.
fn trim_trailing_punctuation(chars: &[char], start: usize, mut end: usize) -> usize {
    while end > start
        && matches!(
            chars[end - 1],
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*'
        )
    {
        end -= 1;
    }
    end
}

/// Returns the byte offset of char index `char_idx` in `line`, or the line's
/// byte length when the index is at or past the end.
fn byte_offset(line: &str, char_idx: usize) -> usize {
    line.char_indices()
        .nth(char_idx)
        .map_or(line.len(), |(byte, _)| byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links_text(line: &str) -> Vec<String> {
        find_links(line)
            .into_iter()
            .map(|range| line.chars().skip(range.start).take(range.len()).collect())
            .collect()
    }

    #[test]
    fn find_links_detects_http_and_https_schemes() {
        let cases = [
            ("http://example.com", "http://example.com"),
            ("https://example.com", "https://example.com"),
            ("HTTPS://Example.com/Path", "HTTPS://Example.com/Path"),
            ("go to hTtP://x.org now", "hTtP://x.org"),
        ];

        for (line, expected) in cases {
            assert_eq!(
                links_text(line),
                vec![expected.to_string()],
                "line {line:?}"
            );
        }
    }

    #[test]
    fn find_links_ignores_text_that_is_not_a_web_link() {
        let lines = [
            "www.example.com",
            "example.com",
            "mailto:a@b.org",
            "file:///etc/hosts",
            "ftp://x.org",
            "javascript:alert(1)",
            "https://",
            "https://.",
            "see https:// here",
            "",
        ];

        for line in lines {
            assert!(find_links(line).is_empty(), "line {line:?}");
        }
    }

    #[test]
    fn find_links_stops_at_closers_and_delimiters_without_an_opener() {
        let cases = [
            ("(see https://x.org/a)", vec!["https://x.org/a"]),
            ("[t](https://x.org)", vec!["https://x.org"]),
            (
                "https://en.wikipedia.org/wiki/Rust_(programming_language)",
                vec!["https://en.wikipedia.org/wiki/Rust_(programming_language)"],
            ),
            (
                "[https://a.org](https://b.org)",
                vec!["https://a.org", "https://b.org"],
            ),
            ("{https://x.org/{a}}", vec!["https://x.org/{a}"]),
            ("[https://x.org/a[0]]", vec!["https://x.org/a[0]"]),
            ("<https://x.org>", vec!["https://x.org"]),
            ("\"https://x.org\"", vec!["https://x.org"]),
            ("`https://x.org`", vec!["https://x.org"]),
            ("'https://x.org'", vec!["https://x.org"]),
        ];

        for (line, expected) in cases {
            assert_eq!(links_text(line), expected, "line {line:?}");
        }
    }

    #[test]
    fn find_links_trims_trailing_punctuation_repeatedly() {
        let cases = [
            ("https://x.org/a.", "https://x.org/a"),
            ("https://x.org/a,", "https://x.org/a"),
            ("https://x.org/a?!", "https://x.org/a"),
            ("https://x.org/a.'", "https://x.org/a"),
            ("https://x.org/a;:*", "https://x.org/a"),
            ("https://x.org/?q=1", "https://x.org/?q=1"),
        ];

        for (line, expected) in cases {
            assert_eq!(
                links_text(line),
                vec![expected.to_string()],
                "line {line:?}"
            );
        }
    }

    #[test]
    fn find_links_stops_at_whitespace_format_chars_and_hangul_fillers() {
        let stops = [
            ' ', '\t', '\u{202E}', '\u{200B}', '\u{115F}', '\u{1160}', '\u{3164}', '\u{FFA0}',
            '\u{201D}', '\u{00A0}',
        ];

        for stop in stops {
            let line = format!("https://x.org/a{stop}b");

            assert_eq!(
                links_text(&line),
                vec!["https://x.org/a".to_string()],
                "stop {stop:?}"
            );
        }
    }

    #[test]
    fn find_links_keeps_non_ascii_letters() {
        let line = "https://pt.wikipedia.org/wiki/São_Paulo";

        assert_eq!(links_text(line), vec![line.to_string()]);
    }

    #[test]
    fn find_links_returns_every_link_on_the_line() {
        let line = "a https://a.org b http://b.org/x c";

        let ranges = find_links(line);

        assert_eq!(ranges, vec![2..15, 18..32]);
    }

    #[test]
    fn find_links_keeps_a_scheme_in_a_query_string_inside_one_link() {
        let line = "https://a.org/?next=https://b.org";

        assert_eq!(find_links(line), vec![0..line.len()]);
    }

    #[test]
    fn find_links_reports_char_columns_after_multi_byte_chars() {
        let line = "çé日本 https://x.org";

        assert_eq!(find_links(line), vec![5..18]);
    }

    #[test]
    fn find_links_handles_multi_byte_chars_around_a_partial_scheme() {
        let lines = ["ééhttpé://x", "日http:/本", "ht日tps://x", "httpś://x.org"];

        for line in lines {
            assert!(find_links(line).is_empty(), "line {line:?}");
        }
    }

    #[test]
    fn link_at_hits_from_the_first_column_through_the_end_column() {
        let line = "see https://x.org now";

        for col in [4, 10, 16, 17] {
            assert_eq!(link_at(line, col), Some("https://x.org"), "col {col}");
        }
    }

    #[test]
    fn link_at_misses_one_char_before_and_after_the_link() {
        let line = "see https://x.org now";

        for col in [3, 18] {
            assert_eq!(link_at(line, col), None, "col {col}");
        }
    }

    #[test]
    fn link_at_picks_the_link_under_each_column() {
        let line = "[https://a.org](https://b.org)";

        assert_eq!(link_at(line, 5), Some("https://a.org"));
        assert_eq!(link_at(line, 20), Some("https://b.org"));
    }

    #[test]
    fn link_at_returns_none_past_the_line_end_and_on_an_empty_line() {
        assert_eq!(link_at("https://x.org", 40), None);
        assert_eq!(link_at("", 0), None);
    }

    #[test]
    fn link_at_slices_on_char_boundaries_after_multi_byte_chars() {
        let line = "日本 https://x.org/ação ok";

        assert_eq!(link_at(line, 5), Some("https://x.org/ação"));
    }
}
