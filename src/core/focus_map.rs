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
    let mut scopes = Vec::new();
    let mut current: Option<Scope<'_>> = None;
    let mut fence: Option<&str> = None;
    for (i, raw) in body.split_inclusive('\n').enumerate() {
        let line = raw.trim_end_matches(['\r', '\n']);
        let left = line.trim_start_matches(' ');
        let heading = |title| Heading { line: i + 1, title };
        if let Some(open) = fence {
            // A shorter run, a different mark or trailing code cannot close it.
            if left.len() + 3 >= line.len()
                && left.starts_with(open)
                && left.trim_end().bytes().all(|b| b == open.as_bytes()[0])
            {
                fence = None;
            }
        } else if left.len() + 3 >= line.len()
            && (left.starts_with("```") || left.starts_with("~~~"))
        {
            let mark = left.as_bytes()[0];
            let n = left.bytes().take_while(|b| *b == mark).count();
            if mark != b'`' || !left[n..].contains('`') {
                fence = Some(&left[..n]);
            }
        } else if line.starts_with("# ") || line.starts_with("## ") {
            scopes.extend(current.take());
            if let Some(title) = line.strip_prefix("## ") {
                current = Some(Scope {
                    heading: heading(title.trim()),
                    bytes: 0,
                    children: Vec::new(),
                });
            }
        } else if let (Some(scope), Some(title)) = (&mut current, line.strip_prefix("### ")) {
            scope.children.push(heading(title.trim()));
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
