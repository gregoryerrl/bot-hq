//! Terminal output as the screen shows it, for the text agents quote.
//!
//! The session terminal's tools (removed 2026-12) returned the PTY's bytes as they came:
//! colour and mode escapes (`[1m[7m%[27m…`), zsh's prompt redraw (a `%`, a
//! row of spaces, `\r`, the prompt again) and its echo of a typed line
//! (`p\bpython3`) — and that text is what agents paste into chat and IPAV
//! docs as evidence. [`render_plain`] replays the bytes onto lines the way a
//! terminal draws them, without emulating a screen: escapes are dropped, `\r`
//! and `\b` move the cursor so later text overwrites, and erase-to-end-of-line
//! truncates. Lines stay logical (no wrapping at the terminal's width), and a
//! full-screen program (vim, less) is not emulated.

/// `bytes` (lossy UTF-8) rendered to plain lines, trailing spaces trimmed.
pub fn render_plain(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let chars: Vec<char> = text.chars().collect();
    let mut done: Vec<String> = Vec::new();
    let mut line: Vec<char> = Vec::new();
    let mut col = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            '\n' => {
                done.push(finish(&line));
                line.clear();
                col = 0;
            }
            '\r' => col = 0,
            '\u{8}' => col = col.saturating_sub(1),
            '\t' => col = (col / 8 + 1) * 8,
            '\u{1b}' => i = escape(&chars, i, &mut line, &mut col),
            c if c.is_control() => {}
            c => {
                if col < line.len() {
                    line[col] = c;
                } else {
                    line.resize(col, ' ');
                    line.push(c);
                }
                col += 1;
            }
        }
    }
    done.push(finish(&line));
    done.join("\n")
}

fn finish(line: &[char]) -> String {
    line.iter().collect::<String>().trim_end().to_string()
}

/// Handle the escape sequence whose `ESC` was just read; `i` is the index
/// after it. Returns the index after the sequence.
fn escape(chars: &[char], mut i: usize, line: &mut Vec<char>, col: &mut usize) -> usize {
    let Some(&kind) = chars.get(i) else { return i };
    i += 1;
    match kind {
        '[' => {
            // CSI: parameters, intermediates, one final byte.
            let start = i;
            while chars.get(i).is_some_and(|c| ('\u{30}'..='\u{3f}').contains(c)) {
                i += 1;
            }
            let params: String = chars[start..i].iter().collect();
            while chars.get(i).is_some_and(|c| ('\u{20}'..='\u{2f}').contains(c)) {
                i += 1;
            }
            let Some(&last) = chars.get(i) else { return i };
            i += 1;
            let n = |default: usize| params.split(';').next().and_then(|p| p.parse::<usize>().ok()).unwrap_or(default);
            match last {
                // Erase in line / in display — this line's part of it.
                'K' | 'J' => match n(0) {
                    0 => line.truncate(*col),
                    1 => {
                        for cell in line.iter_mut().take(*col + 1) {
                            *cell = ' ';
                        }
                    }
                    _ => line.clear(),
                },
                'C' => *col += n(1).max(1),
                'D' => *col = col.saturating_sub(n(1).max(1)),
                'G' => *col = n(1).max(1) - 1,
                _ => {}
            }
            i
        }
        // OSC, DCS, SOS, PM, APC: a string ended by BEL or ST (`ESC \`).
        ']' | 'P' | 'X' | '^' | '_' => {
            while let Some(&c) = chars.get(i) {
                i += 1;
                if c == '\u{7}' {
                    break;
                }
                if c == '\u{1b}' && chars.get(i) == Some(&'\\') {
                    i += 1;
                    break;
                }
            }
            i
        }
        // `ESC ( B` and the like: intermediates, then one final byte.
        c if ('\u{20}'..='\u{2f}').contains(&c) => {
            while chars.get(i).is_some_and(|c| ('\u{20}'..='\u{2f}').contains(c)) {
                i += 1;
            }
            i + usize::from(i < chars.len())
        }
        // `ESC =`, `ESC 7`, `ESC M`…: one byte.
        _ => i,
    }
}

