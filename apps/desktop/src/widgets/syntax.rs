//! Syntax colouring of one code line (`cli.html` `hl()`: keywords, strings, numbers, comments, calls).
//! The scanner is ported from `synthesis-cli-ui/gpui/src/cli.rs` (`syntax_highlights`); the colours are the
//! platinum tokens instead of the design's blue/green/purple.

use std::ops::Range;

use gpui::{HighlightStyle, Hsla, SharedString, StyledText};
use synthesis_cli_ui_render::theme as t;

use crate::theme::hsla;

const KEYWORDS: &[&str] = &[
    "import",
    "from",
    "export",
    "async",
    "await",
    "function",
    "const",
    "let",
    "var",
    "return",
    "if",
    "else",
    "new",
    "type",
    "interface",
    "throw",
    "try",
    "catch",
    "true",
    "false",
    "null",
];

/// The colours of the two scanners: each view brings its own.
pub struct Palette {
    pub comment: Hsla,
    pub string: Hsla,
    pub number: Hsla,
    pub keyword: Hsla,
    pub call: Hsla,
    pub command: Hsla,
    pub argument: Hsla,
    pub flag: Hsla,
    pub path: Hsla,
    pub operator: Hsla,
    pub variable: Hsla,
    /// Keywords beyond [`KEYWORDS`].
    pub extra_keywords: &'static [&'static str],
}

/// The TUI view's palette.
fn tui() -> Palette {
    Palette {
        comment: hsla(t::MUTED),
        string: hsla(t::DIFF_ADD),
        number: hsla(t::WARN),
        keyword: hsla(t::ACCENT_LIGHT),
        call: hsla(t::INFO),
        command: hsla(t::INFO),
        // arguments are green, the command name blue
        argument: hsla(t::DIFF_ADD),
        flag: hsla(t::DIFF_ADD),
        path: hsla(t::CYAN),
        operator: hsla(t::ACCENT),
        variable: hsla(t::WARN),
        extra_keywords: &[],
    }
}

/// The coloured byte ranges of `line` (everything else keeps the text colour).
pub fn highlights(line: &str) -> Vec<(Range<usize>, HighlightStyle)> {
    highlights_with(&tui(), line)
}

fn highlights_with(p: &Palette, line: &str) -> Vec<(Range<usize>, HighlightStyle)> {
    let bytes = line.as_bytes();
    let (mut i, mut out) = (0, Vec::new());
    let ch = |i: usize| line[i..].chars().next().map_or(1, char::len_utf8);
    while i < bytes.len() {
        let start = i;
        let colour: Option<Hsla> = if line[i..].starts_with("//") {
            i = bytes.len();
            Some(p.comment)
        } else if matches!(bytes[i], b'\'' | b'"' | b'`') {
            let quote = bytes[i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 1;
                    if i < bytes.len() {
                        i += ch(i);
                    }
                } else if bytes[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += ch(i);
                }
            }
            Some(p.string)
        } else if bytes[i].is_ascii_digit() {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            Some(p.number)
        } else if bytes[i].is_ascii_alphabetic() || matches!(bytes[i], b'_' | b'$') {
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'$'))
            {
                i += 1;
            }
            let w = &line[start..i];
            if KEYWORDS.contains(&w) || p.extra_keywords.contains(&w) {
                Some(p.keyword)
            } else if bytes.get(i) == Some(&b'(') {
                Some(p.call)
            } else {
                None
            }
        } else {
            i += ch(i);
            None
        };
        if let Some(c) = colour {
            out.push((start..i, HighlightStyle::color(c)));
        }
    }
    out
}

/// The coloured byte ranges of one shell line: command names (blue; first word, and after `| & ; ( `), arguments,
/// flags and strings (green), operators, `$vars`, paths and `#` comments. shortcut: no heredocs, `case` or `$(...)` nesting across lines;
/// upgrade to a real grammar only if blocks outgrow one-liners.
pub fn shell_highlights(line: &str) -> Vec<(Range<usize>, HighlightStyle)> {
    shell_with(&tui(), line)
}

fn shell_with(p: &Palette, line: &str) -> Vec<(Range<usize>, HighlightStyle)> {
    let (mut i, mut out, mut cmd) = (0, Vec::new(), true);
    let mut push = |r: Range<usize>, c: Hsla| out.push((r, HighlightStyle::color(c)));
    while i < line.len() {
        let c = line[i..].chars().next().unwrap_or(' ');
        let start = i;
        i += c.len_utf8();
        match c {
            c if c.is_whitespace() => {}
            '#' => {
                i = line.len();
                push(start..i, p.comment);
            }
            '\'' | '"' => {
                while i < line.len() {
                    let d = line[i..].chars().next().unwrap_or(' ');
                    i += d.len_utf8();
                    if d == '\\' && c == '"' {
                        i += line[i..].chars().next().map_or(0, char::len_utf8);
                    } else if d == c {
                        break;
                    }
                }
                push(start..i.min(line.len()), p.string);
                cmd = false;
            }
            '|' | '&' | ';' | '<' | '>' | '(' | ')' => {
                while i < line.len() && matches!(line.as_bytes()[i], b'|' | b'&' | b'>') {
                    i += 1;
                }
                push(start..i, p.operator);
                cmd = matches!(c, '|' | '&' | ';' | '(');
            }
            _ => {
                while let Some(d) = line[i..].chars().next() {
                    if d.is_whitespace() || "|&;<>()'\"".contains(d) {
                        break;
                    }
                    i += d.len_utf8();
                }
                let w = &line[start..i];
                let colour = if w.starts_with('$') {
                    Some(p.variable)
                } else if w.starts_with('-') && w.len() > 1 {
                    Some(p.flag)
                } else if w.contains('=') && cmd {
                    None // VAR=value stays plain and keeps the command position
                } else if cmd {
                    Some(p.command)
                } else if w.contains('/') || w.starts_with('~') || w.starts_with('.') {
                    Some(p.path)
                } else {
                    Some(p.argument)
                };
                if let Some(col) = colour {
                    push(start..i, col);
                }
                cmd = cmd && w.contains('=') && !w.starts_with('-');
            }
        }
    }
    out
}

