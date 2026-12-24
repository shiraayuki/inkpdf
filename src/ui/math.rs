//! Formulas: reads a good part of LaTeX's math mode (`parse`), arranges it
//! into a box of texts and lines around a baseline (`lay_out`), and paints
//! that (`Formula::paint`). Used by LaTeX boxes and by the `$...$` in
//! Markdown and text boxes, on screen and in exported PDFs alike.
//!
//! Not a TeX engine: spaces in the source are kept as typed instead of
//! being worked out, and a command it doesn't know shows as its name.

use std::cell::RefCell;
use std::collections::HashMap;

use gtk::cairo;

use crate::ui::canvas::{line_metrics, system_family};

/// How deep formulas may nest: past this the source is shown as it is. Each
/// level is a level of recursion here, and running out of stack ends the
/// app at once - which a formula in a file from anywhere must not do. For
/// the same reason the functions that call each other here are kept apart
/// (`inline(never)`): together, each level would take the room of them all.
const MAX_NESTING: usize = 16;

/// How text in a formula looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Face {
    bold: bool,
    italic: bool,
    mono: bool,
}

const UPRIGHT: Face = Face { bold: false, italic: false, mono: false };
const ITALIC: Face = Face { bold: false, italic: true, mono: false };

/// A mark over or under (or around) a part of a formula.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mark {
    Hat,
    Tilde,
    Vec,
    Dot,
    DoubleDot,
    Overline,
    Underline,
    Boxed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Align {
    Left,
    Center,
    Right,
}

/// A part of a formula, as read.
#[derive(Clone, Debug, PartialEq)]
enum Node {
    Text(String, Face),
    /// Room of so many times the font size (may be negative).
    Space(f64),
    Group(Vec<Node>),
    /// An operator drawn big (a sum), with its limits above and below if
    /// `limits`, else beside it like any script (an integral).
    Big { symbol: &'static str, limits: bool },
    /// A named operator with its limits below, like "lim".
    Named(&'static str),
    Frac { top: Vec<Node>, bottom: Vec<Node>, bar: bool },
    Sqrt { index: Option<Vec<Node>>, inner: Vec<Node> },
    Scripts { base: Vec<Node>, sup: Option<Vec<Node>>, sub: Option<Vec<Node>> },
    /// Brackets as high as what is between them; `None` is one left out.
    Fenced { left: Option<char>, right: Option<char>, inner: Vec<Node> },
    Marked(Mark, Vec<Node>),
    /// Rows of cells; the columns' alignments repeat. `gap`: between them.
    Table { rows: Vec<Vec<Vec<Node>>>, columns: Vec<Align>, gap: f64 },
}

/// Splits a LaTeX box's source into the formulas it shows below each other:
/// one a line, but an environment (`\begin{...}`) may run over several, and
/// a `\\` outside of one starts a new line as well.
pub fn formula_lines(source: &str) -> Vec<String> {
    let chars: Vec<char> = source.chars().collect();
    let mut lines = Vec::new();
    let mut line = String::new();
    let (mut i, mut open) = (0, 0usize);
    while i < chars.len() {
        if chars[i] == '\\' {
            let (name, end) = command_at(&chars, i);
            match name.as_str() {
                "begin" => open += 1,
                "end" => open = open.saturating_sub(1),
                "\\" if open == 0 => {
                    lines.push(std::mem::take(&mut line));
                    i = end;
                    // A line that ends with it isn't followed by an empty one.
                    let rest = chars[i..].iter().take_while(|c| **c == ' ').count();
                    if chars.get(i + rest) == Some(&'\n') {
                        i += rest + 1;
                    }
                    continue;
                }
                _ => {}
            }
            line.extend(&chars[i..end]);
            i = end;
        } else {
            match chars[i] {
                '\n' if open == 0 => lines.push(std::mem::take(&mut line)),
                '\n' => line.push(' '),
                ch => line.push(ch),
            }
            i += 1;
        }
    }
    lines.push(line);
    lines
}

/// The command starting with the backslash at `i`: its name - letters, or
/// else the one character after the backslash - and where it ends.
fn command_at(chars: &[char], i: usize) -> (String, usize) {
    let mut end = i + 1;
    while chars.get(end).is_some_and(char::is_ascii_alphabetic) {
        end += 1;
    }
    if end == i + 1 && end < chars.len() {
        end += 1;
    }
    (chars[i + 1..end].iter().collect(), end)
}

/// Reads `{...}` (without the braces) at `i`, or else one character or
/// command, and moves `i` past it. Spaces before it are skipped.
fn read_group(chars: &[char], i: &mut usize) -> Vec<char> {
    while chars.get(*i).is_some_and(|c| c.is_whitespace()) {
        *i += 1;
    }
    let start = *i;
    match chars.get(start) {
        None => Vec::new(),
        Some('{') => {
            let end = closing(chars, start + 1, '}');
            *i = (end + 1).min(chars.len());
            chars[start + 1..end].to_vec()
        }
        Some('\\') => {
            *i = command_at(chars, start).1;
            chars[start..*i].to_vec()
        }
        Some(_) => {
            *i += 1;
            chars[start..*i].to_vec()
        }
    }
}

/// Where the `close` is that ends what starts at `i`, not counting any in
/// braces or after a backslash; the end if there is none.
fn closing(chars: &[char], mut i: usize, close: char) -> usize {
    let mut depth = 0usize;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                i = command_at(chars, i).1;
                continue;
            }
            c if c == close && depth == 0 => return i,
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    chars.len()
}

/// Where the command `close` is (and ends) that belongs to an `open` just
/// before `i`; the end if there is none.
fn closing_command(chars: &[char], mut i: usize, open: &str, close: &str) -> (usize, usize) {
    let mut depth = 0usize;
    while i < chars.len() {
        if chars[i] != '\\' {
            i += 1;
            continue;
        }
        let (name, end) = command_at(chars, i);
        if name == close {
            if depth == 0 {
                return (i, end);
            }
            depth -= 1;
        } else if name == open {
            depth += 1;
        }
        i = end;
    }
    (chars.len(), chars.len())
}

fn parse(source: &str) -> Vec<Node> {
    parse_chars(&source.chars().collect::<Vec<_>>(), 0)
}

#[inline(never)]
fn parse_chars(chars: &[char], depth: usize) -> Vec<Node> {
    if depth >= MAX_NESTING {
        return vec![Node::Text(chars.iter().collect(), ITALIC)];
    }
    let mut nodes = Vec::new();
    let mut i = 0;
    let argument = |i: &mut usize| parse_chars(&read_group(chars, i), depth + 1);
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                parse_command(chars, &mut i, depth, &mut nodes);
            }
            sign @ ('^' | '_') => {
                i += 1;
                let script = argument(&mut i);
                add_script(&mut nodes, script, sign == '^');
            }
            '{' => nodes.push(Node::Group(argument(&mut i))),
            '}' => i += 1,
            '\'' => {
                push_text(&mut nodes, "\u{2032}", UPRIGHT);
                i += 1;
            }
            '~' => {
                nodes.push(Node::Space(0.33));
                i += 1;
            }
            ch => {
                let ch = if ch == '-' { '\u{2212}' } else { ch };
                push_text(&mut nodes, ch.encode_utf8(&mut [0; 4]), if ch.is_alphabetic() { ITALIC } else { UPRIGHT });
                i += 1;
            }
        }
    }
    nodes
}

