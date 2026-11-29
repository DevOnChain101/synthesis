//! Character-precise text selection of the file explorer's preview. Pure logic (no GPUI): the preview is set
//! in a proportional face, so where a char sits comes from the shaped line (the caller gives the x of a byte
//! of [`display`]'s text). Columns are char indices of the file's line, never byte offsets.

/// The preview's text size.
pub const FONT_PX: f32 = 12.5;

/// The line-number column of a preview of `lines` lines: at least three digits, and its padding.
pub fn gutter_w(lines: usize) -> f32 {
    lines.to_string().len().max(3) as f32 * crate::brand::DIGIT_EM * FONT_PX + 12.
}

const TAB: usize = 4;

/// A point between chars: 0-based line, char column (0..=chars of the line).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

/// Anchor (where the press was) and head (where the pointer is now), in either order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sel {
    pub anchor: Pos,
    pub head: Pos,
}

impl Sel {
    /// Start and end, in file order.
    pub fn range(&self) -> (Pos, Pos) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    /// Whole lines `a..=b` (0-based, either order).
    pub fn lines(lines: &[String], a: usize, b: usize) -> Self {
        let (a, b) = (a.min(b), a.max(b).min(lines.len().saturating_sub(1)));
        Self {
            anchor: Pos { line: a, col: 0 },
            head: Pos {
                line: b,
                col: chars(lines.get(b)),
            },
        }
    }

    /// The whole file.
    pub fn all(lines: &[String]) -> Self {
        Self::lines(lines, 0, lines.len().saturating_sub(1))
    }

    /// The columns of line `i` this selection covers (`None`: none).
    pub fn span(&self, i: usize, len: usize) -> Option<(usize, usize)> {
        let (s, e) = self.range();
        if i < s.line || i > e.line {
            return None;
        }
        let a = if i == s.line { s.col.min(len) } else { 0 };
        let b = if i == e.line { e.col.min(len) } else { len };
        (a < b).then_some((a, b))
    }

    /// Whether `p` lies inside the selection.
    pub fn contains(&self, p: Pos) -> bool {
        let (s, e) = self.range();
        s <= p && p < e
    }
}

fn chars(l: Option<&String>) -> usize {
    l.map_or(0, |l| l.chars().count())
}

/// Chars `c` takes in the drawn line when it starts at char `at`: a tab runs to the next stop.
fn cells(c: char, at: usize) -> usize {
    match c {
        '\t' => TAB - at % TAB,
        _ => 1,
    }
}

/// The line as drawn: tabs expanded to spaces (the copy keeps the tab).
pub fn display(line: &str) -> String {
    let (mut out, mut at) = (String::with_capacity(line.len()), 0);
    for c in line.chars() {
        let n = cells(c, at);
        if c == '\t' {
            out.extend(std::iter::repeat_n(' ', n));
        } else {
            out.push(c);
        }
        at += n;
    }
    out
}

/// The byte of [`display`]'s text where char `col` of `line` starts (its end for `col` past the last char).
pub fn display_byte(line: &str, col: usize) -> usize {
    line.chars()
        .take(col)
        .fold((0, 0), |(at, byte), c| {
            let n = cells(c, at);
            (at + n, byte + if c == '\t' { n } else { c.len_utf8() })
        })
        .1
}

/// The char column for a pixel `x` from the text's left edge, `x_of(byte)` being the shaped line's x of a byte
/// of [`display`]'s text: `nearest` gives the char boundary closest to `x` (a caret), else the char under `x`
/// (clamped to the last char).
pub fn col_at(line: &str, x: f32, nearest: bool, x_of: impl Fn(usize) -> f32) -> usize {
    let n = line.chars().count();
    let at = |col| x_of(display_byte(line, col));
    (0..n)
        .find(|&i| {
            let (a, b) = (at(i), at(i + 1));
            x < if nearest { (a + b) / 2. } else { b }
        })
        .unwrap_or(if nearest { n } else { n.saturating_sub(1) })
}

fn class(c: char) -> u8 {
    if c.is_alphanumeric() || c == '_' {
        0
    } else if c.is_whitespace() {
        1
    } else {
        2
    }
}