/// `bytes` rendered as the SCREEN shows them: a grid `cols` wide, on which
/// the cursor is moved up and down as well as along a line. For a program
/// that redraws in place (Claude Code's prompts move the cursor up over what
/// they drew and write it anew): [`render_plain`] puts such a redraw below
/// what it replaces, and which choice a prompt marks cannot be read from it.
///
/// What is kept is every line that was printed, the newest `rows` of them
/// being the screen: a cursor moved up stops at the screen's top, and an
/// absolute position counts from it. Handled: printing with wrap at `cols`,
/// `\r` `\n` `\b` `\t`, cursor moves (`A B C D E F G H f d`), erasing
/// (`J K X`), inserting and deleting (`L M P @`), the saved cursor
/// (`ESC 7`/`ESC 8`, `CSI s`/`u`), reverse index (`ESC M`), a reset
/// (`ESC c`) and the alternate screen (`?1049`, `?47`, `?1047`), which is
/// shown while it is on and gone when it is left. Colours, modes, titles and
/// queries are dropped. Not handled: a scroll region other than the whole
/// screen, and characters that take two columns, which are counted as one.
///
/// Trailing spaces of a line and empty lines at the end are left out.
pub fn render_screen(bytes: &[u8], cols: u16, rows: u16) -> String {
    let (cols, rows) = (usize::from(cols).max(1), usize::from(rows).max(1));
    let text = String::from_utf8_lossy(bytes);
    let chars: Vec<char> = text.chars().collect();
    let mut screen = Screen { lines: vec![Vec::new()], row: 0, col: 0, cols, rows, saved: (0, 0), main: None };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            '\n' => screen.down(1, true),
            '\r' => screen.col = 0,
            '\u{8}' => screen.col = screen.col.saturating_sub(1),
            '\t' => screen.col = ((screen.col / 8 + 1) * 8).min(cols - 1),
            '\u{1b}' => i = screen.escape(&chars, i),
            c if c.is_control() => {}
            c => screen.put(c),
        }
    }
    let mut lines: Vec<String> = screen.lines.iter().map(|line| finish(line)).collect();
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join("\n")
}

/// The lines printed so far, the cursor on them, and the terminal's size.
struct Screen {
    lines: Vec<Vec<char>>,
    row: usize,
    col: usize,
    cols: usize,
    rows: usize,
    saved: (usize, usize),
    /// The lines and cursor of the main screen while the alternate one is on.
    main: Option<(Vec<Vec<char>>, usize, usize)>,
}

impl Screen {
    /// The first line of the screen: what the cursor cannot be moved above.
    fn top(&self) -> usize {
        self.lines.len().saturating_sub(self.rows)
    }

    fn line(&mut self) -> &mut Vec<char> {
        while self.lines.len() <= self.row {
            self.lines.push(Vec::new());
        }
        &mut self.lines[self.row]
    }

    /// One printed character, wrapped to the next line at the screen's width.
    fn put(&mut self, c: char) {
        if self.col >= self.cols {
            self.col = 0;
            self.down(1, true);
        }
        let col = self.col;
        let line = self.line();
        if col < line.len() {
            line[col] = c;
        } else {
            line.resize(col, ' ');
            line.push(c);
        }
        self.col += 1;
    }

    /// Down `n` lines. A line feed makes new lines below the last one; a
    /// cursor move stops at the last line there is.
    fn down(&mut self, n: usize, feed: bool) {
        let last = self.lines.len() - 1;
        self.row = if feed { self.row + n } else { (self.row + n).min(last.max(self.row)) };
        self.line();
    }

    fn up(&mut self, n: usize) {
        self.row = self.row.saturating_sub(n).max(self.top().min(self.row));
    }