/// Reads the command at `i`, and what belongs to it, into `nodes`.
#[inline(never)]
fn parse_command(chars: &[char], i: &mut usize, depth: usize, nodes: &mut Vec<Node>) {
    let (name, end) = command_at(chars, *i);
    *i = end;
    let argument = |i: &mut usize| parse_chars(&read_group(chars, i), depth + 1);
    match name.as_str() {
        "frac" | "dfrac" | "tfrac" | "cfrac" => {
            let (top, bottom) = (argument(i), argument(i));
            nodes.push(Node::Frac { top, bottom, bar: true });
        }
        "binom" | "dbinom" | "tbinom" => {
            let (top, bottom) = (argument(i), argument(i));
            let inner = vec![Node::Frac { top, bottom, bar: false }];
            nodes.push(Node::Fenced { left: Some('('), right: Some(')'), inner });
        }
        "sqrt" => {
            let index = (chars.get(*i) == Some(&'[')).then(|| {
                let close = closing(chars, *i + 1, ']');
                let index = parse_chars(&chars[*i + 1..close], depth + 1);
                *i = (close + 1).min(chars.len());
                index
            });
            nodes.push(Node::Sqrt { index, inner: argument(i) });
        }
        "text" | "textrm" | "textnormal" | "mbox" | "operatorname" => {
            nodes.push(Node::Text(read_group(chars, i).into_iter().collect(), UPRIGHT));
        }
        "textbf" => {
            let text = read_group(chars, i).into_iter().collect();
            nodes.push(Node::Text(text, Face { bold: true, ..UPRIGHT }));
        }
        "textit" => nodes.push(Node::Text(read_group(chars, i).into_iter().collect(), ITALIC)),
        "mathrm" => nodes.push(restyled(argument(i), |_| UPRIGHT)),
        "mathit" => nodes.push(restyled(argument(i), |_| ITALIC)),
        "mathbf" => nodes.push(restyled(argument(i), |_| Face { bold: true, ..UPRIGHT })),
        "boldsymbol" | "bm" => nodes.push(restyled(argument(i), |face| Face { bold: true, ..face })),
        "mathtt" | "texttt" => nodes.push(restyled(argument(i), |_| Face { mono: true, ..UPRIGHT })),
        "mathbb" | "mathcal" | "mathscr" | "mathfrak" => {
            let letters = read_group(chars, i).into_iter().map(|c| lettered(&name, c)).collect();
            nodes.push(Node::Text(letters, UPRIGHT));
        }
        "left" => {
            let left = read_fence(chars, i);
            let (close, end) = closing_command(chars, *i, "left", "right");
            // Spaces just inside the brackets are for the reader of
            // the source.
            let blank = |c: &&char| c.is_whitespace();
            let from = *i + chars[*i..close].iter().take_while(blank).count();
            let to = close - chars[from..close].iter().rev().take_while(blank).count();
            let inner = parse_chars(&chars[from..to], depth + 1);
            *i = end;
            let right = if end > close { read_fence(chars, i) } else { None };
            nodes.push(Node::Fenced { left, right, inner });
        }
        "begin" => {
            let environment: String = read_group(chars, i).into_iter().collect();
            let columns = (environment == "array").then(|| read_group(chars, i));
            let (close, end) = closing_command(chars, *i, "begin", "end");
            nodes.push(table(&environment, columns, &chars[*i..close], depth + 1));
            *i = end;
            if end > close {
                read_group(chars, i);
            }
        }
        // Sizes and styles of TeX's that there is only one of here.
        "displaystyle" | "textstyle" | "limits" | "nolimits" | "big" | "Big" | "bigg" | "Bigg" | "bigl"
        | "bigr" | "Bigl" | "Bigr" | "biggl" | "biggr" | "right" | "nonumber" | "!" => {
            if name == "!" {
                nodes.push(Node::Space(-0.17));
            }
        }
        "," => nodes.push(Node::Space(0.17)),
        ":" => nodes.push(Node::Space(0.22)),
        ";" => nodes.push(Node::Space(0.28)),
        " " => nodes.push(Node::Space(0.33)),
        "quad" => nodes.push(Node::Space(1.0)),
        "qquad" => nodes.push(Node::Space(2.0)),
        "\\" => nodes.push(Node::Space(0.5)),
        _ => {
            if let Some(mark) = mark(&name) {
                nodes.push(Node::Marked(mark, argument(i)));
            } else if let Some((symbol, limits)) = big_operator(&name) {
                nodes.push(Node::Big { symbol, limits });
            } else if let Some(named) = LIMIT_FUNCTIONS.iter().find(|f| **f == name) {
                nodes.push(Node::Named(named));
            } else if FUNCTIONS.contains(&name.as_str()) {
                nodes.push(Node::Text(name, UPRIGHT));
            } else if let Some(symbol) = symbol(&name) {
                // Small Greek letters slant like Latin ones.
                let slants = symbol.chars().all(|c| ('\u{3b1}'..='\u{3f5}').contains(&c));
                push_text(nodes, symbol, if slants { ITALIC } else { UPRIGHT });
            } else if name.chars().all(|c| c.is_ascii_alphabetic()) {
                // Unknown: its name, so that it stays legible.
                push_text(nodes, &name, ITALIC);
            } else {
                // An escaped character: itself.
                push_text(nodes, &name, UPRIGHT);
            }
        }
    }
}

/// Adds `text`, to the text before it if that looks the same.
fn push_text(nodes: &mut Vec<Node>, text: &str, face: Face) {
    match nodes.last_mut() {
        Some(Node::Text(before, f)) if *f == face => before.push_str(text),
        _ => nodes.push(Node::Text(text.to_string(), face)),
    }
}

/// Puts `script` at what comes last in `nodes`: of a text, its last
/// character. "x_i^2" has both on the same x.
fn add_script(nodes: &mut Vec<Node>, script: Vec<Node>, above: bool) {
    if let Some(Node::Scripts { sup, sub, .. }) = nodes.last_mut() {
        let slot = if above { sup } else { sub };
        if slot.is_none() {
            *slot = Some(script);
            return;
        }
    }
    let base = match nodes.pop() {
        Some(Node::Text(mut text, face)) => {
            let last = text.pop();
            if !text.is_empty() {
                nodes.push(Node::Text(text, face));
            }
            last.map(|c| Node::Text(c.to_string(), face)).into_iter().collect()
        }
        Some(node) => vec![node],
        None => Vec::new(),
    };
    let (sup, sub) = if above { (Some(script), None) } else { (None, Some(script)) };
    nodes.push(Node::Scripts { base, sup, sub });
}