/// The run of same-class chars (word, blanks or punctuation) around char `col`.
pub fn word_at(line: &str, col: usize) -> (usize, usize) {
    let cs: Vec<char> = line.chars().collect();
    if cs.is_empty() {
        return (0, 0);
    }
    let col = col.min(cs.len() - 1);
    let k = class(cs[col]);
    let a = cs[..col]
        .iter()
        .rposition(|c| class(*c) != k)
        .map_or(0, |i| i + 1);
    let b = cs[col..]
        .iter()
        .position(|c| class(*c) != k)
        .map_or(cs.len(), |i| col + i);
    (a, b)
}

fn byte(line: &str, col: usize) -> usize {
    line.char_indices().nth(col).map_or(line.len(), |(b, _)| b)
}

/// The selected text of each line it touches.
pub fn pieces(lines: &[String], s: &Sel) -> Vec<String> {
    let (a, z) = s.range();
    if s.is_empty() || a.line >= lines.len() {
        return vec![];
    }
    let z_line = z.line.min(lines.len() - 1);
    (a.line..=z_line)
        .map(|i| {
            let l = &lines[i];
            let from = if i == a.line { byte(l, a.col) } else { 0 };
            let to = if i == z.line { byte(l, z.col) } else { l.len() };
            l[from..to].to_string()
        })
        .collect()
}

/// The selected text, lines joined with `\n` (no gutter, no line numbers).
pub fn extract(lines: &[String], s: &Sel) -> String {
    pieces(lines, s).join("\n")
}