    /// Handle the escape sequence whose `ESC` was just read; `i` is the
    /// index after it. Returns the index after the sequence.
    fn escape(&mut self, chars: &[char], mut i: usize) -> usize {
        let Some(&kind) = chars.get(i) else { return i };
        i += 1;
        match kind {
            '[' => {
                let start = i;
                while chars.get(i).is_some_and(|c| ('\u{30}'..='\u{3f}').contains(c)) {
                    i += 1;
                }
                let params: String = chars[start..i].iter().collect();
                while chars.get(i).is_some_and(|c| ('\u{20}'..='\u{2f}').contains(c)) {
                    i += 1;
                }
                let Some(&last) = chars.get(i) else { return i };
                i += 1;
                // A private sequence (`?`, `>`, `<`, `=`): only the alternate screen matters here.
                if let Some(private) = params.strip_prefix('?') {
                    if matches!(last, 'h' | 'l') && private.split(';').any(|mode| matches!(mode, "1049" | "1047" | "47")) {
                        self.alternate(last == 'h');
                    }
                    return i;
                }
                if params.starts_with(['>', '<', '=']) {
                    return i;
                }
                let mut given = params.split(';').map(|p| p.parse::<usize>().ok());
                let (first, second) = (given.next().flatten(), given.next().flatten());
                let n = first.unwrap_or(1).max(1);
                match last {
                    'A' => self.up(n),
                    'B' | 'e' => self.down(n, false),
                    'C' | 'a' => self.col = (self.col + n).min(self.cols - 1),
                    'D' => self.col = self.col.saturating_sub(n),
                    'E' => {
                        self.down(n, false);
                        self.col = 0;
                    }
                    'F' => {
                        self.up(n);
                        self.col = 0;
                    }
                    'G' | '`' => self.col = (n - 1).min(self.cols - 1),
                    'd' => {
                        self.row = self.top() + (n - 1).min(self.rows - 1);
                        self.line();
                    }
                    'H' | 'f' => {
                        self.row = self.top() + (n - 1).min(self.rows - 1);
                        self.col = (second.unwrap_or(1).max(1) - 1).min(self.cols - 1);
                        self.line();
                    }
                    'J' => {
                        let col = self.col;
                        match first.unwrap_or(0) {
                            0 => {
                                self.line().truncate(col);
                                let below = self.row + 1;
                                self.lines.truncate(below);
                            }
                            1 => {
                                let (top, row) = (self.top(), self.row);
                                for line in &mut self.lines[top..row] {
                                    line.clear();
                                }
                                for cell in self.line().iter_mut().take(col + 1) {
                                    *cell = ' ';
                                }
                            }
                            // The whole screen (2), and what was scrolled off it too (3).
                            _ => {
                                let top = if first == Some(3) { 0 } else { self.top() };
                                let row = self.row.max(top);
                                self.lines.truncate(top);
                                self.row = row.max(self.lines.len());
                                if first == Some(3) {
                                    self.row = 0;
                                }
                                self.line();
                            }
                        }
                    }
                    'K' => {
                        let col = self.col;
                        match first.unwrap_or(0) {
                            0 => self.line().truncate(col),
                            1 => {
                                for cell in self.line().iter_mut().take(col + 1) {
                                    *cell = ' ';
                                }
                            }
                            _ => self.line().clear(),
                        }
                    }
                    'X' => {
                        let col = self.col;
                        for cell in self.line().iter_mut().skip(col).take(n) {
                            *cell = ' ';
                        }
                    }
                    'P' => {
                        let col = self.col;
                        let line = self.line();
                        if col < line.len() {
                            line.drain(col..(col + n).min(line.len()));
                        }
                    }
                    '@' => {
                        let col = self.col;
                        let line = self.line();
                        if col <= line.len() {
                            line.splice(col..col, std::iter::repeat_n(' ', n));
                        }
                    }
                    'L' => {
                        let row = self.row;
                        self.line();
                        for _ in 0..n {
                            self.lines.insert(row, Vec::new());
                        }
                    }
                    'M' => {
                        let row = self.row;
                        self.line();
                        let end = (row + n).min(self.lines.len());
                        self.lines.drain(row..end);
                        self.line();
                    }
                    's' => self.saved = (self.row, self.col),
                    'u' => self.restore(),
                    _ => {}
                }
                i
            }
            // OSC, DCS, SOS, PM, APC: a string ended by BEL or ST (`ESC \`).
            ']' | 'P' | 'X' | '^' | '_' => {
                while let Some(&c) = chars.get(i) {
                    i += 1;
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' && chars.get(i) == Some(&'\\') {
                        i += 1;
                        break;
                    }
                }
                i
            }
            // `ESC ( B` and the like: intermediates, then one final byte.
            c if ('\u{20}'..='\u{2f}').contains(&c) => {
                while chars.get(i).is_some_and(|c| ('\u{20}'..='\u{2f}').contains(c)) {
                    i += 1;
                }
                i + usize::from(i < chars.len())
            }
            '7' => {
                self.saved = (self.row, self.col);
                i
            }
            '8' => {
                self.restore();
                i
            }
            'M' => {
                self.up(1);
                i
            }
            'D' => {
                self.down(1, true);
                i
            }
            'E' => {
                self.down(1, true);
                self.col = 0;
                i
            }
            'c' => {
                (self.lines, self.row, self.col, self.main) = (vec![Vec::new()], 0, 0, None);
                i
            }
            // `ESC =`, `ESC >` and the like: one byte.
            _ => i,
        }
    }

    fn restore(&mut self) {
        (self.row, self.col) = self.saved;
        self.col = self.col.min(self.cols - 1);
        self.line();
    }

    /// The alternate screen: an empty one while it is on, and the main one
    /// as it was once it is left.
    fn alternate(&mut self, on: bool) {
        match (on, self.main.take()) {
            (true, None) => {
                self.main = Some((std::mem::replace(&mut self.lines, vec![Vec::new()]), self.row, self.col));
                (self.row, self.col) = (0, 0);
            }
            (true, already) => self.main = already,
            (false, Some((lines, row, col))) => (self.lines, self.row, self.col) = (lines, row, col),
            (false, None) => {}
        }
    }
}