/// `nodes` with the face of the texts in them changed.
fn restyled(mut nodes: Vec<Node>, change: impl Fn(Face) -> Face + Copy) -> Node {
    fn walk(nodes: &mut [Node], change: impl Fn(Face) -> Face + Copy) {
        for node in nodes {
            match node {
                Node::Text(_, face) => *face = change(*face),
                Node::Group(inner) | Node::Fenced { inner, .. } | Node::Marked(_, inner) => walk(inner, change),
                Node::Frac { top, bottom, .. } => {
                    walk(top, change);
                    walk(bottom, change);
                }
                Node::Sqrt { inner, .. } => walk(inner, change),
                Node::Scripts { base, sup, sub } => {
                    walk(base, change);
                    [sup, sub].into_iter().flatten().for_each(|script| walk(script, change));
                }
                Node::Table { rows, .. } => rows.iter_mut().flatten().for_each(|cell| walk(cell, change)),
                Node::Space(_) | Node::Big { .. } | Node::Named(_) => {}
            }
        }
    }
    walk(&mut nodes, change);
    Node::Group(nodes)
}

/// The bracket after `\left` or `\right`; `None` for the "." that leaves
/// it out.
fn read_fence(chars: &[char], i: &mut usize) -> Option<char> {
    let token: String = read_group(chars, i).into_iter().collect();
    match token.as_str() {
        "" | "." => None,
        "\\{" | "\\lbrace" => Some('{'),
        "\\}" | "\\rbrace" => Some('}'),
        "\\|" | "\\Vert" | "\\lVert" | "\\rVert" => Some('\u{2016}'),
        "\\vert" | "\\lvert" | "\\rvert" => Some('|'),
        "\\langle" | "<" => Some('\u{27e8}'),
        "\\rangle" | ">" => Some('\u{27e9}'),
        "\\lfloor" => Some('\u{230a}'),
        "\\rfloor" => Some('\u{230b}'),
        "\\lceil" => Some('\u{2308}'),
        "\\rceil" => Some('\u{2309}'),
        token => token.chars().last(),
    }
}

/// An environment: `source` is what is between its `\begin` and `\end`.
#[inline(never)]
fn table(environment: &str, columns: Option<Vec<char>>, source: &[char], depth: usize) -> Node {
    let mut rows = vec![vec![Vec::new()]];
    let (mut i, mut braces, mut inner) = (0, 0usize, 0usize);
    while i < source.len() {
        let end = if source[i] == '\\' {
            let (name, end) = command_at(source, i);
            match name.as_str() {
                "begin" => inner += 1,
                "end" => inner = inner.saturating_sub(1),
                "\\" if inner == 0 && braces == 0 => {
                    rows.push(vec![Vec::new()]);
                    i = end;
                    continue;
                }
                "hline" if inner == 0 => {
                    i = end;
                    continue;
                }
                _ => {}
            }
            end
        } else {
            match source[i] {
                '{' => braces += 1,
                '}' => braces = braces.saturating_sub(1),
                '&' if inner == 0 && braces == 0 => {
                    if let Some(row) = rows.last_mut() {
                        row.push(Vec::new());
                    }
                    i += 1;
                    continue;
                }
                _ => {}
            }
            i + 1
        };
        if let Some(cell) = rows.last_mut().and_then(|row| row.last_mut()) {
            cell.extend_from_slice(&source[i..end]);
        }
        i = end;
    }
    let blank = |cell: &Vec<char>| cell.iter().all(|c| c.is_whitespace());
    if rows.len() > 1 && rows.last().is_some_and(|row| row.iter().all(blank)) {
        rows.pop();
    }
    let cell = |cell: Vec<char>| {
        let text: String = cell.into_iter().collect();
        parse_chars(&text.trim().chars().collect::<Vec<_>>(), depth)
    };
    let rows = rows.into_iter().map(|row| row.into_iter().map(cell).collect()).collect();

    let (columns, gap) = match environment.trim_end_matches('*') {
        "array" => {
            let align = |c: char| match c {
                'l' => Some(Align::Left),
                'c' => Some(Align::Center),
                'r' => Some(Align::Right),
                _ => None,
            };
            let columns: Vec<Align> = columns.unwrap_or_default().into_iter().filter_map(align).collect();
            (if columns.is_empty() { vec![Align::Center] } else { columns }, 0.9)
        }
        "cases" => (vec![Align::Left], 1.0),
        "align" | "aligned" | "split" | "eqnarray" => (vec![Align::Right, Align::Left], 0.25),
        _ => (vec![Align::Center], 0.9),
    };
    let table = Node::Table { rows, columns, gap };
    let (left, right) = match environment {
        "pmatrix" => (Some('('), Some(')')),
        "bmatrix" => (Some('['), Some(']')),
        "Bmatrix" => (Some('{'), Some('}')),
        "vmatrix" => (Some('|'), Some('|')),
        "Vmatrix" => (Some('\u{2016}'), Some('\u{2016}')),
        "cases" => (Some('{'), None),
        _ => return table,
    };
    Node::Fenced { left, right, inner: vec![table] }
}

fn mark(name: &str) -> Option<Mark> {
    Some(match name {
        "hat" | "widehat" => Mark::Hat,
        "tilde" | "widetilde" => Mark::Tilde,
        "vec" | "overrightarrow" => Mark::Vec,
        "dot" => Mark::Dot,
        "ddot" => Mark::DoubleDot,
        "bar" | "overline" => Mark::Overline,
        "underline" => Mark::Underline,
        "boxed" => Mark::Boxed,
        _ => return None,
    })
}

/// Operators drawn big, and whether their limits go above and below.
fn big_operator(name: &str) -> Option<(&'static str, bool)> {
    Some(match name {
        "sum" => ("\u{2211}", true),
        "prod" => ("\u{220f}", true),
        "coprod" => ("\u{2210}", true),
        "bigcup" => ("\u{22c3}", true),
        "bigcap" => ("\u{22c2}", true),
        "bigvee" => ("\u{22c1}", true),
        "bigwedge" => ("\u{22c0}", true),
        "bigoplus" => ("\u{2a01}", true),
        "bigotimes" => ("\u{2a02}", true),
        "int" => ("\u{222b}", false),
        "iint" => ("\u{222c}", false),
        "iiint" => ("\u{222d}", false),
        "oint" => ("\u{222e}", false),
        _ => return None,
    })
}

const FUNCTIONS: &[&str] = &[
    "sin", "cos", "tan", "cot", "sec", "csc", "arcsin", "arccos", "arctan", "sinh", "cosh", "tanh", "coth", "exp", "ln",
    "log", "lg", "arg", "dim", "deg", "ker", "hom", "mod",
];

const LIMIT_FUNCTIONS: &[&str] = &["lim", "limsup", "liminf", "max", "min", "sup", "inf", "det", "gcd", "Pr"];

