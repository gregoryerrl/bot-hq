//! Prompt excerpts for a focus file too long to inline. The source is the
//! same file as for short prompts, with any write-time masking already in it.

/// Keep the opening contract and scope overview.
const HEAD_BYTES: usize = 8 * 1024;
/// Leave most of the space for recent additions and corrections.
const TAIL_BYTES: usize = 48 * 1024;
/// Bound the index even when the document is mostly headings.
const MAP_BYTES: usize = 12 * 1024;
/// A section larger than this needs landmarks of its own.
const LARGE_SECTION_BYTES: usize = 32 * 1024;
/// A pasted paragraph in a heading must not crowd out other scopes.
const TITLE_CHARS: usize = 120;

struct Heading<'a> {
    line: usize,
    title: &'a str,
}

struct Scope<'a> {
    heading: Heading<'a>,
    bytes: usize,
    children: Vec<Heading<'a>>,
}

fn scopes(body: &str) -> Vec<Scope<'_>> {
    // Only ASCII indentation and list markers precede a fence. Tabs
    // advance to the next multiple of four, including after a marker.
    let columns = |s: &str| s.bytes().fold(0usize, |n, b| n + if b == b'\t' { 4 - n % 4 } else { 1 });
    let mut scopes = Vec::new();
    let mut current: Option<Scope<'_>> = None;
    let mut fence: Option<(&str, usize)> = None;
    for (i, raw) in body.split_inclusive('\n').enumerate() {
        let line = raw.trim_end_matches(['\r', '\n']);
        let left = line.trim_start_matches([' ', '\t']);
        let indent = columns(&line[..line.len() - left.len()]);
        // Leaving a list item ends its code block. Process this line again
        // at the document margin, including a heading immediately after it.
        if fence.is_some_and(|(_, item)| indent < item) && !left.trim().is_empty() {
            fence = None;
        }
        let margin = if indent <= 3 { left } else { "" };
        let parts = margin.split_once([' ', '\t']);
        let (code, item) = match parts {
            Some((m, rest)) if matches!(m, "-" | "+" | "*") || m.strip_suffix(['.', ')'])
                .is_some_and(|n| (1..=9).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit())) => {
                let content = rest.trim_start_matches([' ', '\t']);
                (content, columns(&line[..line.len() - content.len()]))
            }
            _ => (margin, 0),
        };
        if let Some((open, base)) = fence {
            // A shorter run, a different mark or trailing code cannot close it.
            if indent <= base + 3
                && left.starts_with(open)
                && left.trim_end().bytes().all(|b| b == open.as_bytes()[0])
            {
                fence = None;
            }
        } else if code.starts_with("```") || code.starts_with("~~~") {
            let mark = code.as_bytes()[0];
            let n = code.bytes().take_while(|b| *b == mark).count();
            if mark != b'`' || !code[n..].contains('`') {
                fence = Some((&code[..n], item));
            }
        } else if let Some((level, title)) = parts {
            let heading = Heading { line: i + 1, title: title.trim() };
            if matches!(level, "#" | "##") {
                scopes.extend(current.take());
                current = (level == "##").then(|| Scope { heading, bytes: 0, children: Vec::new() });
            } else if let ("###", Some(scope)) = (level, &mut current) {
                scope.children.push(heading);
            }
        }
        if let Some(scope) = &mut current {
            scope.bytes += raw.len();
        }
    }
    scopes.extend(current);
    scopes
}

fn title(text: &str, limit: usize) -> String {
    let mut short: String = text.chars().take(limit).collect();
    if short.len() < text.len() {
        short.pop();
        short.push('…');
    }
    short
}

fn focus_map(body: &str) -> String {
    let scopes = scopes(body);
    let children = || {
        scopes
            .iter()
            .rev()
            .filter(|s| s.bytes > LARGE_SECTION_BYTES)
            .flat_map(|s| s.children.iter().rev())
    };
    let total = scopes.len() + children().count();
    let footer = |left| format!("{left} headings omitted\n[End of focus map]");
    let limit = MAP_BYTES - footer(total).len();
    let mut out =
        String::from("[… TRUNCATED — middle omitted. Focus map (lines at spawn, KB rounded up)]\n");
    let start = out.len();
    // Prefer a shorter name for every scope over dropping later scopes.
    // Even the line numbers alone can exceed the cap on a pathological file.
    let mut width = TITLE_CHARS;
    let mut shown;
    loop {
        out.truncate(start);
        shown = 0;
        for scope in &scopes {
            let h = &scope.heading;
            let row = format!(
                "L{} · {} KB · ## {}\n",
                h.line,
                scope.bytes.div_ceil(1024),
                title(h.title, width)
            );
            if out.len() + row.len() > limit {
                break;
            }
            out.push_str(&row);
            shown += 1;
        }
        if shown == scopes.len() || width == 1 {
            break;
        }
        width /= 2;
    }
    if shown == scopes.len() {
        for h in children() {
            let row = format!("L{} · ### {}\n", h.line, title(h.title, TITLE_CHARS));
            if out.len() + row.len() > limit {
                break;
            }
            out.push_str(&row);
            shown += 1;
        }
    }
    out.push_str(&footer(total - shown));
    out
}

/// Cut at newlines in the byte windows. A window containing only part
/// of one long line contributes nothing. Both slices are UTF-8 by construction.
pub(super) fn excerpts(body: &str) -> String {
    let bytes = body.as_bytes();
    let head = bytes[..HEAD_BYTES]
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |i| i + 1);
    let start = bytes.len() - TAIL_BYTES;
    let tail = bytes[start - 1..]
        .iter()
        .position(|b| *b == b'\n')
        .map_or(bytes.len(), |i| start + i);
    format!(
        "{}\n{}\n\n{}",
        &body[..head],
        focus_map(body),
        &body[tail..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_scopes_follow_list_fences_and_heading_indentation() {
        let cases = [
            ("## A\n- ```rust\n  ## fake\n  ```\n## B\n", [31, 5], 5, None),
            ("## A\n* ~~~\n\n  ### fake\n  ~~~\n## B\n", [29, 5], 6, None),
            ("## A\n1. ```\n   ## fake\n   ```\n## B\n", [30, 5], 5, None),
            ("## A\n10) ~~~\n    ## fake\n    ~~~\n## B\n", [33, 5], 5, None),
            ("## A\n- ```\n  ## fake\n\n  ### fake\n## B\n", [33, 5], 6, None),
            ("## A\n```\n## fake\n```\n## B\n", [21, 5], 5, None),
            ("  ## A\n   ###\tchild\n    ## fake\n##\tB\n", [32, 5], 4, Some((2, "child"))),
            ("## A\ntext\n #\tNext\n## B\n", [10, 5], 4, None),
            ("## A\n1.\t```\n   ## B\n", [12, 8], 3, None),
        ];
        let mut failures = Vec::new();
        for (body, [first, last], next, child) in cases {
            let parsed = scopes(body);
            let rows: Vec<_> = parsed.iter().map(|s| (s.heading.title, s.heading.line, s.bytes)).collect();
            let children: Vec<_> = parsed.iter().flat_map(|s| &s.children).map(|h| (h.line, h.title)).collect();
            if rows != [("A", 1, first), ("B", next, last)] || children != child.into_iter().collect::<Vec<_>>() {
                failures.push((body, rows, children));
            }
        }
        assert!(failures.is_empty(), "{failures:?}");
    }
}