#[cfg(test)]
mod screen_tests {
    use super::render_screen;

    fn shown(s: &str) -> String {
        render_screen(s.as_bytes(), 20, 5)
    }

    /// What a line-by-line reading cannot do: a redraw in place. The cursor
    /// goes up over what was drawn, and what is written there replaces it.
    #[test]
    fn a_redraw_in_place_replaces_what_it_was_drawn_over() {
        let drawn = "> one\r\n  two\r\n";
        assert_eq!(shown(drawn), "> one\n  two");
        // Up two lines, the mark off the first, down one, the mark on the second.
        let moved = format!("{drawn}\u{1b}[2A\r \u{1b}[1B\r>\u{1b}[1B\r");
        assert_eq!(shown(&moved), "  one\n> two");
        assert_eq!(super::render_plain(moved.as_bytes()), "> one\n  two\n>", "the plain reading shows why this exists");
        // Erasing from the cursor down, and a line erased whole.
        assert_eq!(shown("a\r\nb\r\nc\u{1b}[2A\u{1b}[J"), "a");
        assert_eq!(shown("abc\r\ndef\u{1b}[1A\u{1b}[2Kx"), "   x\ndef");
    }

    #[test]
    fn the_cursor_is_placed_wraps_and_stays_on_the_screen() {
        assert_eq!(shown("\u{1b}[3;4Hx"), "\n\n   x");
        assert_eq!(shown("abc\u{1b}[5Gz\u{1b}[2Dy"), "abcyz");
        assert_eq!(shown(&"x".repeat(25)), format!("{}\n{}", "x".repeat(20), "x".repeat(5)), "a line longer than the screen is wide wraps");
        // Seven lines on a screen of five: the cursor cannot be moved above the screen's top.
        let tall: String = (1..=7).map(|n| format!("line{n}\r\n")).collect();
        assert_eq!(shown(&format!("{tall}\u{1b}[99A\rTOP")), "line1\nline2\nline3\nTOPe4\nline5\nline6\nline7");
        assert_eq!(shown(&format!("{tall}\u{1b}[HHOME")), "line1\nline2\nline3\nHOME4\nline5\nline6\nline7");
        // Saved and restored, by both spellings.
        assert_eq!(shown("ab\u{1b}7\r\ncd\u{1b}8X"), "abX\ncd");
        assert_eq!(shown("ab\u{1b}[s\r\ncd\u{1b}[uX"), "abX\ncd");
    }

    #[test]
    fn what_is_no_text_is_dropped_and_the_alternate_screen_comes_and_goes() {
        assert_eq!(shown("\u{1b}[1m\u{1b}[38;5;220mbold\u{1b}[0m \u{1b}[?2004h\u{1b}[?25ltext\u{1b}[>0q\u{1b}[?u\u{1b}[c"), "bold text");
        assert_eq!(shown("\u{1b}]8;;https://example.invalid\u{7}link\u{1b}]8;;\u{7}"), "link");
        assert_eq!(shown("main\u{1b}[?1049hfull screen\u{1b}[2J"), "", "the alternate screen, cleared");
        assert_eq!(shown("main\u{1b}[?1049hfull screen\u{1b}[?1049l!"), "main!");
        assert_eq!(shown("abcdef\u{1b}[4G\u{1b}[2P"), "abcf");
        assert_eq!(shown("abc\u{1b}[2G\u{1b}[2@"), "a  bc");
        assert_eq!(shown("a\r\nb\r\nc\u{1b}[2A\u{1b}[1M"), "b\nc");
        assert_eq!(shown("one  \r\n\r\n"), "one");
    }