/// The letter `c` in one of the alphabets of `\mathbb` and the like: these
/// are letters of their own in Unicode, a few with older places.
fn lettered(alphabet: &str, c: char) -> char {
    let old = match (alphabet, c) {
        ("mathbb", 'C') => '\u{2102}',
        ("mathbb", 'H') => '\u{210d}',
        ("mathbb", 'N') => '\u{2115}',
        ("mathbb", 'P') => '\u{2119}',
        ("mathbb", 'Q') => '\u{211a}',
        ("mathbb", 'R') => '\u{211d}',
        ("mathbb", 'Z') => '\u{2124}',
        ("mathcal" | "mathscr", 'B') => '\u{212c}',
        ("mathcal" | "mathscr", 'E') => '\u{2130}',
        ("mathcal" | "mathscr", 'F') => '\u{2131}',
        ("mathcal" | "mathscr", 'H') => '\u{210b}',
        ("mathcal" | "mathscr", 'I') => '\u{2110}',
        ("mathcal" | "mathscr", 'L') => '\u{2112}',
        ("mathcal" | "mathscr", 'M') => '\u{2133}',
        ("mathcal" | "mathscr", 'R') => '\u{211b}',
        ("mathcal" | "mathscr", 'e') => '\u{212f}',
        ("mathcal" | "mathscr", 'g') => '\u{210a}',
        ("mathcal" | "mathscr", 'o') => '\u{2134}',
        ("mathfrak", 'C') => '\u{212d}',
        ("mathfrak", 'H') => '\u{210c}',
        ("mathfrak", 'I') => '\u{2111}',
        ("mathfrak", 'R') => '\u{211c}',
        ("mathfrak", 'Z') => '\u{2128}',
        _ => '\0',
    };
    if old != '\0' {
        return old;
    }
    let start = match alphabet {
        "mathbb" if c.is_ascii_digit() => return char::from_u32(0x1d7d8 + (c as u32 - '0' as u32)).unwrap_or(c),
        "mathbb" => 0x1d538,
        "mathfrak" => 0x1d504,
        _ => 0x1d49c,
    };
    let place = match c {
        'A'..='Z' => c as u32 - 'A' as u32,
        'a'..='z' => 26 + c as u32 - 'a' as u32,
        _ => return c,
    };
    char::from_u32(start + place).unwrap_or(c)
}

fn symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "alpha" => "\u{3b1}",
        "beta" => "\u{3b2}",
        "gamma" => "\u{3b3}",
        "delta" => "\u{3b4}",
        "epsilon" | "varepsilon" => "\u{3b5}",
        "zeta" => "\u{3b6}",
        "eta" => "\u{3b7}",
        "theta" => "\u{3b8}",
        "vartheta" => "\u{3d1}",
        "iota" => "\u{3b9}",
        "kappa" => "\u{3ba}",
        "lambda" => "\u{3bb}",
        "mu" => "\u{3bc}",
        "nu" => "\u{3bd}",
        "xi" => "\u{3be}",
        "pi" => "\u{3c0}",
        "rho" => "\u{3c1}",
        "sigma" => "\u{3c3}",
        "varsigma" => "\u{3c2}",
        "tau" => "\u{3c4}",
        "upsilon" => "\u{3c5}",
        "phi" | "varphi" => "\u{3c6}",
        "chi" => "\u{3c7}",
        "psi" => "\u{3c8}",
        "omega" => "\u{3c9}",
        "Gamma" => "\u{393}",
        "Delta" => "\u{394}",
        "Theta" => "\u{398}",
        "Lambda" => "\u{39b}",
        "Xi" => "\u{39e}",
        "Pi" => "\u{3a0}",
        "Sigma" => "\u{3a3}",
        "Upsilon" => "\u{3a5}",
        "Phi" => "\u{3a6}",
        "Psi" => "\u{3a8}",
        "Omega" => "\u{3a9}",
        "infty" => "\u{221e}",
        "leq" | "le" => "\u{2264}",
        "geq" | "ge" => "\u{2265}",
        "ll" => "\u{226a}",
        "gg" => "\u{226b}",
        "neq" | "ne" => "\u{2260}",
        "approx" => "\u{2248}",
        "equiv" => "\u{2261}",
        "cong" => "\u{2245}",
        "sim" => "\u{223c}",
        "simeq" => "\u{2243}",
        "propto" => "\u{221d}",
        "times" => "\u{d7}",
        "div" => "\u{f7}",
        "cdot" => "\u{b7}",
        "ast" => "\u{2217}",
        "star" => "\u{22c6}",
        "circ" => "\u{2218}",
        "bullet" => "\u{2022}",
        "pm" => "\u{b1}",
        "mp" => "\u{2213}",
        "oplus" => "\u{2295}",
        "otimes" => "\u{2297}",
        "wedge" | "land" => "\u{2227}",
        "vee" | "lor" => "\u{2228}",
        "neg" | "lnot" => "\u{ac}",
        "cap" => "\u{2229}",
        "cup" => "\u{222a}",
        "setminus" => "\u{2216}",
        "in" => "\u{2208}",
        "notin" => "\u{2209}",
        "ni" => "\u{220b}",
        "subset" => "\u{2282}",
        "supset" => "\u{2283}",
        "subseteq" => "\u{2286}",
        "supseteq" => "\u{2287}",
        "emptyset" | "varnothing" => "\u{2205}",
        "forall" => "\u{2200}",
        "exists" => "\u{2203}",
        "nexists" => "\u{2204}",
        "therefore" => "\u{2234}",
        "because" => "\u{2235}",
        "perp" => "\u{22a5}",
        "parallel" | "|" | "Vert" | "lVert" | "rVert" => "\u{2016}",
        "mid" | "vert" | "lvert" | "rvert" => "|",
        "angle" => "\u{2220}",
        "triangle" => "\u{25b3}",
        "rightarrow" | "to" => "\u{2192}",
        "leftarrow" | "gets" => "\u{2190}",
        "leftrightarrow" => "\u{2194}",
        "uparrow" => "\u{2191}",
        "downarrow" => "\u{2193}",
        "Rightarrow" | "implies" => "\u{21d2}",
        "Leftarrow" => "\u{21d0}",
        "Leftrightarrow" | "iff" => "\u{21d4}",
        "mapsto" => "\u{21a6}",
        "langle" => "\u{27e8}",
        "rangle" => "\u{27e9}",
        "lfloor" => "\u{230a}",
        "rfloor" => "\u{230b}",
        "lceil" => "\u{2308}",
        "rceil" => "\u{2309}",
        "lbrace" => "{",
        "rbrace" => "}",
        "partial" => "\u{2202}",
        "nabla" => "\u{2207}",
        "hbar" => "\u{210f}",
        "ell" => "\u{2113}",
        "Re" => "\u{211c}",
        "Im" => "\u{2111}",
        "aleph" => "\u{2135}",
        "degree" => "\u{b0}",
        "prime" => "\u{2032}",
        "dagger" => "\u{2020}",
        "ldots" | "dots" => "\u{2026}",
        "cdots" => "\u{22ef}",
        "vdots" => "\u{22ee}",
        "ddots" => "\u{22f1}",
        "checkmark" => "\u{2713}",
        "square" | "Box" | "qed" => "\u{25a1}",
        _ => return None,
    })
}