/// The colouring of a block line: shell for commands and shell-like languages, the generic scanner for code.
pub fn block_highlights(
    command: bool,
    lang: &str,
    line: &str,
) -> Vec<(Range<usize>, HighlightStyle)> {
    block_highlights_with(&tui(), command, lang, line)
}

/// [`block_highlights`] in the caller's colours.
pub fn block_highlights_with(
    p: &Palette,
    command: bool,
    lang: &str,
    line: &str,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if command || matches!(lang, "sh" | "bash" | "zsh" | "shell" | "console") {
        shell_with(p, line)
    } else {
        highlights_with(p, line)
    }
}

/// Preformatted text in Inter, its indentation and drawings in the fallback monospace, with `colours`.
pub fn code(
    text: &str,
    colours: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
) -> StyledText {
    StyledText::new(text.to_owned())
        .with_highlights(split_at_mono(text, colours))
        .with_font_family_overrides(
            crate::brand::mono_ranges(text)
                .into_iter()
                .map(|r| (r, SharedString::from(crate::brand::FALLBACK_FONT))),
        )
}

/// gpui gives a family override only to a run that lies wholly inside its range, so the runs are cut at the
/// ends of every [`crate::brand::mono_ranges`].
fn split_at_mono(
    text: &str,
    colours: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mono = crate::brand::mono_ranges(text)
        .into_iter()
        .map(|r| (r, HighlightStyle::default()));
    gpui::combine_highlights(colours, mono).collect()
}

pub fn styled(line: &str) -> StyledText {
    code(line, highlights(line))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_run_ends_where_the_indentation_ends_even_without_a_colour_there() {
        let line = "    for x in y";
        let cut = super::split_at_mono(line, super::highlights(line));
        assert!(cut.iter().any(|(r, _)| *r == (0..4)), "{cut:?}");
        // a colour that starts inside the indentation is cut there too
        let all = super::split_at_mono("  ab", [(0..4, Default::default())]);
        assert!(all.iter().any(|(r, _)| *r == (0..2)), "{all:?}");
    }

    use super::*;

    #[test]
    fn keywords_strings_calls_numbers_and_comments_are_found() {
        let l = "const x = f('a', 12) // note";
        let r: Vec<_> = highlights(l).into_iter().map(|(r, _)| &l[r]).collect();
        assert_eq!(r, ["const", "f", "'a'", "12", "// note"]);
    }

    #[test]
    fn a_shell_line_colours_command_flags_strings_operators_paths_and_comments() {
        let l = "FOO=1 git commit -m \"a b\" ./x | grep -q $HOME && ls ~/d # done";
        let r: Vec<_> = shell_highlights(l)
            .into_iter()
            .map(|(r, _)| &l[r])
            .collect();
        assert_eq!(
            r,
            [
                "git", "commit", "-m", "\"a b\"", "./x", "|", "grep", "-q", "$HOME", "&&", "ls",
                "~/d", "# done"
            ]
        );
        // a quote that never closes colours to the end of the line without panicking
        assert_eq!(shell_highlights("echo 'a \u{e9}").len(), 2);
    }

    #[test]
    fn the_command_is_blue_and_its_arguments_and_flags_are_green() {
        let col = |l: &str| -> Vec<(String, Hsla)> {
            shell_highlights(l)
                .into_iter()
                .map(|(r, s)| (l[r].to_owned(), s.color.unwrap()))
                .collect()
        };
        let (blue, green) = (hsla(t::INFO), hsla(t::DIFF_ADD));
        let want = |l: &str, cmds: &[&str]| {
            for (w, c) in col(l) {
                if w.chars().all(|c| "|&;".contains(c)) {
                    continue;
                }
                assert_eq!(
                    c,
                    if cmds.contains(&w.as_str()) {
                        blue
                    } else {
                        green
                    },
                    "{w}"
                );
            }
        };
        let l = "cargo build --release -p synthesis-desktop";
        assert_eq!(col(l).len(), 5);
        want(l, &["cargo"]);
        want(
            "make all && ls -la | grep x; echo hi",
            &["make", "ls", "grep", "echo"],
        );
    }

    #[test]
    fn multibyte_text_never_splits_a_char() {
        let l = "let s = 'h\u{e9}llo \u{4e16}\u{754c}'; \u{2713}";
        for (r, _) in highlights(l) {
            assert!(l.is_char_boundary(r.start) && l.is_char_boundary(r.end));
        }
    }
}