    /// Claude Code 2.1.332 at its trust prompt, as its terminal printed it on
    /// 2026-11-25 (a 120 by 30 terminal, a throwaway checkout; captured by
    /// the live step `trust-prompt` of `tests/native_live_test.rs`): as
    /// started, and after Down, Up, Down. The mark is on "No, exit" at
    /// first, and on "Yes, I trust this folder" after the keys: exactly one
    /// line carries it each time.
    #[test]
    fn claude_codes_trust_prompt_reads_as_its_screen_shows_it() {
        let started = render_screen(include_bytes!("../../tests/fixtures/claude-2.1.332-trust-prompt.bin"), 120, 30);
        let chosen = render_screen(include_bytes!("../../tests/fixtures/claude-2.1.332-trust-prompt-yes-chosen.bin"), 120, 30);
        for screen in [&started, &chosen] {
            assert!(screen.contains(" Accessing workspace:\n\n /private/tmp/throwaway/checkout\n") && screen.contains("\n Enter to confirm · Esc to cancel"), "{screen}");
            assert_eq!(screen.matches('❯').count(), 1, "{screen}");
        }
        assert!(started.contains("\n ❯ No, exit\n   Yes, I trust this folder\n"), "{started}");
        assert!(chosen.contains("\n   No, exit\n ❯ Yes, I trust this folder\n"), "{chosen}");
    }
}

#[cfg(test)]
mod tests {
    use super::render_plain;

    fn plain(s: &str) -> String {
        render_plain(s.as_bytes())
    }

    #[test]
    fn escapes_are_dropped() {
        assert_eq!(plain("\u{1b}[1mbold\u{1b}[0m \u{1b}[?2004htext"), "bold text");
        assert_eq!(plain("\u{1b}]0;a title\u{7}after"), "after");
        assert_eq!(plain("\u{1b}]11;?\u{1b}\\x"), "x");
        assert_eq!(plain("\u{1b}P>|xterm.js\u{1b}\\y"), "y");
        assert_eq!(plain("\u{1b}(Bz\u{1b}=\u{1b}7w"), "zw");
        assert_eq!(plain("a\u{7}b\u{0}c"), "abc");
    }

    /// zsh's echo of a typed line, and its prompt redraw (`PROMPT_SP`), as
    /// captured from `zsh -i` in a PTY in s-3158eb35 (names generalised).
    #[test]
    fn zsh_redraws_read_as_the_screen_shows_them() {
        assert_eq!(plain("p\u{8}python3 x"), "python3 x");
        let startup = format!(
            "\u{1b}[1m\u{1b}[7m%\u{1b}[27m\u{1b}[1m\u{1b}[0m{}\r \r\r\u{1b}[0m\u{1b}[27m\u{1b}[24m\u{1b}[J\
             user@host dir % \u{1b}[K\u{1b}[?2004h",
            " ".repeat(79)
        );
        assert_eq!(plain(&startup), "user@host dir %");
        assert_eq!(plain("$ make\r\nok\r\n$ "), "$ make\nok\n$");
    }

    #[test]
    fn carriage_return_backspace_and_erase_move_and_cut() {
        assert_eq!(plain("downloading 10%\rdownloading 100%"), "downloading 100%");
        assert_eq!(plain("abcdef\r\u{1b}[K"), "");
        assert_eq!(plain("abcdef\rxy\u{1b}[K"), "xy");
        assert_eq!(plain("abcdef\u{1b}[3D\u{1b}[1K"), "    ef");
        assert_eq!(plain("abc\u{1b}[2K"), "");
        assert_eq!(plain("a\u{1b}[3Cb"), "a   b");
        assert_eq!(plain("abc\u{1b}[2Gx"), "axc");
        assert_eq!(plain("a\tb"), "a       b");
        assert_eq!(plain("one\n\nthree  "), "one\n\nthree");
    }
}