/// Something to paint, placed from the start of its formula's baseline.
#[derive(Clone, Debug)]
enum Op {
    Text { x: f64, y: f64, text: String, size: f64, face: Face, family: &'static str },
    /// A line `width` wide: from the first point on, straight or, for three
    /// points each, curved.
    Line { from: (f64, f64), to: Vec<Segment>, width: f64 },
    Dot { x: f64, y: f64, radius: f64 },
}

#[derive(Clone, Copy, Debug)]
enum Segment {
    Straight(f64, f64),
    Curve([(f64, f64); 3]),
}

/// A formula arranged: how wide it is, how far it reaches above (`up`) and
/// below (`down`) its baseline, and what to paint.
#[derive(Clone, Debug, Default)]
pub struct Formula {
    pub width: f64,
    up: f64,
    down: f64,
    ops: Vec<Op>,
}

/// How far above the baseline fraction bars and brackets are centered,
/// where a minus sign is, by the font size.
const AXIS: f64 = 0.28;
/// How big scripts and the parts of a fraction are, by what they are in.
const SCRIPT: f64 = 0.65;
const FRACTION: f64 = 0.8;

impl Formula {
    /// Reads and arranges `source` at font size `size`.
    pub fn new(c: &cairo::Context, source: &str, size: f64) -> Self {
        lay_out(c, &parse(source), size)
    }

    /// How much further than a line of text of `size` it reaches up and
    /// down.
    pub fn beyond_line(&self, c: &cairo::Context, size: f64) -> (f64, f64) {
        let (ascent, height) = line_metrics(c, size);
        ((self.up - ascent).max(0.0), (self.down - (height - ascent)).max(0.0))
    }

    /// Paints it in the current color with its baseline starting at
    /// (`x`, `y`).
    pub fn paint(&self, c: &cairo::Context, x: f64, y: f64) {
        for op in &self.ops {
            match op {
                Op::Text { x: dx, y: dy, text, size, face, family } => {
                    select(c, family, *face, *size);
                    c.move_to(x + dx, y + dy);
                    let _ = c.show_text(text);
                }
                Op::Line { from, to, width } => {
                    c.set_line_width(*width);
                    c.move_to(x + from.0, y + from.1);
                    for segment in to {
                        match *segment {
                            Segment::Straight(dx, dy) => c.line_to(x + dx, y + dy),
                            Segment::Curve([p, q, r]) => {
                                c.curve_to(x + p.0, y + p.1, x + q.0, y + q.1, x + r.0, y + r.1);
                            }
                        }
                    }
                    let _ = c.stroke();
                }
                Op::Dot { x: dx, y: dy, radius } => {
                    c.new_path();
                    c.arc(x + dx, y + dy, *radius, 0.0, std::f64::consts::TAU);
                    let _ = c.fill();
                }
            }
        }
        c.new_path();
    }

    /// Takes in `other` with its baseline starting at (`x`, `y`) from this
    /// one's.
    fn place(&mut self, mut other: Formula, x: f64, y: f64) {
        for op in &mut other.ops {
            match op {
                Op::Text { x: ox, y: oy, .. } | Op::Dot { x: ox, y: oy, .. } => {
                    *ox += x;
                    *oy += y;
                }
                Op::Line { from, to, .. } => {
                    *from = (from.0 + x, from.1 + y);
                    for segment in to {
                        match segment {
                            Segment::Straight(ox, oy) => (*ox, *oy) = (*ox + x, *oy + y),
                            Segment::Curve(points) => points.iter_mut().for_each(|p| *p = (p.0 + x, p.1 + y)),
                        }
                    }
                }
            }
        }
        self.up = self.up.max(other.up - y);
        self.down = self.down.max(other.down + y);
        self.ops.append(&mut other.ops);
    }

    /// Takes in `other` right after what is here.
    fn append(&mut self, other: Formula) {
        let (at, width) = (self.width, other.width);
        self.place(other, at, 0.0);
        self.width += width;
    }