/// The preview's line as the window shapes it (what is painted, so what a pointer is tested against).
pub fn shape(window: &mut gpui::Window, shown: &str) -> gpui::ShapedLine {
    let mono = crate::brand::mono_ranges(shown);
    let run = |len: usize, mono: bool| {
        let mut font = crate::brand::ui_font();
        if mono {
            font.family = crate::brand::FALLBACK_FONT.into();
        }
        gpui::TextRun {
            len,
            font,
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }
    };
    // one line: the range, if any, starts it
    let head = mono.first().map_or(0, |r| r.end);
    let runs: Vec<_> = [(head, true), (shown.len() - head, false)]
        .into_iter()
        .filter(|(len, _)| *len > 0)
        .map(|(len, m)| run(len, m))
        .collect();
    window
        .text_system()
        .shape_line(shown.to_string().into(), gpui::px(FONT_PX), &runs, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(line: usize, col: usize) -> Pos {
        Pos { line, col }
    }
    fn sel(a: Pos, h: Pos) -> Sel {
        Sel { anchor: a, head: h }
    }
    fn file() -> Vec<String> {
        ["fn main() {", "\tlet s = \"héllo 日本\";", "", "}"]
            .map(String::from)
            .to_vec()
    }

    /// A fixed 10 px a byte (ASCII lines).
    fn ten(b: usize) -> f32 {
        b as f32 * 10.
    }

    #[test]
    fn pixels_map_to_the_char_under_or_nearest_to_them() {
        assert_eq!(col_at("abcd", -5., true, ten), 0);
        assert_eq!(col_at("abcd", 14., true, ten), 1);
        assert_eq!(col_at("abcd", 16., true, ten), 2);
        assert_eq!(col_at("abcd", 16., false, ten), 1);
        assert_eq!(col_at("abcd", 9999., true, ten), 4);
        assert_eq!(col_at("abcd", 9999., false, ten), 3);
        assert_eq!(col_at("", 50., true, ten), 0);
        assert_eq!(col_at("", 50., false, ten), 0);
    }

    #[test]
    fn tabs_run_to_their_stop_and_multibyte_chars_keep_their_bytes() {
        assert_eq!(display_byte("\tx", 1), 4);
        assert_eq!(display_byte("a\tx", 2), 4);
        assert_eq!(display("a\tb"), "a   b");
        assert_eq!(display_byte("é日x", 2), 5);
        assert_eq!(display_byte("ab", 99), 2);
        assert_eq!(col_at("\tx", 42., false, ten), 1);
    }

    /// Hit-testing against the real shaper: every char of a proportional line (narrow and wide letters,
    /// indentation, a tab, a drawing, CJK) is found under its own middle, and the nearest boundary flips there.
    #[test]
    fn proportional_text_is_hit_where_it_is_drawn() {
        crate::text_test::shaped(|window, _| {
            for line in [
                "    let width = WWWW.iiii(\"mmm\");",
                "\tif a { 111 } // é日本",
                "| \u{250c}\u{2500} | x |",
            ] {
                let shaped = shape(window, &display(line));
                let x = |b| f32::from(shaped.x_for_index(b));
                for (i, c) in line.chars().enumerate() {
                    let (a, b) = (x(display_byte(line, i)), x(display_byte(line, i + 1)));
                    assert!(b > a, "{line:?} char {i} {c:?} has no width: {a} {b}");
                    let w = b - a;
                    assert_eq!(
                        col_at(line, a + w * 0.5, false, x),
                        i,
                        "{line:?} under {c:?}"
                    );
                    assert_eq!(
                        col_at(line, a + w * 0.3, true, x),
                        i,
                        "{line:?} before {c:?}"
                    );
                    assert_eq!(
                        col_at(line, a + w * 0.7, true, x),
                        i + 1,
                        "{line:?} after {c:?}"
                    );
                }
            }
            // the text is proportional, and indentation keeps a monospace's width
            let mut w = |s: &str| f32::from(shape(window, s).width);
            let (wide, narrow) = (w("WWWW"), w("iiii"));
            assert!(wide > 2. * narrow, "{wide} {narrow}");
            assert!((w("    x") - w("x") - 4. * 0.6 * FONT_PX).abs() < 0.5);
        });
    }

    #[test]
    fn a_drag_in_either_direction_extracts_the_same_text() {
        let f = file();
        let fwd = sel(p(0, 3), p(1, 5));
        let back = sel(p(1, 5), p(0, 3));
        assert_eq!(extract(&f, &fwd), "main() {\n\tlet ");
        assert_eq!(extract(&f, &back), extract(&f, &fwd));
        assert_eq!(fwd.range(), back.range());
    }

    #[test]
    fn multibyte_chars_are_cut_on_char_boundaries() {
        let f = file();
        assert_eq!(extract(&f, &sel(p(1, 10), p(1, 16))), "héllo ");
        assert_eq!(extract(&f, &sel(p(1, 16), p(1, 18))), "日本");
        // columns past the end are clamped, never a panic
        assert_eq!(extract(&f, &sel(p(1, 16), p(1, 999))), "日本\";");
        assert_eq!(extract(&f, &sel(p(3, 0), p(99, 5))), "}");
    }

    #[test]
    fn an_empty_selection_extracts_nothing() {
        let f = file();
        assert!(sel(p(0, 2), p(0, 2)).is_empty());
        assert_eq!(extract(&f, &sel(p(0, 2), p(0, 2))), "");
        assert!(pieces(&f, &sel(p(9, 0), p(9, 3))).is_empty());
        assert_eq!(extract(&f, &sel(p(2, 0), p(2, 0))), "");
    }

    #[test]
    fn all_and_lines_cover_whole_lines() {
        let f = file();
        assert_eq!(extract(&f, &Sel::all(&f)), f.join("\n"));
        assert_eq!(
            extract(&f, &Sel::lines(&f, 1, 0)),
            "fn main() {\n\tlet s = \"héllo 日本\";"
        );
        assert_eq!(extract(&[], &Sel::all(&[])), "");
    }

    #[test]
    fn spans_and_words() {
        let s = sel(p(0, 3), p(2, 0));
        assert_eq!(s.span(0, 11), Some((3, 11)));
        assert_eq!(s.span(1, 20), Some((0, 20)));
        assert_eq!(s.span(2, 0), None);
        assert_eq!(s.span(3, 1), None);
        assert!(s.contains(p(1, 4)) && !s.contains(p(0, 2)) && !s.contains(p(2, 0)));
        assert_eq!(word_at("let héllo_x = 1", 6), (4, 11));
        assert_eq!(word_at("a  b", 1), (1, 3));
        assert_eq!(word_at("a.b", 1), (1, 2));
        assert_eq!(word_at("abc", 99), (0, 3));
        assert_eq!(word_at("", 0), (0, 0));
    }
}