    fn line(&mut self, from: (f64, f64), to: &[(f64, f64)], width: f64) {
        let to = to.iter().map(|&(x, y)| Segment::Straight(x, y)).collect();
        self.ops.push(Op::Line { from, to, width });
    }
}

/// How wide the lines in a formula of font size `size` are.
fn pen(size: f64) -> f64 {
    (size * 0.05).max(0.4)
}

#[inline(never)]
fn lay_out(c: &cairo::Context, nodes: &[Node], size: f64) -> Formula {
    let mut row = Formula::default();
    for node in nodes {
        row.append(lay_out_node(c, node, size));
    }
    row
}

#[inline(never)]
fn lay_out_node(c: &cairo::Context, node: &Node, size: f64) -> Formula {
    match node {
        Node::Text(text, face) => text_box(c, text, *face, size),
        Node::Space(ems) => Formula { width: ems * size, ..Formula::default() },
        Node::Group(inner) => lay_out(c, inner, size),
        Node::Named(name) => text_box(c, name, UPRIGHT, size),
        Node::Big { symbol, .. } => big_box(c, symbol, size),
        Node::Frac { top, bottom, bar } => fraction(c, top, bottom, *bar, size),
        Node::Sqrt { index, inner } => root(c, index.as_deref(), inner, size),
        Node::Scripts { base, sup, sub } => scripts(c, base, sup.as_deref(), sub.as_deref(), size),
        Node::Fenced { left, right, inner } => fenced(c, *left, *right, inner, size),
        Node::Marked(mark, inner) => marked(c, *mark, inner, size),
        Node::Table { rows, columns, gap } => table_box(c, rows, columns, *gap, size),
    }
}

/// An operator bigger than the text beside it.
#[inline(never)]
fn big_box(c: &cairo::Context, symbol: &str, size: f64) -> Formula {
    // Bigger, and centered where a minus sign is.
    let big = text_box(c, symbol, UPRIGHT, size * 1.5);
    let ink = ink_of(&big, c);
    let shift = -AXIS * size - (ink.0 + ink.1) / 2.0;
    let mut out = Formula { width: big.width, ..Formula::default() };
    out.place(Formula { up: -ink.0, down: ink.1, ..big }, 0.0, shift);
    out
}

/// One above the other, with a bar between if `bar`.
#[inline(never)]
fn fraction(c: &cairo::Context, top: &[Node], bottom: &[Node], bar: bool, size: f64) -> Formula {
    let (top, bottom) = (lay_out(c, top, size * FRACTION), lay_out(c, bottom, size * FRACTION));
    let width = top.width.max(bottom.width) + size * 0.2;
    let axis = -AXIS * size;
    let gap = size * 0.04;
    let mut out = Formula { width: width + size * 0.1, ..Formula::default() };
    let start = size * 0.05;
    let (tx, bx) = (start + (width - top.width) / 2.0, start + (width - bottom.width) / 2.0);
    let (ty, by) = (axis - gap - top.down, axis + gap + bottom.up);
    out.place(top, tx, ty);
    out.place(bottom, bx, by);
    if bar {
        out.line((start, axis), &[(start + width, axis)], pen(size));
    }
    out
}

/// A root sign around `inner`, as high as that.
#[inline(never)]
fn root(c: &cairo::Context, index: Option<&[Node]>, inner: &[Node], size: f64) -> Formula {
    let inner = lay_out(c, inner, size);
    let (up, down) = (inner.up.max(size * 0.7), inner.down.max(size * 0.1));
    let mut out = Formula::default();
    let hook = size * 0.55;
    let mut start = 0.0;
    if let Some(index) = index {
        let index = lay_out(c, index, size * 0.55);
        start = (index.width - hook * 0.45).max(0.0);
        let y = -(up + down) * 0.45 + down;
        out.place(index, 0.0, y);
    }
    let (top, right) = (-up - size * 0.02, start + hook + inner.width + size * 0.1);
    let low = down * 0.8;
    let points = [
        (start + hook * 0.2, low - (low - top) * 0.5),
        (start + hook * 0.5, low),
        (start + hook * 0.9, top),
        (right, top),
    ];
    out.line((start, low - (low - top) * 0.42), &points, pen(size));
    out.place(inner, start + hook, 0.0);
    out.width = right + size * 0.08;
    out.up = out.up.max(-top + pen(size));
    out
}

/// `inner` between brackets as high as it is.
#[inline(never)]
fn fenced(c: &cairo::Context, left: Option<char>, right: Option<char>, inner: &[Node], size: f64) -> Formula {
    let is_table = matches!(inner, [Node::Table { .. }]);
    let inner = lay_out(c, inner, size);
    // As high above the axis as below it.
    let axis = AXIS * size;
    let half = (inner.up - axis).max(inner.down + axis).max(size * 0.5) * 0.98;
    let mut out = Formula::default();
    let gap = Formula { width: if is_table { size * 0.12 } else { 0.0 }, ..Formula::default() };
    for (part, opens) in [(left, true), (right, false)] {
        if !opens {
            out.append(gap.clone());
            out.append(inner.clone());
            out.append(gap.clone());
        }
        if let Some(fence) = part {
            out.append(fence_box(fence, half, size));
        }
    }
    out
}

/// Rows below each other, `gap` font sizes between the columns.
#[inline(never)]
fn table_box(c: &cairo::Context, rows: &[Vec<Vec<Node>>], columns: &[Align], gap: f64, size: f64) -> Formula {
    let rows: Vec<Vec<Formula>> =
        rows.iter().map(|row| row.iter().map(|cell| lay_out(c, cell, size)).collect()).collect();
    let count = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<f64> =
        (0..count).map(|i| rows.iter().filter_map(|row| row.get(i)).map(|cell| cell.width).fold(0.0, f64::max)).collect();
    let (ascent, height) = line_metrics(c, size);
    let mut out = Formula::default();
    let mut y = 0.0;
    for (r, row) in rows.into_iter().enumerate() {
        let up = row.iter().map(|cell| cell.up).fold(ascent, f64::max);
        let down = row.iter().map(|cell| cell.down).fold(height - ascent, f64::max);
        y += if r > 0 { size * 0.2 + up } else { up };
        let mut x = 0.0;
        for (i, cell) in row.into_iter().enumerate() {
            let room = widths[i] - cell.width;
            let shift = match columns[i % columns.len()] {
                Align::Left => 0.0,
                Align::Center => room / 2.0,
                Align::Right => room,
            };
            out.place(cell, x + shift, y);
            x += widths[i] + gap * size;
        }
        y += down;
    }
    let width = widths.iter().sum::<f64>() + gap * size * count.saturating_sub(1) as f64;
    // Its middle comes to where a minus sign is.
    let shift = -AXIS * size - y / 2.0;
    let mut centered = Formula { width, up: y / 2.0 + AXIS * size, down: y / 2.0 - AXIS * size, ..Formula::default() };
    centered.place(Formula { up: 0.0, down: y, ..out }, 0.0, shift);
    centered
}

/// `base` with a script above and below, or beside it.
#[inline(never)]
fn scripts(c: &cairo::Context, base: &[Node], sup: Option<&[Node]>, sub: Option<&[Node]>, size: f64) -> Formula {
    let small = |script: Option<&[Node]>| script.map(|nodes| lay_out(c, nodes, size * SCRIPT));
    let (sup, sub) = (small(sup), small(sub));
    let base_box = lay_out(c, base, size);
    let stacked = matches!(base, [Node::Named(_) | Node::Big { limits: true, .. }]);
    if stacked {
        let width = [Some(&base_box), sup.as_ref(), sub.as_ref()].into_iter().flatten().map(|f| f.width).fold(0.0, f64::max);
        let mut out = Formula { width, ..Formula::default() };
        let (up, down) = match base {
            // Set off from the letters, not from the whole line's height.
            [Node::Named(_)] => (size * 0.75, size * 0.05),
            _ => (base_box.up, base_box.down),
        };
        let middle = |f: &Formula| (width - f.width) / 2.0;
        if let Some(sup) = sup {
            let x = middle(&sup);
            let y = -up - sup.down;
            out.place(sup, x, y);
        }
        if let Some(sub) = sub {
            let x = middle(&sub);
            let y = down + sub.up;
            out.place(sub, x, y);
        }
        let x = middle(&base_box);
        out.place(base_box, x, 0.0);
        out.width += size * 0.08;
        return out;
    }
    // Text keeps its scripts where they always are; something higher has
    // them at its corners.
    let tall = !matches!(base, [] | [Node::Text(..)]);
    let up = if tall { (base_box.up - size * 0.55).max(size * 0.38) } else { size * 0.38 };
    let down = if tall { (base_box.down - size * 0.02).max(size * 0.2) } else { size * 0.2 };
    let mut out = base_box;
    let x = out.width;
    let wide = sup.as_ref().map_or(0.0, |f| f.width).max(sub.as_ref().map_or(0.0, |f| f.width));
    if let Some(sup) = sup {
        out.place(sup, x, -up);
    }
    if let Some(sub) = sub {
        out.place(sub, x, down);
    }
    out.width += wide + size * 0.04;
    out
}

#[inline(never)]
fn marked(c: &cairo::Context, mark: Mark, inner: &[Node], size: f64) -> Formula {
    let inner = lay_out(c, inner, size);
    let width = inner.width;
    let ink = if inner.ops.is_empty() { (-size * 0.5, 0.0) } else { ink_of(&inner, c) };
    let line = pen(size);
    let (middle, top) = (width / 2.0, ink.0 - size * 0.1);
    let mut out = inner;
    match mark {
        Mark::Hat => {
            let half = (width * 0.4).clamp(size * 0.16, size * 0.6);
            out.line((middle - half, top), &[(middle, top - size * 0.14), (middle + half, top)], line);
        }
        Mark::Tilde => {
            let (half, h) = ((width * 0.4).clamp(size * 0.18, size * 0.6), size * 0.1);
            let y = top - h / 2.0;
            let curve = [(middle - half * 0.3, y - h * 1.6), (middle + half * 0.3, y + h * 1.6), (middle + half, y - h * 0.4)];
            out.ops.push(Op::Line { from: (middle - half, y + h * 0.4), to: vec![Segment::Curve(curve)], width: line });
        }
        Mark::Vec => {
            let (from, to) = ((middle - size * 0.22).min(0.0).max(-size * 0.05), (middle + size * 0.25).max(width));
            let (y, head) = (top - size * 0.08, size * 0.1);
            out.line((from, y), &[(to, y)], line);
            out.line((to - head, y - head * 0.8), &[(to, y), (to - head, y + head * 0.8)], line);
        }
        Mark::Dot | Mark::DoubleDot => {
            let apart = if mark == Mark::Dot { &[0.0][..] } else { &[-0.12, 0.12][..] };
            for dx in apart {
                out.ops.push(Op::Dot { x: middle + dx * size, y: top - size * 0.05, radius: size * 0.055 });
            }
        }
        Mark::Overline => out.line((0.0, top), &[(width, top)], line),
        Mark::Underline => {
            let y = ink.1.max(0.0) + size * 0.12;
            out.line((0.0, y), &[(width, y)], line);
            out.down = out.down.max(y + line);
        }
        Mark::Boxed => {
            let pad = size * 0.2;
            let (up, down) = (out.up + pad / 2.0, out.down + pad / 2.0);
            let mut boxed = Formula { width: width + 2.0 * pad, up: up + line, down: down + line, ..Formula::default() };
            boxed.place(out, pad, 0.0);
            let right = width + 2.0 * pad - line / 2.0;
            let left = line / 2.0;
            boxed.line((left, -up), &[(right, -up), (right, down), (left, down), (left, -up - line / 2.0)], line);
            return boxed;
        }
    }
    out.up = out.up.max(-top + size * 0.2);
    out
}

/// A bracket reaching `half` above and below where a minus sign is.
#[inline(never)]
fn fence_box(fence: char, half: f64, size: f64) -> Formula {
    let axis = -AXIS * size;
    let (top, bottom) = (axis - half, axis + half);
    let line = pen(size) * 1.1;
    let pad = size * 0.08;
    // A little wider the higher it is.
    let w = (size * 0.2 + half * 0.08).min(size * 0.45);
    let (near, far) = (pad, pad + w);
    let mut out = Formula { width: w + 2.0 * pad, up: -top, down: bottom, ops: Vec::new() };
    match fence {
        '(' | ')' => {
            let (tip, belly) = if fence == '(' { (far, near - w * 0.35) } else { (near, far + w * 0.35) };
            let curve = [(belly, top + half * 0.55), (belly, bottom - half * 0.55), (tip, bottom)];
            out.ops.push(Op::Line { from: (tip, top), to: vec![Segment::Curve(curve)], width: line });
        }
        '[' | '\u{230a}' | '\u{2308}' | ']' | '\u{230b}' | '\u{2309}' => {
            let (spine, tip) = if matches!(fence, '[' | '\u{230a}' | '\u{2308}') { (near, far) } else { (far, near) };
            let at_top = !matches!(fence, '\u{230a}' | '\u{230b}');
            let at_bottom = !matches!(fence, '\u{2308}' | '\u{2309}');
            let mut points = vec![(spine, top), (spine, bottom)];
            if at_bottom {
                points.push((tip, bottom));
            }
            out.line(if at_top { (tip, top) } else { (spine, top) }, &points, line);
        }
        '{' | '}' => {
            let (point, tip) = if fence == '{' { (near, far) } else { (far, near) };
            let spine = (point + tip) / 2.0;
            let bend = (half * 0.35).min(size * 0.3);
            let to = vec![
                Segment::Curve([(spine, top), (spine, top + bend * 0.3), (spine, top + bend)]),
                Segment::Straight(spine, axis - bend),
                Segment::Curve([(spine, axis - bend * 0.3), (spine, axis), (point, axis)]),
                Segment::Curve([(spine, axis), (spine, axis + bend * 0.3), (spine, axis + bend)]),
                Segment::Straight(spine, bottom - bend),
                Segment::Curve([(spine, bottom - bend * 0.3), (spine, bottom), (tip, bottom)]),
            ];
            out.ops.push(Op::Line { from: (tip, top), to, width: line });
        }
        '\u{27e8}' => out.line((far, top), &[(near, axis), (far, bottom)], line),
        '\u{27e9}' => out.line((near, top), &[(far, axis), (near, bottom)], line),
        '/' => out.line((far, top), &[(near, bottom)], line),
        '\\' => out.line((near, top), &[(far, bottom)], line),
        '\u{2016}' => {
            let apart = size * 0.16;
            out.line((pad, top), &[(pad, bottom)], line);
            out.line((pad + apart, top), &[(pad + apart, bottom)], line);
            out.width = 2.0 * pad + apart;
        }
        _ => {
            out.line((pad, top), &[(pad, bottom)], line);
            out.width = 2.0 * pad;
        }
    }
    out
}

fn select(c: &cairo::Context, family: &str, face: Face, size: f64) {
    let slant = if face.italic { cairo::FontSlant::Italic } else { cairo::FontSlant::Normal };
    let weight = if face.bold { cairo::FontWeight::Bold } else { cairo::FontWeight::Normal };
    c.select_font_face(family, slant, weight);
    c.set_font_size(size);
}

#[inline(never)]
fn text_box(c: &cairo::Context, text: &str, face: Face, size: f64) -> Formula {
    let (ascent, height) = line_metrics(c, size);
    let mut out = Formula { up: ascent, down: height - ascent, ..Formula::default() };
    let mut run = String::new();
    let mut run_family = "";
    let mut flush = |run: &mut String, family: &'static str| {
        if run.is_empty() {
            return;
        }
        select(c, family, face, size);
        let width = c.text_extents(run).map_or(0.0, |e| e.x_advance());
        out.ops.push(Op::Text { x: out.width, y: 0.0, text: std::mem::take(run), size, face, family });
        out.width += width;
    };
    for ch in text.chars() {
        let family = family_with(c, ch, face);
        if family != run_family {
            flush(&mut run, run_family);
            run_family = family;
        }
        run.push(ch);
    }
    flush(&mut run, run_family);
    out
}

/// The font for `ch`: the everyday one if it has it, else the first of some
/// with many signs that does - cairo by itself shows an empty box then.
fn family_with(c: &cairo::Context, ch: char, face: Face) -> &'static str {
    let usual = system_family(if face.mono { "Monospace" } else { "Sans" });
    if ch.is_ascii() {
        return usual;
    }
    const OTHERS: [&str; 9] = [
        "DejaVu Sans",
        "Noto Sans Math",
        "Cambria Math",
        "STIX Two Math",
        "Latin Modern Math",
        "Segoe UI Symbol",
        "Noto Sans Symbols 2",
        "Noto Sans",
        "FreeSerif",
    ];
    thread_local! {
        static KNOWN: RefCell<HashMap<(char, Face), &'static str>> = RefCell::default();
    }
    if let Some(family) = KNOWN.with(|known| known.borrow().get(&(ch, face)).copied()) {
        return family;
    }
    let has = |family: &str| {
        select(c, family, face, 16.0);
        let glyphs = c.scaled_font().text_to_glyphs(0.0, 0.0, ch.encode_utf8(&mut [0; 4]));
        glyphs.is_ok_and(|(glyphs, _)| glyphs.first().is_some_and(|g| g.index() != 0))
    };
    let family = std::iter::once(usual).chain(OTHERS).find(|family| has(family)).unwrap_or(usual);
    KNOWN.with(|known| known.borrow_mut().insert((ch, face), family));
    family
}

/// How far the letters in `formula` themselves reach: top and bottom, down
/// from the baseline.
fn ink_of(formula: &Formula, c: &cairo::Context) -> (f64, f64) {
    let mut ink: Option<(f64, f64)> = None;
    for op in &formula.ops {
        let (top, bottom) = match op {
            Op::Text { y, text, size, face, family, .. } => {
                select(c, family, *face, *size);
                match c.text_extents(text) {
                    Ok(e) if e.height() > 0.0 => (y + e.y_bearing(), y + e.y_bearing() + e.height()),
                    _ => continue,
                }
            }
            _ => (-formula.up, formula.down),
        };
        ink = Some(ink.map_or((top, bottom), |(t, b)| (t.min(top), b.max(bottom))));
    }
    ink.unwrap_or((-formula.up, formula.down))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> cairo::Context {
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 400, 200).unwrap();
        cairo::Context::new(&surface).unwrap()
    }

    fn text(s: &str) -> Node {
        Node::Text(s.into(), ITALIC)
    }

    #[test]
    fn letters_slant_and_the_rest_stands_upright() {
        assert_eq!(parse("2x"), [Node::Text("2".into(), UPRIGHT), text("x")]);
        assert_eq!(parse("\\alpha"), [text("\u{3b1}")]);
        assert_eq!(parse("\\sin x")[0], Node::Text("sin ".into(), UPRIGHT));
        assert_eq!(parse("\\nope"), [text("nope")], "an unknown command stays legible");
        assert_eq!(parse("\\{a\\}").len(), 3);
        assert_eq!(parse("x\\,y"), [text("x"), Node::Space(0.17), text("y")]);
    }

    #[test]
    fn both_scripts_sit_at_the_same_letter() {
        let scripts = |sup: &str, sub: &str| Node::Scripts {
            base: vec![text("x")],
            sup: Some(vec![text(sup)]),
            sub: Some(vec![text(sub)]),
        };
        assert_eq!(parse("ax_i^n"), [text("a"), scripts("n", "i")]);
        assert_eq!(parse("ax^n_i"), [text("a"), scripts("n", "i")]);
        let c = context();
        let width = |source: &str| Formula::new(&c, source, 20.0).width;
        assert!((width("x_i^n") - width("x^n").max(width("x_i"))).abs() < 1e-6);
        assert!(!parse("^2").is_empty() && !parse("x^").is_empty());
    }

    #[test]
    fn groups_nest_and_their_braces_dont_show() {
        let Node::Frac { top, bottom, .. } = &parse("\\frac{\\frac{a}{b}}{c}")[0] else { panic!() };
        assert!(matches!(top[0], Node::Frac { .. }));
        assert_eq!(bottom, &[text("c")]);
        assert_eq!(parse("{ab}"), [Node::Group(vec![text("ab")])]);
        assert_eq!(parse("\\frac12").len(), 1);
        assert!(matches!(&parse("\\sqrt[3]{x}")[0], Node::Sqrt { index: Some(_), .. }));
    }

    #[test]
    fn matrices_and_cases_have_rows_and_brackets() {
        let source = "\\begin{pmatrix} a & b \\\\ c & \\frac{1}{2} \\\\ \\end{pmatrix} x";
        let nodes = parse(source);
        let Node::Fenced { left: Some('('), right: Some(')'), inner } = &nodes[0] else { panic!("{nodes:?}") };
        let Node::Table { rows, .. } = &inner[0] else { panic!() };
        assert_eq!(rows.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2]);
        assert_eq!(rows[1][0], [text("c")]);
        assert_eq!(nodes.len(), 2 + 1, "what follows isn't lost: {nodes:?}");
        assert!(matches!(&parse("\\begin{cases} 1 & x \\\\ 2 \\end{cases}")[0], Node::Fenced { right: None, .. }));
        // One environment inside another keeps its rows to itself.
        let nodes = parse("\\begin{matrix} \\begin{matrix} a \\\\ b \\end{matrix} & c \\end{matrix}");
        let Node::Table { rows, .. } = &nodes[0] else { panic!() };
        assert_eq!((rows.len(), rows[0].len()), (1, 2));
    }

    #[test]
    fn brackets_grow_with_what_is_in_them() {
        let nodes = parse("\\left( \\left[ x \\right] \\right.");
        assert!(matches!(&nodes[0], Node::Fenced { left: Some('('), right: None, inner } if inner.iter().any(|n| matches!(n, Node::Fenced { .. }))));
        let c = context();
        let (small, big) = (Formula::new(&c, "\\left(x\\right)", 20.0), Formula::new(&c, "\\left(\\frac{\\frac{a}{b}}{c}\\right)", 20.0));
        assert!(big.up + big.down > 1.5 * (small.up + small.down));
        assert_eq!(small.beyond_line(&c, 20.0).0, 0.0, "a plain one needs no more room than a line");
    }

    #[test]
    fn a_line_is_a_formula_unless_an_environment_runs_on() {
        assert_eq!(formula_lines("a\nb"), ["a", "b"]);
        assert_eq!(formula_lines("a \\\\ b\\\\\nc"), ["a ", " b", "c"]);
        assert_eq!(formula_lines("\\begin{matrix}\na \\\\\nb\n\\end{matrix}\nc").len(), 2);
        assert_eq!(formula_lines(""), [""]);
    }

    #[test]
    fn broken_and_endless_formulas_are_survived() {
        let c = context();
        let mut deep = "x".to_string();
        for _ in 0..500 {
            deep = format!("\\frac{{{deep}}}{{y}}");
        }
        let brackets = "\\left(".repeat(500);
        let matrices = "\\begin{matrix}".repeat(500);
        let scripts = "x^".repeat(500);
        for source in [&deep, &brackets, &matrices, &scripts, "\\", "{", "}", "\\frac", "\\begin", "\\begin{", "\\left", "\\sqrt[", "&", "\\end{x}", "\\right)", "\\begin{array}"] {
            let formula = Formula::new(&c, source, 16.0);
            formula.paint(&c, 0.0, 50.0);
            assert!(formula.width.is_finite() && formula.up.is_finite() && formula.down.is_finite());
        }
        assert!(c.status().is_ok());
    }
}
