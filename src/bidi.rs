//! Right-to-left text (Hebrew, Arabic) for egui.
//!
//! egui shapes text with harfrust, which guesses ONE direction per shaped run from its first
//! strong character, and it doesn't run the Unicode bidi algorithm. So a Hebrew word on its
//! own comes out right, but mixed lines ("פגישה עם Dan 12:30") don't.
//!
//! The fix: run the bidi algorithm ourselves, split each line into directional runs in visual
//! order, and give every run its own `LayoutJob` section. Then harfrust shapes each run with
//! the correct direction. RTL runs are passed in logical order (harfrust reverses them), and
//! RTL runs without RTL letters (spaces, punctuation) are reversed by hand.
//! Line wrapping happens *before* reordering, so wrapped Hebrew reads top-to-bottom correctly.

use egui::epaint::text::{ByteIndex, CharIndex, LayoutSection};
use egui::text::{CCursor, CCursorRange, LayoutJob, TextWrapping};
use egui::{Align, Color32, Context, FontFamily, FontId, Galley, Painter, Rect, TextFormat, Vec2, pos2, vec2};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use unicode_bidi::{Level, ParagraphBidiInfo};
use unicode_segmentation::UnicodeSegmentation;

fn is_rtl_char(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

pub fn has_rtl(s: &str) -> bool {
    s.chars().any(is_rtl_char)
}

/// The direction of the first letter that has one (true: right to left). Those of a name that's
/// kept by itself don't count (see [`isolate`]).
fn strong(s: &str) -> Option<bool> {
    let mut inside = 0;
    s.chars().find_map(|c| {
        match c {
            '\u{2066}'..='\u{2068}' => inside += 1,
            '\u{2069}' => inside -= 1,
            _ if inside > 0 => {}
            c if is_rtl_char(c) => return Some(true),
            c if c.is_alphabetic() => return Some(false),
            _ => {}
        }
        None
    })
}

/// True if the first strong character is right-to-left.
pub fn starts_rtl(s: &str) -> bool {
    strong(s) == Some(true)
}

fn mirror(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        c => c,
    }
}

/// Appends a section without merging it into the previous one. `LayoutJob::append` merges
/// sections with equal formats, which would glue the directional runs back into one shaping
/// run (whose direction harfrust would then guess wrongly).
fn push(job: &mut LayoutJob, s: &str, fmt: &TextFormat) {
    let start = job.text.len();
    job.text.push_str(s);
    job.sections.push(LayoutSection::new(ByteIndex(start)..ByteIndex(job.text.len()), fmt.clone()));
}

/// Which of its files a family takes a letter from: egui draws letters of different files as
/// pieces of their own, but doesn't say which those are.
fn file_of(ctx: &Context, family: &FontFamily, c: char) -> u8 {
    use skrifa::MetadataProvider;
    thread_local! {
        static SEEN: RefCell<HashMap<FontFamily, HashMap<char, u8>>> = RefCell::default();
    }
    // (marks that say which way to read and the like can't be seen)
    if matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}') {
        return 0;
    }
    if let Some(i) = SEEN.with_borrow(|s| s.get(family)?.get(&c).copied()) {
        return i;
    }
    // (a tab and thin spaces are drawn as spaces)
    let drawn = if matches!(c, '\t' | '\u{2009}' | '\u{202f}') { ' ' } else { c };
    let found = ctx.fonts(|f| {
        let all = f.definitions();
        let has = |name: &String| {
            let Some(d) = all.font_data.get(name) else { return false };
            skrifa::FontRef::from_index((*d.font).as_ref(), d.index).is_ok_and(|f| f.charmap().map(drawn).is_some_and(|g| g != skrifa::GlyphId::NOTDEF))
        };
        Some(all.families.get(family)?.iter().position(has).unwrap_or(0) as u8)
    });
    let Some(i) = found else { return 0 };
    SEEN.with_borrow_mut(|s| s.entry(family.clone()).or_default().insert(c, i));
    i
}

/// Appends a piece of one direction. egui draws the letters of every font file by themselves and
/// puts these pieces from left to right, so in right-to-left text a piece with an emoji in it, or
/// in a font without Hebrew letters, has to be turned here.
fn push_run(ctx: &Context, job: &mut LayoutJob, s: &str, fmt: &TextFormat, rtl: bool) {
    if !rtl {
        push(job, s, fmt);
        return;
    }
    let mut pieces: Vec<(u8, Range<usize>)> = vec![];
    for (i, g) in s.grapheme_indices(true) {
        let file = g.chars().next().map_or(0, |c| file_of(ctx, &fmt.font_id.family, c));
        match pieces.last_mut() {
            Some((last, r)) if *last == file => r.end = i + g.len(),
            _ => pieces.push((file, i..i + g.len())),
        }
    }
    for (_, r) in pieces.into_iter().rev() {
        let t = &s[r];
        if has_rtl(t) { push(job, t, fmt) } else { push(job, &reversed(t), fmt) }
    }
}

/// Spaces, signs and emoji of a right-to-left line, as egui needs them. (A flag or a hand with a
/// skin color is several characters that belong together.)
pub fn reversed(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for g in s.graphemes(true).rev() {
        out.extend(g.chars().map(mirror));
    }
    out
}

/// The directions of a paragraph's letters. (They take all of it: where English words go on in the
/// next row of a Hebrew paragraph, a comma between them is still one of theirs.)
pub struct Order<'a>(Option<ParagraphBidiInfo<'a>>);

impl<'a> Order<'a> {
    /// `text`: without a '\n'. `rtl`: the direction of the paragraph itself.
    pub fn new(text: &'a str, rtl: bool) -> Order<'a> {
        Order((rtl || has_rtl(text)).then(|| ParagraphBidiInfo::new(text, Some(if rtl { Level::rtl() } else { Level::ltr() }))))
    }

    /// The pieces of one row, from left to right: (which bytes of the text, is right-to-left).
    pub fn runs(&self, row: Range<usize>) -> Vec<(Range<usize>, bool)> {
        if row.is_empty() {
            return vec![];
        }
        let Some(info) = &self.0 else { return vec![(row, false)] };
        let (levels, runs) = info.visual_runs(row);
        runs.into_iter().map(|r| { let back = levels[r.start].is_rtl(); (r, back) }).collect()
    }
}

/// How many bytes at the start of `s` fit in `width`: at least one sign, and none cut in two.
fn fitting(s: &str, width: f32, measure: &dyn Fn(&str) -> f32) -> usize {
    let ends: Vec<usize> = s.grapheme_indices(true).map(|(i, g)| i + g.len()).collect();
    let n = ends.partition_point(|&e| measure(&s[..e]) <= width);
    ends.get(n.saturating_sub(1)).copied().unwrap_or(s.len())
}

/// Greedy word wrap on the *logical* text: its paragraphs, and which parts of each are a row. Adds
/// an ellipsis if cut.
fn wrap(p: &Painter, text: &str, font: &FontId, width: f32, max_rows: usize) -> Vec<(String, Vec<Range<usize>>)> {
    let measure = |s: &str| p.layout_no_wrap(s.to_string(), font.clone(), Color32::WHITE).size().x;
    let mut out: Vec<(String, Vec<Range<usize>>)> = vec![];
    let mut left = max_rows.max(1);
    let mut more = false;
    let mut paras = text.split('\n');
    while let Some(para) = paras.next().filter(|_| !more) {
        let mut rows = vec![];
        let (mut start, mut end, mut at) = (0, 0, 0);
        for word in para.split(' ') {
            let to = at + word.len();
            if start < end && measure(&para[start..to]) <= width {
                end = to;
            } else {
                if start < end {
                    rows.push(start..end);
                    left -= 1;
                }
                if left == 0 {
                    more = true;
                    break;
                }
                (start, end) = (at, to);
            }
            // a word that's longer than a row goes on in the next one
            while left > 1 && measure(&para[start..end]) > width {
                let to = start + fitting(&para[start..end], width, &measure);
                if to == end {
                    break;
                }
                rows.push(start..to);
                left -= 1;
                start = to;
            }
            at = to + 1;
        }
        if left > 0 {
            rows.push(start..end);
            left -= 1;
        }
        out.push((para.to_string(), rows));
        more |= left == 0 && paras.clone().any(|p| !p.trim().is_empty());
        if left == 0 {
            break;
        }
    }
    if let Some((para, rows)) = out.last_mut() {
        if let Some(last) = rows.last_mut().filter(|r| more || measure(&para[(*r).clone()]) > width) {
            let row = &para[last.clone()];
            let ends: Vec<usize> = row.grapheme_indices(true).map(|(i, g)| i + g.len()).collect();
            let n = ends.partition_point(|&e| measure(&format!("{}…", &row[..e])) <= width);
            let shown = row[..n.checked_sub(1).map_or(0, |i| ends[i])].trim_end().len();
            para.truncate(last.start + shown);
            para.push('…');
            last.end = para.len();
        }
    }
    out
}

/// Builds a layout job for `text`, wrapped to `width` and at most `max_rows` rows.
/// RTL paragraphs get right alignment (draw them at the right edge, see [`draw_x`]).
pub fn job(p: &Painter, text: &str, fmt: TextFormat, width: f32, max_rows: usize) -> LayoutJob {
    let mut job = LayoutJob::default();
    let max_rows = max_rows.max(1);
    if !has_rtl(text) {
        job.append(text, 0.0, fmt);
        job.wrap = TextWrapping {
            max_width: width.max(1.0),
            max_rows,
            break_anywhere: max_rows == 1,
            overflow_character: Some('…'),
        };
        return job;
    }
    // one base direction for the whole text, so wrapped rows keep the paragraph's direction
    let rtl = starts_rtl(text);
    for (para, rows) in wrap(p, text, &fmt.font_id, width.max(1.0), max_rows) {
        let order = Order::new(&para, rtl);
        for row in rows {
            if !job.sections.is_empty() {
                push(&mut job, "\n", &fmt);
            }
            for (r, back) in order.runs(row) {
                push_run(p.ctx(), &mut job, &para[r], &fmt, back);
            }
        }
    }
    if rtl {
        job.halign = Align::RIGHT;
    }
    job.wrap.max_width = f32::INFINITY;
    job
}

pub fn galley(p: &Painter, text: &str, font: FontId, color: Color32, width: f32, max_rows: usize) -> Arc<Galley> {
    p.layout_job(job(p, text, TextFormat::simple(font, color), width, max_rows))
}

/// `Painter::text` that gets right-to-left letters right: one line.
#[allow(dead_code)] // (this file is the same in several apps, and not each of them needs it)
pub fn text(p: &Painter, pos: egui::Pos2, anchor: egui::Align2, text: impl ToString, font: FontId, color: Color32) -> Rect {
    let text = text.to_string();
    if !has_rtl(&text) {
        return p.text(pos, anchor, text, font, color);
    }
    let mut job = job(p, &text, TextFormat::simple(font, color), f32::INFINITY, usize::MAX);
    job.halign = Align::LEFT;
    let g = p.layout_job(job);
    let rect = anchor.anchor_size(pos, g.size());
    p.galley(rect.min, g, color);
    rect
}

/// A name for the middle of a line: numbers and signs beside it stay where they are, whatever the
/// name's direction is.
pub fn isolate(name: &str) -> String {
    if has_rtl(name) { format!("\u{2068}{name}\u{2069}") } else { name.to_owned() }
}

/// Whether not all of `text` is shown. (egui only knows that when it cut the text itself.)
#[allow(dead_code)]
pub fn is_cut(g: &Galley, text: &str) -> bool {
    let dots = |s: &str| s.matches('…').count();
    g.elided || dots(&g.job.text) > dots(text) || g.job.text.chars().count() < text.chars().count()
}

/// X coordinate to pass to `Painter::galley` so the text sits inside [left, right].
pub fn draw_x(g: &Galley, left: f32, right: f32) -> f32 {
    if g.job.halign == Align::RIGHT { right } else { left }
}

// ------------------------------------------------------------------ where the letters are

/// A character of a row, or several that are one sign (a hand with a skin color, a letter with its
/// vowel points), and where it is.
#[derive(Clone, Copy, Debug)]
struct Sign {
    /// its characters' numbers in the row
    from: usize,
    to: usize,
    left: f32,
    right: f32,
    rtl: bool,
}

impl Sign {
    /// Its edge where reading it begins, …
    fn start(&self) -> f32 {
        if self.rtl { self.right } else { self.left }
    }
    /// … and where it ends.
    fn end(&self) -> f32 {
        if self.rtl { self.left } else { self.right }
    }
}

/// A row of a text: its signs in the order they're read in.
#[derive(Clone, Debug, Default)]
struct Line {
    signs: Vec<Sign>,
    rtl: bool,
}

/// How wide a sign is. (A long text asks for every letter in every frame, so they're kept.)
fn sign_width(ui: &egui::Ui, font: &FontId, s: &str) -> f32 {
    #[derive(Default)]
    struct Seen {
        scale: f32,
        fonts: HashMap<(u32, FontFamily), HashMap<String, f32>>,
    }
    thread_local! {
        static SEEN: RefCell<Seen> = RefCell::default();
    }
    SEEN.with_borrow_mut(|seen| {
        if seen.scale != ui.pixels_per_point() {
            *seen = Seen { scale: ui.pixels_per_point(), ..Default::default() };
        }
        let widths = seen.fonts.entry((font.size.to_bits(), font.family.clone())).or_default();
        if let Some(w) = widths.get(s) {
            return *w;
        }
        let w = ui.fonts_mut(|f| f.layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE)).size().x;
        widths.insert(s.to_owned(), w);
        w
    })
}

/// Which lines go right to left: by their first letter. One without letters goes on like the one
/// before it.
fn directions(text: &str) -> Vec<bool> {
    let mut last = starts_rtl(text);
    text.split('\n')
        .map(|l| {
            last = strong(l).unwrap_or(last);
            last
        })
        .collect()
}

/// Cuts a line into rows that fit, each with the spaces that come after it.
fn rows_of(line: &str, width: f32, measure: &dyn Fn(&str) -> f32) -> Vec<Range<usize>> {
    let mut rows = vec![];
    let (mut start, mut end) = (0, 0);
    for word in line.split_inclusive(' ') {
        let to = end + word.len();
        if end > start && measure(line[start..to].trim_end()) > width {
            rows.push(start..end);
            start = end;
        }
        // too long for any row: it breaks anywhere
        while measure(line[start..to].trim_end()) > width {
            let cut = start + fitting(&line[start..to], width, measure);
            if cut >= to {
                break;
            }
            rows.push(start..cut);
            start = cut;
        }
        end = to;
    }
    rows.push(start..line.len());
    rows
}

/// A row of a text, before it has a place.
struct Row {
    /// which bytes of the text
    bytes: Range<usize>,
    newline: bool,
    rtl: bool,
    /// from left to right: (which bytes of the text, right to left)
    runs: Vec<(Range<usize>, bool)>,
}

/// The rows of a text, in the order it's read in. `width` 0: it isn't wrapped.
fn rows(text: &str, width: f32, measure: &dyn Fn(&str) -> f32) -> Vec<Row> {
    let mut out = vec![];
    let mut at = 0;
    for (para, rtl) in text.split('\n').zip(directions(text)) {
        let order = Order::new(para, rtl);
        for r in if width > 0.0 { rows_of(para, width, measure) } else { vec![0..para.len()] } {
            let newline = r.end == para.len() && at + r.end < text.len();
            let runs = order.runs(r.clone()).into_iter().map(|(x, back)| (at + x.start..at + x.end, back)).collect();
            out.push(Row { bytes: at + r.start..at + r.end, newline, rtl, runs });
        }
        at += para.len() + 1;
    }
    out
}

/// How wide a text is.
fn width_of(ui: &egui::Ui, font: &FontId, s: &str) -> f32 {
    if s.is_empty() { 0.0 } else { ui.fonts_mut(|f| f.layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE)).size().x }
}

/// Lays the rows of `text` out. `parts` of it (bytes) can have a color of their own.
///
/// egui finds its cursor through `rows[..].glyphs[i]` = the i-th character in the order it's
/// *read* in. So the text is laid out in the order it's seen in (the right picture), and then
/// every row gets one glyph for each of its characters. Where they really are is in `lines`.
/// `None`: egui made other rows of it (that shouldn't happen).
fn lay(ui: &egui::Ui, text: &str, rows: &[Row], fmt: &TextFormat, parts: &[(Range<usize>, Color32)], width: f32, wrapped: bool, lines: &mut Vec<Line>) -> Option<Arc<Galley>> {
    lines.clear();
    let font = &fmt.font_id;
    let mut job = LayoutJob::default();
    for (i, row) in rows.iter().enumerate() {
        push(&mut job, if i == 0 { "" } else { "\n" }, fmt);
        for (r, back) in &row.runs {
            // (cut where the color changes)
            let mut cuts: Vec<usize> = parts.iter().flat_map(|p| [p.0.start, p.0.end]).filter(|c| r.contains(c)).chain([r.start, r.end]).collect();
            cuts.sort_unstable();
            cuts.dedup();
            let mut pieces: Vec<Range<usize>> = cuts.windows(2).map(|w| w[0]..w[1]).collect();
            if *back {
                pieces.reverse();
            }
            for r in pieces {
                let color = parts.iter().find(|p| p.0.contains(&r.start)).map_or(fmt.color, |p| p.1);
                push_run(ui.ctx(), &mut job, &text[r], &TextFormat { color, ..fmt.clone() }, *back);
            }
        }
    }
    job.wrap.max_width = f32::INFINITY;
    job.keep_trailing_whitespace = true;
    let visual = ui.fonts_mut(|f| f.layout_job(job));
    if visual.rows.len() != rows.len() {
        return None;
    }

    let ppp = ui.pixels_per_point();
    let mut g: Galley = (*visual).clone();
    let mut far = width;
    for (Row { bytes, newline, rtl, runs }, placed) in rows.iter().zip(&mut g.rows) {
        let t = &text[bytes.clone()];
        let content = placed.row.size.x;
        // where every sign is, from where the row starts
        let mut signs: Vec<Sign> = vec![];
        let mut x = 0.0;
        for (r, back) in runs {
            let s = &text[r.clone()];
            let wide = width_of(ui, font, s);
            let parts: Vec<(usize, f32)> = s.graphemes(true).map(|g| (g.chars().count(), sign_width(ui, font, g))).collect();
            let sum: f32 = parts.iter().map(|p| p.1).sum();
            let k = if sum > 0.0 { wide / sum } else { 1.0 };
            let mut from = text[bytes.start..r.start].chars().count();
            let mut read = 0.0;
            for (n, w) in parts {
                let w = w * k;
                let left = if *back { x + wide - read - w } else { x + read };
                signs.push(Sign { from, to: from + n, left, right: left + w, rtl: *back });
                read += w;
                from += n;
            }
            x += wide;
        }
        signs.sort_by_key(|s| s.from);
        let scale = if x > 0.0 { content / x } else { 1.0 };

        // spaces at its end don't count: they go over the edge
        let spare = width_of(ui, font, &t[t.trim_end_matches(' ').len()..]);
        let mut x = if *rtl { width - content } else { 0.0 };
        if !wrapped {
            x = x.max(0.0);
        }
        let x = (x * ppp).round() / ppp;
        placed.pos.x = x;
        placed.ends_with_newline = *newline;
        far = far.max(x + content - if wrapped && !rtl { spare } else { 0.0 });

        let row = Arc::make_mut(&mut placed.row);
        // The glyph list is replaced below, so the painter can no longer tell which vertices
        // belong to color emoji (and would tint them with the text color): bake their color now.
        let colored: Vec<usize> = row
            .visuals
            .glyph_vertex_range
            .clone()
            .filter(|&v| {
                let i = row.glyphs.partition_point(|g| g.first_vertex as usize <= v);
                i.checked_sub(1).and_then(|i| row.glyphs.get(i)).is_some_and(|g| g.is_color && !g.uv_rect.is_nothing())
            })
            .collect();
        for v in colored {
            let v = &mut row.visuals.mesh.vertices[v];
            v.color = Color32::from_white_alpha(v.color.a());
        }
        for s in &mut signs {
            (s.left, s.right) = (s.left * scale, s.right * scale);
        }
        if let Some(template) = row.glyphs.first().copied() {
            let end = row.visuals.glyph_vertex_range.end as u32;
            let chars: Vec<char> = t.chars().collect();
            row.glyphs = signs
                .iter()
                .flat_map(|s| (s.from..s.to).map(move |i| (i, s)))
                .map(|(i, s)| {
                    let mut gl = template;
                    gl.chr = chars[i];
                    // (all of a sign's width is its first character's)
                    let first = i == s.from;
                    gl.pos.x = if first { s.start() } else { s.end() };
                    gl.advance_width = if first { s.right - s.left } else { 0.0 };
                    gl.first_vertex = end;
                    gl.is_color = false;
                    gl
                })
                .collect();
        } else {
            row.glyphs.clear();
        }
        // where the cursor goes at the end of a row is `size.x`
        row.size.x = signs.last().map_or(0.0, Sign::end);
        for s in &mut signs {
            (s.left, s.right) = (s.left + x, s.right + x);
        }
        lines.push(Line { signs, rtl: *rtl });
    }
    let bottom = g.rows.last().map_or(0.0, |r| r.pos.y + r.row.size.y);
    g.rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(far, bottom));
    g.mesh_bounds = g.mesh_bounds.union(g.rect);
    g.job = Arc::new(LayoutJob::single_section(text.to_owned(), fmt.clone()));
    Some(Arc::new(g))
}

/// Lays `text` out for a text box. (`lines` stays empty for one without right-to-left letters: egui
/// does those by itself, see [`lines_of`].)
fn lay_box(ui: &egui::Ui, text: &str, font: &FontId, color: Color32, width: f32, multiline: bool, lines: &mut Vec<Line>) -> Arc<Galley> {
    lines.clear();
    let fmt = TextFormat::simple(font.clone(), color);
    if has_rtl(text) {
        let width = if width.is_finite() && width > 1.0 { width } else { 0.0 };
        let rows = rows(text, if multiline { width } else { 0.0 }, &|s| width_of(ui, font, s));
        if let Some(g) = lay(ui, text, &rows, &fmt, &[], width, multiline, lines) {
            return g;
        }
        lines.clear();
    }
    let mut job = LayoutJob::single_section(text.to_owned(), fmt);
    job.wrap.max_width = if multiline { width.max(1.0) } else { f32::INFINITY };
    job.keep_trailing_whitespace = true;
    ui.fonts_mut(|f| f.layout_job(job))
}

/// Where the signs are in a text that egui laid out by itself: it all goes from left to right.
fn lines_of(g: &Galley) -> Vec<Line> {
    let line = |r: &egui::epaint::text::PlacedRow| {
        let at = |k: usize| r.pos.x + r.x_offset(CharIndex(k));
        let chars: String = r.glyphs.iter().map(|g| g.chr).collect();
        let mut to = 0;
        let sign = |s: &str| {
            let from = to;
            to += s.chars().count();
            Sign { from, to, left: at(from), right: at(to), rtl: false }
        };
        Line { signs: chars.graphemes(true).map(sign).collect(), rtl: false }
    };
    g.rows.iter().map(line).collect()
}

/// Every row's first character.
fn row_starts(g: &Galley) -> Vec<usize> {
    let mut next = 0;
    g.rows
        .iter()
        .map(|r| {
            let first = next;
            next += r.glyphs.len() + usize::from(r.ends_with_newline);
            first
        })
        .collect()
}

/// Where the cursor is: (row, x), and whether the letter it stands at goes from right to left.
///
/// Where two directions meet, one place in the text is two places on screen: after "Dan" in
/// "שלום Dan שלום" is at the right of that word, and before the space that follows is at its left.
/// `prefer_next_row` says which it is: with the letter that comes after the cursor, or else with
/// the one before it.
fn caret(g: &Galley, lines: &[Line], at: CCursor) -> (usize, f32, bool) {
    let l = g.layout_from_cursor(at);
    let r = l.row.min(g.rows.len().saturating_sub(1));
    let k = l.column.0;
    let start = g.rows.get(r).map_or(0.0, |row| row.pos.x);
    let Some(line) = lines.get(r) else { return (r, start, false) };
    let before = line.signs.iter().find(|s| s.from < k && k <= s.to);
    let after = line.signs.iter().find(|s| s.from <= k && k < s.to);
    match (before, after) {
        (Some(s), None) => (r, s.end(), s.rtl),
        (Some(s), Some(_)) if !at.prefer_next_row => (r, s.end(), s.rtl),
        (_, Some(s)) => (r, s.start(), s.rtl),
        (None, None) => (r, start, line.rtl),
    }
}

/// The place in row `r` nearest to `x`: beside the sign that's there.
fn nearest(g: &Galley, lines: &[Line], r: usize, x: f32) -> CCursor {
    let base = row_starts(g).get(r).copied().unwrap_or_default();
    let at = |k: usize, next: bool| CCursor { index: CharIndex(base + k), prefer_next_row: next };
    let Some(line) = lines.get(r) else { return at(0, true) };
    let left = line.signs.iter().map(|s| s.left).fold(f32::INFINITY, f32::min);
    let right = line.signs.iter().map(|s| s.right).fold(f32::NEG_INFINITY, f32::max);
    if x <= left || x >= right {
        // beside the row: where it starts, or where it ends
        if (x <= left) != line.rtl {
            return at(0, true);
        }
        let soft = r + 1 < g.rows.len() && !g.rows[r].ends_with_newline;
        // (of a row that goes on below: not after the space there, which can't be seen)
        return match line.signs.last() {
            Some(s) if soft && g.rows[r].glyphs.get(s.from).is_some_and(|g| g.chr == ' ') => at(s.from, false),
            s => at(s.map_or(0, |s| s.to), false),
        };
    }
    let far = |s: &&Sign| (s.left - x).max(x - s.right).max(0.0);
    let Some(s) = line.signs.iter().filter(|s| s.right > s.left).min_by(|a, b| far(a).total_cmp(&far(b))) else { return at(0, true) };
    if (x < (s.left + s.right) / 2.0) == s.rtl { at(s.to, false) } else { at(s.from, true) }
}

/// The row at this height, or the one nearest to it.
fn row_at(g: &Galley, y: f32) -> usize {
    g.rows.iter().position(|r| y < r.pos.y + r.size.y).unwrap_or(g.rows.len().saturating_sub(1))
}

/// The place in the text nearest to `p` (in the galley's coordinates).
fn cursor_at(g: &Galley, lines: &[Line], p: Vec2) -> CCursor {
    nearest(g, lines, row_at(g, p.y), p.x)
}

/// The character that's at `p`. Beside a row: its first or its last one that can be seen. In an empty
/// row: where that is in the text.
fn char_at(g: &Galley, lines: &[Line], p: Vec2) -> usize {
    let r = row_at(g, p.y);
    let base = row_starts(g).get(r).copied().unwrap_or_default();
    let Some(line) = lines.get(r) else { return base };
    let wide = || line.signs.iter().filter(|s| s.right > s.left);
    if let Some(s) = wide().find(|s| s.left <= p.x && p.x < s.right) {
        return base + s.from;
    }
    let mut seen = wide().filter(|s| g.rows[r].glyphs.get(s.from).is_some_and(|g| !g.chr.is_whitespace()));
    let at_left = wide().all(|s| p.x < s.left);
    base + if at_left != line.rtl { seen.next() } else { seen.next_back() }.map_or(0, |s| s.from)
}

/// The word (`taps` 2) or the paragraph that the character `n` is in; nothing in an empty row.
fn around(text: &str, n: usize, taps: u32) -> Range<usize> {
    let total = text.chars().count();
    // (after the last letter is still with it)
    let n = if n >= total && !text.ends_with('\n') { total.saturating_sub(1) } else { n };
    let parts: Vec<&str> = if taps == 2 { text.split_word_bounds().collect() } else { text.split_inclusive('\n').collect() };
    let mut from = 0;
    for part in parts {
        let to = from + part.chars().count();
        if n < to {
            let end = to - usize::from(part.ends_with('\n'));
            return if from < end { from..end } else { n..n };
        }
        from = to;
    }
    n..n
}

/// One step to the right (or left) on screen, over one sign: in mixed text that isn't always the
/// next one.
fn sideways(g: &Galley, lines: &[Line], at: CCursor, right: bool, total: usize) -> CCursor {
    let (r, x, _) = caret(g, lines, at);
    let (Some(line), Some(&base)) = (lines.get(r), row_starts(g).get(r)) else { return at };
    let ahead = |s: &&Sign| s.right - s.left > 0.1 && if right { s.left > x - 0.05 } else { s.right < x + 0.05 };
    let near = |s: &&Sign| if right { s.left - x } else { x - s.right };
    let n = g.rows[r].glyphs.len();
    let newline = g.rows[r].ends_with_newline;
    let next_row = CCursor { index: CharIndex((base + n + usize::from(newline)).min(total)), prefer_next_row: true };
    match line.signs.iter().filter(ahead).min_by(|a, b| near(a).total_cmp(&near(b))) {
        Some(s) if right == s.rtl => CCursor { index: CharIndex(base + s.from), prefer_next_row: true },
        // (after the last space of a row that goes on below is where the next one starts)
        Some(s) if s.to == n && !newline && r + 1 < g.rows.len() => next_row,
        Some(s) => CCursor { index: CharIndex(base + s.to), prefer_next_row: false },
        // at the side of the row: on the one after it or before it, whichever comes there
        None if right != line.rtl => next_row,
        None => CCursor::new(base.saturating_sub(1)),
    }
}

/// Where the characters `sel` are, as few rectangles as possible.
fn marked(g: &Galley, lines: &[Line], sel: Range<usize>) -> Vec<Rect> {
    let mut out = vec![];
    for ((row, line), base) in g.rows.iter().zip(lines).zip(row_starts(g)) {
        let mut spans: Vec<(f32, f32)> = line.signs.iter().filter(|s| s.from + base < sel.end && sel.start < s.to + base).map(|s| (s.left, s.right)).collect();
        // a newline that's selected shows as a little at the end of its row
        let n = row.glyphs.len();
        if row.ends_with_newline && sel.contains(&(base + n)) {
            let (l, r) = line.signs.iter().fold((row.pos.x, row.pos.x), |(l, r), s| (l.min(s.left), r.max(s.right)));
            spans.push(if line.rtl { (l - 5.0, l) } else { (r, r + 5.0) });
        }
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut all: Vec<(f32, f32)> = vec![];
        for s in spans {
            match all.last_mut() {
                Some(m) if s.0 <= m.1 + 0.5 => m.1 = m.1.max(s.1),
                _ => all.push(s),
            }
        }
        out.extend(all.into_iter().map(|(l, r)| Rect::from_min_max(pos2(l, row.pos.y), pos2(r, row.pos.y + row.size.y))));
    }
    out
}

// ------------------------------------------------------------------ text to read

/// Like `ui.label`, for a text from elsewhere (a name, a title): in the right order, and as such it's
/// also selected and copied.
pub fn label(ui: &mut egui::Ui, text: impl Into<egui::RichText>) -> egui::Response {
    let text: egui::RichText = text.into();
    if !has_rtl(text.text()) {
        return ui.label(text);
    }
    let (text, mut fmt) = look(ui, text);
    if fmt.color == Color32::PLACEHOLDER {
        fmt.color = ui.visuals().text_color();
    }
    let (width, rows) = match ui.wrap_mode() {
        egui::TextWrapMode::Wrap => (ui.available_width(), usize::MAX),
        egui::TextWrapMode::Truncate => (ui.available_width(), 1),
        egui::TextWrapMode::Extend => (f32::INFINITY, usize::MAX),
    };
    Reading { width, rows, ..Reading::new(&text, fmt) }.show(ui).0
}

/// Text for a button, a menu item or a check box: one line, in the right order.
pub fn wt(ui: &egui::Ui, text: impl Into<egui::RichText>) -> egui::WidgetText {
    let text: egui::RichText = text.into();
    if !has_rtl(text.text()) {
        return text.into();
    }
    let (text, fmt) = look(ui, text);
    let mut job = job(ui.painter(), &text, fmt, f32::INFINITY, usize::MAX);
    job.halign = Align::LEFT;
    egui::WidgetText::LayoutJob(Arc::new(job))
}

fn look(ui: &egui::Ui, text: egui::RichText) -> (String, TextFormat) {
    let job = egui::WidgetText::from(text).into_layout_job(ui.style(), egui::FontSelection::Default, Align::Center);
    (job.text.clone(), job.sections.first().map(|s| s.format.clone()).unwrap_or_default())
}

/// `on_hover_text` for a text from elsewhere.
#[allow(dead_code)]
pub trait Tip {
    fn tip(self, text: impl Into<String>) -> Self;
}

impl Tip for egui::Response {
    fn tip(self, text: impl Into<String>) -> Self {
        let text: String = text.into();
        if !has_rtl(&text) {
            return self.on_hover_text(text);
        }
        self.on_hover_ui(|ui| {
            ui.set_max_width(ui.spacing().tooltip_width);
            label(ui, text);
        })
    }
}

/// What's selected in a text to read: characters, by their numbers. One text at a time has some.
#[derive(Clone)]
struct Picked {
    id: egui::Id,
    /// where it began, and where it goes to now (a letter's side, a word, or a paragraph)
    from: Range<usize>,
    to: Range<usize>,
    /// when and where the button went down, and how often in a row
    press: (f64, egui::Pos2, u32),
}

impl Picked {
    fn key() -> egui::Id {
        egui::Id::unique("what's selected in a text to read")
    }

    fn range(&self) -> Range<usize> {
        self.from.start.min(self.to.start)..self.from.end.max(self.to.end)
    }
}

/// A text with paragraphs, and maybe links, that can be selected and copied. (egui can't do that where
/// the letters are drawn in another order than they're read in.)
pub struct Reading<'a> {
    pub text: &'a str,
    pub fmt: TextFormat,
    /// bytes of the text in a color of their own
    pub links: &'a [(Range<usize>, Color32)],
    pub width: f32,
    /// it takes all of the width: right-to-left paragraphs are at its right side
    pub full: bool,
    /// how many rows of each paragraph are shown
    pub rows: usize,
    /// between paragraphs, and how high an empty one is
    pub gap: f32,
    pub empty: Option<f32>,
}

/// Where all of it is.
struct Placed {
    /// what's shown of the text, the links in that, and which ones they are
    text: String,
    links: Vec<(Range<usize>, Color32)>,
    which: Vec<usize>,
    g: Arc<Galley>,
    lines: Vec<Line>,
    size: Vec2,
}

impl<'a> Reading<'a> {
    pub fn new(text: &'a str, fmt: TextFormat) -> Reading<'a> {
        Reading { text, fmt, links: &[], width: f32::INFINITY, full: false, rows: usize::MAX, gap: 0.0, empty: None }
    }

    /// The text with paragraphs that are too long cut short, the links that are left in it, and which
    /// ones those are.
    fn cut(&self, p: &Painter) -> (String, Vec<(Range<usize>, Color32)>, Vec<usize>) {
        if self.rows == usize::MAX || !self.width.is_finite() {
            return (self.text.to_owned(), self.links.to_vec(), (0..self.links.len()).collect());
        }
        let (mut out, mut links, mut which, mut at) = (String::new(), vec![], vec![], 0);
        for (i, para) in self.text.split('\n').enumerate() {
            if i > 0 {
                out.push('\n');
            }
            let short = wrap(p, para, &self.fmt.font_id, self.width, self.rows).pop().map_or(String::new(), |w| w.0);
            let kept = if short.len() == para.len() { para.len() } else { short.trim_end_matches('…').len() };
            let start = out.len();
            for (k, (r, c)) in self.links.iter().enumerate() {
                let (a, b) = (r.start.max(at), r.end.min(at + kept));
                if a < b {
                    links.push((start + a - at..start + b - at, *c));
                    which.push(k);
                }
            }
            out.push_str(&short);
            at += para.len() + 1;
        }
        (out, links, which)
    }

    /// `None`: egui made other rows of it (that shouldn't happen).
    fn place(&self, ui: &egui::Ui) -> Option<Placed> {
        let (text, links, which) = self.cut(ui.painter());
        let font = self.fmt.font_id.clone();
        let measure = |s: &str| width_of(ui, &font, s);
        let rows = rows(&text, if self.width.is_finite() { self.width.max(1.0) } else { 0.0 }, &measure);
        let width = if self.full && self.width.is_finite() {
            self.width
        } else {
            rows.iter().map(|r| measure(text[r.bytes.clone()].trim_end_matches(' '))).fold(0.0, f32::max)
        };
        let mut lines = vec![];
        let mut g = (*lay(ui, &text, &rows, &self.fmt, &links, width, true, &mut lines)?).clone();
        // the paragraphs with their gaps
        let mut y = 0.0;
        for (row, r) in g.rows.iter_mut().zip(&rows) {
            row.pos.y = y;
            let whole = (r.bytes.start == 0 || text[..r.bytes.start].ends_with('\n')) && (r.newline || r.bytes.end == text.len());
            y += match self.empty {
                Some(h) if whole && text[r.bytes.clone()].trim().is_empty() => {
                    Arc::make_mut(&mut row.row).size.y = h;
                    h
                }
                _ => row.size.y + if r.newline { self.gap } else { 0.0 },
            };
        }
        g.rect = Rect::from_min_max(egui::Pos2::ZERO, pos2(g.rect.right(), y));
        g.mesh_bounds = g.rows.iter().map(|r| r.visuals.mesh_bounds.translate(r.pos.to_vec2())).fold(g.rect, Rect::union);
        Some(Placed { text, links, which, g: Arc::new(g), lines, size: vec2(width, y) })
    }

    /// Shows it. Also says which link the pointer is on.
    pub fn show(self, ui: &mut egui::Ui) -> (egui::Response, Option<usize>) {
        let Some(Placed { text, links, which, g, lines, size }) = self.place(ui) else {
            return (ui.label(egui::RichText::new(self.text).font(self.fmt.font_id).color(self.fmt.color)), None);
        };
        let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::hover());
        let selectable = ui.style().interaction.selectable_labels;
        let resp = if selectable || !links.is_empty() {
            // (the same text twice: the second one is another one)
            let pass = ui.ctx().cumulative_pass_nr();
            let nth = ui.data_mut(|d| {
                let seen = d.get_temp_mut_or_default::<(u64, HashMap<String, usize>)>(Picked::key());
                if seen.0 != pass {
                    *seen = (pass, HashMap::new());
                }
                let n = seen.1.entry(text.clone()).or_default();
                *n += 1;
                *n
            });
            let id = egui::Id::unique(("a text to read", &text, nth));
            ui.interact(rect, id, egui::Sense::click_and_drag() - egui::Sense::FOCUSABLE)
        } else {
            resp
        };
        // the character under the pointer
        let on = |p: egui::Pos2| {
            let p = p - rect.min;
            let r = g.rows.iter().position(|r| r.pos.y <= p.y && p.y < r.pos.y + r.size.y)?;
            Some(row_starts(&g)[r] + lines[r].signs.iter().find(|s| s.left <= p.x && p.x < s.right)?.from)
        };
        let byte = |n: usize| text.char_indices().nth(n).map_or(text.len(), |c| c.0);
        let link = resp.hover_pos().filter(|_| !links.is_empty()).and_then(on).and_then(|n| links.iter().position(|l| l.0.contains(&byte(n)))).map(|k| which[k]);
        if selectable {
            let sel = picked(ui, &resp, &text, |p| (cursor_at(&g, &lines, p - rect.min).index.0, char_at(&g, &lines, p - rect.min)));
            if let Some(sel) = sel.filter(|s| !s.is_empty() && ui.is_rect_visible(rect)) {
                let fill = ui.visuals().selection.bg_fill;
                for m in marked(&g, &lines, sel) {
                    ui.painter().rect_filled(m.translate(rect.min.to_vec2()), 0.0, fill);
                }
            }
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
            }
        }
        if link.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if ui.is_rect_visible(rect) {
            ui.painter().galley(rect.min, g, self.fmt.color);
        }
        (resp, link)
    }
}

/// The mouse and the keys on a text to read; returns what's selected in it. `near`: the place in the
/// text nearest to a point, and the character that's there.
fn picked(ui: &egui::Ui, resp: &egui::Response, text: &str, near: impl Fn(egui::Pos2) -> (usize, usize)) -> Option<Range<usize>> {
    let key = Picked::key();
    let mut sel: Option<Picked> = ui.data(|d| d.get_temp(key));
    let mine = |s: &Option<Picked>| s.as_ref().is_some_and(|s| s.id == resp.id);
    // a letter's side, the word, or the paragraph that's there
    let grown = |p: egui::Pos2, taps: u32| {
        let (side, on) = near(p);
        if taps == 1 { side..side } else { around(text, on, taps) }
    };
    let (pressed, down, at, time, shift) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down(), i.pointer.interact_pos(), i.time, i.modifiers.shift));
    let before = sel.as_ref().map(|s| (s.id, s.range()));
    if let Some(p) = at {
        if pressed && resp.contains_pointer() {
            if let Some(s) = sel.as_mut().filter(|s| shift && s.id == resp.id) {
                let n = near(p).0;
                s.to = n..n;
            } else {
                let last = sel.as_ref().filter(|s| s.id == resp.id).map(|s| s.press);
                let taps = last.filter(|(t, q, _)| time - t < 0.5 && q.distance(p) < 5.0).map_or(1, |l| l.2 % 3 + 1);
                let r = grown(p, taps);
                sel = Some(Picked { id: resp.id, from: r.clone(), to: r, press: (time, p, taps) });
            }
        } else if pressed && mine(&sel) {
            // somewhere else: it's over (but a menu on top of it is no reason for that)
            if ui.ctx().layer_id_at(p).is_none_or(|l| l == ui.layer_id()) {
                sel = None;
            }
        } else if down && mine(&sel) && resp.dragged_by(egui::PointerButton::Primary) {
            let s = sel.as_mut()?;
            s.to = grown(p, s.press.2);
            // further than what's in view: it follows
            let clip = ui.clip_rect();
            let over = (clip.top() + 8.0 - p.y).max(0.0) - (p.y - clip.bottom() + 8.0).max(0.0);
            if over != 0.0 {
                ui.scroll_with_delta(vec2(0.0, (over * 0.5).clamp(-40.0, 40.0)));
                ui.ctx().request_repaint();
            }
        }
    }
    // (while something is being written the keys are for that)
    if mine(&sel) && !ui.ctx().text_edit_focused() {
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::A)) {
            if let Some(s) = sel.as_mut() {
                (s.from, s.to) = (0..0, text.chars().count()..text.chars().count());
            }
        }
        let r = sel.as_ref().map(Picked::range).filter(|r| !r.is_empty());
        if let Some(r) = r {
            let copy = ui.input_mut(|i| {
                let n = i.events.len();
                i.events.retain(|e| !matches!(e, egui::Event::Copy));
                i.events.len() < n
            });
            if copy {
                ui.ctx().copy_text(text.chars().skip(r.start).take(r.len()).collect());
            }
        }
    }
    if before != sel.as_ref().map(|s| (s.id, s.range())) {
        ui.ctx().request_repaint();
    }
    let out = sel.as_ref().filter(|s| s.id == resp.id).map(Picked::range);
    ui.data_mut(|d| match sel {
        Some(s) => {
            d.insert_temp(key, s);
        }
        None => d.remove::<Picked>(key),
    });
    out
}

// ------------------------------------------------------------------ text boxes

/// Backspace and Delete next to an emoji made of several characters (❤️, 👍🏽, 👨‍👩‍👧) remove all of it:
/// egui removes one character, and what's left of it is another emoji or can't be seen. Returns
/// whether something was removed.
fn delete_sign(ui: &egui::Ui, id: egui::Id, text: &mut String) -> bool {
    let Some(mut st) = egui::TextEdit::load_state(ui.ctx(), id) else { return false };
    let Some(at) = st.cursor.char_range().and_then(|r| r.single()).map(|c| c.index.0) else { return false };
    let byte = text.char_indices().nth(at).map_or(text.len(), |c| c.0);
    let mut gone: Option<Range<usize>> = None;
    ui.input_mut(|i| {
        i.events.retain(|e| {
            let egui::Event::Key { key, pressed: true, modifiers, .. } = e else { return true };
            if gone.is_some() || !modifiers.is_none() {
                return true;
            }
            let sign = match key {
                // (a letter's vowel points go one by one)
                egui::Key::Backspace => text[..byte].graphemes(true).next_back().filter(|g| !g.starts_with(char::is_alphabetic)).map(|g| byte - g.len()..byte),
                egui::Key::Delete => text[byte..].graphemes(true).next().map(|g| byte..byte + g.len()),
                _ => None,
            };
            gone = sign.filter(|r| text[r.clone()].chars().nth(1).is_some());
            gone.is_none()
        });
    });
    let Some(r) = gone else { return false };
    let at = CCursor::new(text[..r.start].chars().count());
    text.replace_range(r, "");
    st.cursor.set_char_range(Some(CCursorRange::one(at)));
    st.store(ui.ctx(), id);
    true
}

/// A cursor that got inside a sign goes to its end, or to its start if that's where it came from.
fn outside(text: &str, c: CCursor, was: Option<usize>) -> CCursor {
    let mut n = 0;
    for g in text.graphemes(true) {
        let to = n + g.chars().count();
        if c.index.0 <= n {
            break;
        }
        if c.index.0 < to {
            let back = was.is_some_and(|w| c.index.0 < w);
            return CCursor { index: CharIndex(if back { n } else { to }), ..c };
        }
        n = to;
    }
    c
}

enum Move {
    Side(bool),
    Rows(i32),
}

/// The presses on a text box.
#[derive(Clone)]
struct Presses {
    /// where the box is
    rect: Rect,
    /// when and where the button went down, and when it came up again
    down: (f64, egui::Pos2),
    up: f64,
    /// how often in a row (0: not on this box, or with Shift), and the word or the paragraph that was
    /// there
    taps: u32,
    took: Option<Range<usize>>,
}

impl Presses {
    /// What's known of this box.
    fn of<R>(ui: &egui::Ui, id: egui::Id, f: impl FnOnce(&mut Presses) -> R) -> R {
        let none = || Presses { rect: Rect::NOTHING, down: (f64::NEG_INFINITY, egui::Pos2::ZERO), up: f64::NEG_INFINITY, taps: 0, took: None };
        ui.data_mut(|d| f(d.get_temp_mut_or_insert_with(id.with("presses"), none)))
    }

    /// How often in a row it was pressed, for as long as the button is down. (egui counts them as
    /// well, but only says so when it's up again.)
    fn count(ui: &egui::Ui, id: egui::Id) -> u32 {
        let (pressed, released, held, at, time, shift) = ui.input(|i| {
            let p = &i.pointer;
            (p.primary_pressed(), p.primary_released(), p.primary_down(), p.interact_pos(), i.time, i.modifiers.shift)
        });
        if !pressed && !released && !held {
            return 0;
        }
        let at = at.map(|p| ui.ctx().layer_transform_from_global(ui.layer_id()).map_or(p, |t| t * p)).unwrap_or_default();
        Presses::of(ui, id, |p| {
            if pressed {
                let again = (time - p.down.0 < 0.5 || time - p.up < 0.3) && p.down.1.distance(at) < 6.0;
                p.taps = if shift || !p.rect.contains(at) { 0 } else if again { (p.taps + 1).min(3) } else { 1 };
                p.down = (time, at);
                p.took = None;
            }
            if released {
                p.up = time;
            }
            p.taps
        })
    }

    /// From the word (or the paragraph) that was pressed to the one that's under the pointer now.
    fn taken(ui: &egui::Ui, id: egui::Id, here: Range<usize>) -> CCursorRange {
        let first = Presses::of(ui, id, |p| p.took.get_or_insert_with(|| here.clone()).clone());
        let (primary, secondary) = if here.start < first.start {
            (CCursor { index: CharIndex(here.start), prefer_next_row: true }, CCursor::new(first.end))
        } else {
            (CCursor::new(here.end.max(first.end)), CCursor { index: CharIndex(first.start), prefer_next_row: true })
        };
        CCursorRange { primary, secondary, h_pos: None }
    }
}

/// A text box that handles Hebrew / mixed text: shows it in the right order, puts the cursor
/// where you click, moves it the way the arrow keys point, and marks what's selected.
pub fn text_edit(ui: &mut egui::Ui, text: &mut String, font: FontId, multiline: bool, salt: &str, cfg: impl FnOnce(egui::TextEdit) -> egui::TextEdit) -> egui::Response {
    let own_id = ui.make_persistent_id(("bidi_edit", salt));
    // (`cfg` can give it another one)
    let id = ui.data(|d| d.get_temp::<egui::Id>(own_id)).unwrap_or(own_id);
    let focused = ui.memory(|m| m.has_focus(id));
    let deleted = focused && delete_sign(ui, id, text);
    let taps = Presses::count(ui, id);
    // then the arrows, the mouse, the cursor and what's selected are done here: egui takes every
    // row to go from left to right (and where a word begins or ends, a double click takes the one
    // beside it too, in any text)
    let own = has_rtl(text) || taps > 1;
    let before = egui::TextEdit::load_state(ui.ctx(), id);
    let was = before.as_ref().and_then(|s| s.cursor.char_range());
    let mut moves: Vec<(Move, bool)> = vec![];
    // (whoever asks for the keys after this gets them all)
    let events = (own && focused).then(|| ui.input(|i| i.events.clone()));
    if events.is_some() {
        // Ctrl+arrow goes by words, in the direction the line is read in
        let line = text.chars().take(was.map_or(0, |r| r.primary.index.0)).filter(|c| *c == '\n').count();
        let back = directions(text).get(line).copied().unwrap_or(false);
        ui.input_mut(|i| {
            i.events.retain_mut(|e| {
                use egui::Key::*;
                let egui::Event::Key { key, pressed, modifiers, .. } = e else { return true };
                let words = modifiers.ctrl || modifiers.alt || modifiers.command;
                let m = match key {
                    ArrowLeft | ArrowRight if words => {
                        if back {
                            *key = if *key == ArrowLeft { ArrowRight } else { ArrowLeft };
                        }
                        return true;
                    }
                    ArrowLeft | ArrowRight => Move::Side(*key == ArrowRight),
                    ArrowUp if multiline && !words => Move::Rows(-1),
                    ArrowDown if multiline && !words => Move::Rows(1),
                    _ => return true,
                };
                if *pressed {
                    moves.push((m, modifiers.shift));
                }
                false
            });
        });
    }
    let style = ui.style().clone();
    if own {
        let v = ui.visuals_mut();
        v.text_cursor.stroke.color = Color32::TRANSPARENT;
        v.text_cursor.blink = false;
        v.selection.bg_fill = Color32::TRANSPARENT;
    }
    let layer = ui.layer_id();
    let first = ui.ctx().graphics_mut(|g| g.entry(layer).next_idx().0);
    let mut lines = vec![];
    let out = {
        let mut lay = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, w: f32| {
            let color = ui.visuals().text_color();
            lay_box(ui, buf.as_str(), &font, color, w, multiline, &mut lines)
        };
        let te = if multiline { egui::TextEdit::multiline(text) } else { egui::TextEdit::singleline(text) };
        cfg(te.id(own_id).font(font.clone()).layouter(&mut lay)).show(ui)
    };
    ui.set_style(style);
    if let Some(e) = events {
        ui.input_mut(|i| i.events = e);
    }
    let mut resp = out.response.response;
    Presses::of(ui, id, |p| p.rect = resp.interact_rect);
    if deleted {
        resp.mark_changed();
    }
    if resp.id != id {
        ui.data_mut(|d| d.insert_temp(own_id, resp.id));
        return resp;
    }
    let g = out.galley;
    if own && lines.is_empty() {
        lines = lines_of(&g);
    }
    let shown = out.state.cursor.char_range();
    let mut st = out.state;
    let mut range = shown;
    let mut touched = false;
    if own {
        // the same as egui does with the mouse, with the right idea of where the letters are
        if let Some(p) = resp.interact_pointer_pos().filter(|_| !resp.changed()) {
            let mut b = before.unwrap_or_default();
            if b.cursor.pointer_interaction(ui, &resp, cursor_at(&g, &lines, p - out.galley_pos), &g, ui.ctx().is_being_dragged(id)) {
                st.cursor = b.cursor;
                range = if taps > 1 {
                    Some(Presses::taken(ui, id, around(text, char_at(&g, &lines, p - out.galley_pos), taps)))
                } else {
                    st.cursor.char_range()
                };
                touched = true;
            }
        }
        // the cursor is with the letter that was just typed; where a key took it, with the next
        // one; and otherwise it stays with the one it was with (egui forgets which that is)
        if let Some(c) = range.as_mut().map(|r| &mut r.primary).filter(|_| !touched) {
            let same = was.map(|w| w.primary).filter(|w| w.index == c.index && !resp.changed());
            let to = same.unwrap_or(CCursor { prefer_next_row: !resp.changed(), ..*c });
            if same.is_some() || g.layout_from_cursor(to).row == g.layout_from_cursor(*c).row {
                *c = to;
            }
        }
    }
    if let Some(r) = range.as_mut() {
        r.primary = outside(text, r.primary, was.map(|w| w.primary.index.0));
        r.secondary = outside(text, r.secondary, was.map(|w| w.primary.index.0));
    }
    let total = text.chars().count();
    for (m, shift) in moves {
        let Some(r) = range else { break };
        let (to, h_pos) = match m {
            Move::Side(right) if !shift && !r.is_empty() => {
                // to that side of what's selected
                let (p, s) = (caret(&g, &lines, r.primary), caret(&g, &lines, r.secondary));
                let ahead = if p.0 != s.0 { (p.0 > s.0) == right } else { (p.1 > s.1) == right };
                (if ahead { r.primary } else { r.secondary }, None)
            }
            Move::Side(right) => (sideways(&g, &lines, r.primary, right, total), None),
            Move::Rows(by) => {
                let (row, x, _) = caret(&g, &lines, r.primary);
                let x = r.h_pos.unwrap_or(x);
                let to = row as i32 + by;
                let c = if to < 0 {
                    CCursor::new(0)
                } else if to as usize >= g.rows.len() {
                    CCursor::new(total)
                } else {
                    nearest(&g, &lines, to as usize, x)
                };
                (c, Some(x))
            }
        };
        range = Some(CCursorRange { primary: to, secondary: if shift { r.secondary } else { to }, h_pos });
    }
    // (cursors on either side of a row's break count as the same, but aren't on screen)
    let full = |r: Option<CCursorRange>| r.map(|r| (r.primary.index, r.primary.prefer_next_row, r.secondary.index, r.h_pos.map(f32::to_bits)));
    let moved = full(range) != full(was);
    if moved {
        ui.ctx().request_repaint();
    }
    if touched || full(range) != full(shown) {
        st.cursor.set_char_range(range);
        st.store(ui.ctx(), id);
    }
    let Some(r) = range.filter(|_| own && !lines.is_empty() && ui.memory(|m| m.has_focus(id))) else { return resp };

    // what's selected goes behind the letters
    let shift = out.galley_pos.to_vec2();
    if !r.is_empty() {
        let [a, b] = r.sorted_cursors();
        let fill = ui.visuals().selection.bg_fill;
        let mut marks: Vec<egui::Shape> = marked(&g, &lines, a.index.0..b.index.0).into_iter().map(|m| egui::Shape::rect_filled(m.translate(shift), 0.0, fill)).collect();
        ui.ctx().graphics_mut(|all| {
            let list = all.entry(layer);
            let mine = |s: &egui::epaint::ClippedShape| matches!(&s.shape, egui::Shape::Text(t) if Arc::ptr_eq(&t.galley, &g));
            let at = list.all_entries().skip(first).position(mine);
            if let Some(i) = at {
                list.mutate_shape(egui::layers::ShapeIdx(first + i), |s| {
                    marks.push(std::mem::replace(&mut s.shape, egui::Shape::Noop));
                    s.shape = egui::Shape::Vec(marks);
                });
            }
        });
    }

    let (row, x, back) = caret(&g, &lines, r.primary);
    let (top, height) = g.rows.get(row).map_or((0.0, font.size), |r| (r.pos.y, r.size.y));
    let place = Rect::from_min_size(pos2(x, top), vec2(0.0, height)).translate(shift);
    if moved && !touched {
        ui.scroll_to_rect(place, None);
    }
    // blinking starts over when it moves, or something's typed
    let now = ui.input(|i| i.time);
    let key = (r.primary.index.0, r.primary.prefer_next_row, total);
    let since = ui.data_mut(|d| {
        let last = d.get_temp_mut_or_insert_with(id.with("caret"), || (key, now));
        if last.0 != key || resp.is_pointer_button_down_on() {
            *last = (key, now);
        }
        last.1
    });
    if ui.input(|i| i.focused) {
        let look = ui.visuals().text_cursor.clone();
        let (on, all) = (look.on_duration as f64, (look.on_duration + look.off_duration) as f64);
        let t = if look.blink { (now - since) % all } else { 0.0 };
        if t < on {
            // It's on the side of its place where there's no letter yet: on the last one that was
            // typed, it'd hide a letter as narrow as י.
            let ppp = ui.pixels_per_point();
            let w = (look.stroke.width * ppp).round().max(1.0) / ppp;
            let clip = out.text_clip_rect.expand2(vec2(w, 1.5));
            let left = (place.left() * ppp).round() / ppp - if back { w } else { 0.0 };
            let left = left.clamp(clip.left(), (clip.right() - w).max(clip.left()));
            ui.painter_at(clip).rect_filled(Rect::from_min_max(pos2(left, place.top() - 1.5), pos2(left + w, place.bottom() + 1.5)), 0.0, look.stroke.color);
        }
        if look.blink {
            ui.ctx().request_repaint_after_secs((if t < on { on - t } else { all - t }) as f32);
        }
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Key, Modifiers, PointerButton, Pos2};

    fn context() -> Context {
        let ctx = Context::default();
        crate::theme::setup_fonts(&ctx);
        ctx
    }

    fn runs(line: &str, rtl: bool) -> Vec<&str> {
        Order::new(line, rtl).runs(0..line.len()).into_iter().map(|(r, _)| &line[r]).collect()
    }

    #[test]
    fn mixed_runs_stay_separate_and_visual() {
        // RTL paragraph: visual left-to-right is "12:30", " בשעה ", "Dan", " פגישה עם" (each RTL
        // run logical; the shaper reverses it)
        let r = runs("פגישה עם Dan בשעה 12:30", true);
        assert_eq!(r, vec!["12:30", " בשעה ", "Dan", "פגישה עם "]);
        // LTR paragraph with a Hebrew word inside
        let r = runs("Lunch at בית קפה today", false);
        assert_eq!(r, vec!["Lunch at ", "בית קפה", " today"]);
        assert_eq!(runs("plain", false), vec!["plain"]);
        // a Hebrew paragraph without Hebrew letters: the full stop is at its left
        assert_eq!(runs("ok (12).", true), vec![".", "ok (12)"]);
        // a row of it that ends in the middle of English words
        let text = "אמר hello, world, bye";
        let to = text.find(" world").unwrap();
        let r: Vec<&str> = Order::new(text, true).runs(0..to).into_iter().map(|(r, _)| &text[r]).collect();
        assert_eq!(r, vec!["hello,", "אמר "]);
    }

    /// What's seen of a line, from left to right (without the marks, which have no place of
    /// their own).
    fn seen(g: &Galley) -> String {
        let mut all: Vec<(f32, char)> = g.rows[0].row.glyphs.iter().filter(|g| g.advance_width > 0.0).map(|g| (g.pos.x, g.chr)).collect();
        all.sort_by(|a, b| a.0.total_cmp(&b.0));
        alike(&all.into_iter().map(|a| a.1).collect::<String>())
    }

    /// (egui says which character a glyph is for, not which way a bracket faces; and of a flag
    /// it names the first letter twice)
    fn alike(s: &str) -> String {
        s.chars().map(|c| if matches!(c, '(' | ')') { '|' } else if matches!(c, '\u{1f1e6}'..='\u{1f1ff}') { '#' } else { c }).collect()
    }

    /// (each as it's seen from left to right)
    const LINES: [(&str, &str); 11] = [
        ("שורה בעברית", "תירבעב הרוש"),
        ("מבצע 🎉 היום", "םויה 🎉 עצבמ"),
        ("בוצע ✓ (50%) → הבא", "אבה → (50%) ✓ עצוב"),
        ("צ׳ק של ג׳ון", "ןו׳ג לש ק׳צ"),
        ("ארה״ב וצה\"ל", "ל\"הצו ב״הרא"),
        ("Hi שלום 🎉 עולם!", "Hi םלוע 🎉 םולש!"),
        ("مرحبا دنيا", "ايند ابحرم"),
        ("מחיר 50 ₪ בלבד", "דבלב ₪ 50 ריחמ"),
        ("דגל 🇮🇱 שלנו", "ונלש 🇮🇱 לגד"),
        // (the hand's color isn't a sign of its own)
        ("שלום Dan 👍🏽!", "!👍 Dan םולש"),
        ("סיימתי 👍🏽 סוף סוף", "ףוס ףוס 👍 יתמייס"),
    ];

    /// Those that come out wrong in one of these fonts.
    fn misplaced(ctx: &Context, fonts: &[FontId]) -> Vec<String> {
        let mut wrong = vec![];
        let mut out = ctx.run_ui(Default::default(), |ui| {
            for f in fonts {
                for (text, right) in LINES {
                    let got = seen(&galley(ui.painter(), text, f.clone(), Color32::WHITE, 2000.0, 1));
                    if got != alike(right) {
                        wrong.push(format!("{:?} {text}: {got}", f.family));
                    }
                }
            }
        });
        out.textures_delta.clear();
        wrong
    }

    /// Signs and emoji in a Hebrew line are where they're read, whatever font they come from.
    #[test]
    fn signs_in_hebrew_lines() {
        let wrong = misplaced(&context(), &[crate::theme::font(14.0), crate::theme::bold(14.0), crate::theme::font(22.0)]);
        assert!(wrong.is_empty(), "{} wrong\n{}", wrong.len(), wrong.join("\n"));
    }

    /// A word that's longer than a row goes on in the next one, as in English.
    #[test]
    fn long_words_break() {
        let ctx = context();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let link = format!("ראו https://example.com/{}", "a1/".repeat(60));
            let g = galley(ui.painter(), &link, crate::theme::font(14.0), Color32::WHITE, 200.0, 50);
            assert!(g.rows.len() > 4 && g.rect.width() <= 201.0, "{} rows, {}", g.rows.len(), g.rect.width());
            assert_eq!(g.rows.iter().flat_map(|r| &r.glyphs).filter(|g| g.chr == '1').count(), 60, "all of it is there");
            // one row: it's cut short
            let g = galley(ui.painter(), &link, crate::theme::font(14.0), Color32::WHITE, 200.0, 1);
            assert!(g.rows.len() == 1 && g.rect.width() <= 201.0 && g.job.text.contains('…'));
        });
        out.textures_delta.clear();
    }

    /// A text box 300 wide, and what's done in it.
    struct Typing {
        ctx: Context,
        text: String,
        multiline: bool,
        time: f64,
        rect: Rect,
        id: egui::Id,
        caret: Option<Rect>,
        marks: Vec<Rect>,
        wake: f64,
    }

    impl Typing {
        fn new(text: &str, multiline: bool) -> Typing {
            let mut t = Typing { ctx: context(), text: text.into(), multiline, time: 0.0, rect: Rect::NOTHING, id: egui::Id::unique("somewhere else"), caret: None, marks: vec![], wake: 0.0 };
            t.frame(vec![]);
            t.ctx.memory_mut(|m| m.request_focus(t.id));
            t.frame(vec![]);
            t
        }

        fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.02;
            let input = egui::RawInput { time: Some(self.time), events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 400.0))), ..Default::default() };
            let (text, id, multiline) = (&mut self.text, self.id, self.multiline);
            let mut rect = Rect::NOTHING;
            let mut looks = None;
            let mut keys = (0, 0);
            let mut out = self.ctx.run_ui(input, |ui| {
                let arrows = |ui: &egui::Ui| ui.input(|i| i.events.iter().filter(|e| matches!(e, Event::Key { key: Key::ArrowLeft | Key::ArrowRight, .. })).count());
                keys.0 = arrows(ui);
                rect = text_edit(ui, text, crate::theme::font(15.0), multiline, "box", |t| t.id(id).frame(egui::Frame::NONE).margin(egui::Margin::ZERO).desired_width(300.0)).rect;
                keys.1 = arrows(ui);
                looks = Some((ui.visuals().text_cursor.stroke.color, ui.visuals().selection.bg_fill));
            });
            out.textures_delta.clear();
            assert_eq!(keys.0, keys.1, "whoever comes after the box sees the same keys");
            self.rect = rect;
            let (line, fill) = looks.unwrap();
            fn flat(s: &egui::Shape, all: &mut Vec<(Rect, Color32)>) {
                match s {
                    egui::Shape::Vec(v) => v.iter().for_each(|s| flat(s, all)),
                    egui::Shape::Rect(r) => all.push((r.rect, r.fill)),
                    _ => {}
                }
            }
            let mut all = vec![];
            out.shapes.iter().for_each(|s| flat(&s.shape, &mut all));
            self.caret = all.iter().find(|r| r.1 == line && r.0.width() < 4.0).map(|r| r.0);
            self.marks = all.iter().filter(|r| r.1 == fill).map(|r| r.0).collect();
            self.wake = out.viewport_output.values().map(|v| v.repaint_delay.as_secs_f64()).fold(f64::INFINITY, f64::min);
        }

        fn keys(&mut self, key: Key, modifiers: Modifiers, times: usize) {
            for _ in 0..times {
                self.frame(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
            }
        }

        fn write(&mut self, s: &str) {
            for c in s.chars() {
                self.frame(vec![Event::Text(c.to_string())]);
            }
        }

        fn mouse(&mut self, at: Pos2, pressed: bool, modifiers: Modifiers) {
            self.frame(vec![Event::PointerMoved(at), Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers }]);
        }

        fn click(&mut self, at: Pos2) {
            self.time += 5.0;
            self.mouse(at, true, Modifiers::NONE);
            self.mouse(at, false, Modifiers::NONE);
        }

        fn range(&self) -> CCursorRange {
            egui::TextEdit::load_state(&self.ctx, self.id).unwrap().cursor.char_range().unwrap()
        }

        fn at(&self) -> usize {
            self.range().primary.index.0
        }

        fn selected(&self) -> String {
            self.range().slice_str(&self.text).to_string()
        }

        /// Where the text is now.
        fn laid(&self) -> (Arc<Galley>, Vec<Line>) {
            // (somewhere else: a box that isn't shown for a frame loses the focus)
            let mut got = None;
            let mut out = context().run_ui(Default::default(), |ui| {
                let mut lines = vec![];
                let g = lay_box(ui, &self.text, &crate::theme::font(15.0), Color32::WHITE, 300.0, self.multiline, &mut lines);
                if lines.is_empty() {
                    lines = lines_of(&g);
                }
                got = Some((g, lines));
            });
            out.textures_delta.clear();
            got.unwrap()
        }

        /// The left and right edge on screen of the first `what` in the text.
        fn edges(&self, what: &str) -> (f32, f32) {
            let from = self.text[..self.text.find(what).unwrap()].chars().count();
            let (g, lines) = self.laid();
            let all = marked(&g, &lines, from..from + what.chars().count());
            assert_eq!(all.len(), 1, "{what}");
            (all[0].left() + self.rect.left(), all[0].right() + self.rect.left())
        }

        /// Whether the caret is right beside this place, on its right or on its left.
        fn beside(&self, x: f32, right: bool) -> bool {
            let c = self.caret.expect("a caret");
            (if right { c.left() } else { c.right() } - x).abs() < 1.1
        }
    }

    #[test]
    fn the_cursor_is_beside_what_was_typed() {
        let mut t = Typing::new("", false);
        t.write("לוי");
        assert_eq!(t.text, "לוי");
        // at the right side of the box, and the caret at the left of the last letter, not on it
        assert!((t.edges("לוי").1 - t.rect.right()).abs() < 1.0);
        assert!(t.beside(t.edges("י").0, false), "{:?}", t.caret);
        t.write(" Dan");
        assert!(t.beside(t.edges("n").1, true), "after an English word it's at its right");
        t.write(" ");
        assert!(t.beside(t.edges("Dan ").0, false), "and after a space the Hebrew goes on at its left");
        t.write("כן");
        assert!(t.beside(t.edges("ן").0, false));
        assert_eq!(t.text, "לוי Dan כן");
        // the same in an English line
        let mut t = Typing::new("", false);
        t.write("Hi דן");
        assert!((t.edges("Hi").0 - t.rect.left()).abs() < 1.0);
        assert!(t.beside(t.edges("ן").0, false));
        t.write("!");
        assert!(t.beside(t.edges("!").1, true));
    }

    #[test]
    fn arrows_go_where_they_point() {
        for text in ["אב cd הו", "ab גד ef", "שלום (Dan) 12:30, טוב? 🎉 כן", "א👍🏽ב ❤️ c", "אב"] {
            let mut t = Typing::new(text, false);
            t.keys(Key::Home, Modifiers::NONE, 1);
            let start = t.caret.unwrap().center().x;
            let away = if starts_rtl(text) { (Key::ArrowLeft, Key::ArrowRight) } else { (Key::ArrowRight, Key::ArrowLeft) };
            let signs = text.graphemes(true).count();
            // over one letter at a time, to the other side …
            let mut seen = vec![start];
            for _ in 0..signs {
                t.keys(away.0, Modifiers::NONE, 1);
                seen.push(t.caret.unwrap().center().x);
            }
            let one_way = |v: &[f32]| v.windows(2).all(|w| if away.0 == Key::ArrowRight { w[1] > w[0] + 0.9 } else { w[1] < w[0] - 0.9 });
            assert!(one_way(&seen), "{text}: {seen:?}");
            let (l, r) = if away.0 == Key::ArrowRight { (start, seen[signs]) } else { (seen[signs], start) };
            let wide = t.edges(text);
            assert!((l - wide.0).abs() < 2.5 && (r - wide.1).abs() < 2.5, "{text}: from side to side, {l} {r} {wide:?}");
            // … and back
            let mut back = vec![seen[signs]];
            for _ in 0..signs {
                t.keys(away.1, Modifiers::NONE, 1);
                back.push(t.caret.unwrap().center().x);
            }
            back.reverse();
            assert!(one_way(&back), "{text}: {back:?}");
            // never into an emoji
            let edges: Vec<usize> = text.graphemes(true).scan(0, |n, g| { *n += g.chars().count(); Some(*n) }).collect();
            assert!(t.at() == 0 || edges.contains(&t.at()), "{text}: {}", t.at());
        }
    }

    #[test]
    fn an_english_word_in_a_hebrew_line_can_be_changed() {
        let mut t = Typing::new("שלום Dan עולם", true);
        // the keyboard: from the end of the line over עולם, and over Dan
        t.keys(Key::End, Modifiers::NONE, 1);
        t.keys(Key::ArrowRight, Modifiers::NONE, 5 + 3);
        assert!(t.beside(t.edges("n").1, true) && t.at() == 8, "{}", t.at());
        t.write("ny");
        assert_eq!(t.text, "שלום Danny עולם");
        assert!(t.beside(t.edges("Danny").1, true), "it's still at the right of the word");
        // the mouse: a click at each side of the word
        let y = t.rect.center().y;
        t.click(pos2(t.edges("y").1 - 1.0, y));
        assert_eq!(t.at(), 10);
        t.write("s");
        assert_eq!(t.text, "שלום Dannys עולם");
        t.click(pos2(t.edges("D").0 + 1.0, y));
        assert_eq!(t.at(), 5);
        t.write(">");
        assert_eq!(t.text, "שלום >Dannys עולם");
        // beside the text: its start and its end
        t.click(pos2(t.rect.left() + 2.0, y));
        assert_eq!(t.at(), t.text.chars().count());
        // on each letter's sides
        let (g, lines) = t.laid();
        for s in &lines[0].signs {
            let (l, r) = (nearest(&g, &lines, 0, s.left + 0.1), nearest(&g, &lines, 0, s.right - 0.1));
            let want = if s.rtl { (s.to, s.from) } else { (s.from, s.to) };
            assert_eq!((l.index.0, r.index.0), want);
            // and there it's shown
            assert!((caret(&g, &lines, l).1 - s.left).abs() < 0.01 && (caret(&g, &lines, r).1 - s.right).abs() < 0.01);
        }
    }

    #[test]
    fn selecting() {
        let mut t = Typing::new("שלום Dan עולם", true);
        t.keys(Key::Home, Modifiers::NONE, 1);
        t.keys(Key::ArrowLeft, Modifiers::SHIFT, 4);
        assert_eq!(t.selected(), "שלום");
        assert_eq!(t.marks.len(), 1);
        let word = t.edges("שלום");
        assert!((t.marks[0].left() - word.0).abs() < 1.1 && (t.marks[0].right() - word.1).abs() < 1.1);
        // letting go of it: to the side the key points at
        t.keys(Key::ArrowLeft, Modifiers::NONE, 1);
        assert!(t.range().is_empty() && t.at() == 4 && t.marks.is_empty());
        // a double click takes a word, a triple click the line
        let y = t.rect.center().y;
        let (l, r) = t.edges("Dan");
        let mid = pos2((l + r) / 2.0, y);
        t.click(mid);
        t.time -= 5.0;
        t.click(mid);
        assert_eq!(t.selected().trim(), "Dan");
        t.time -= 5.0;
        t.click(mid);
        assert_eq!(t.selected(), t.text);
        // dragging from one side of the box to the other takes all of it
        t.time += 5.0;
        t.mouse(pos2(t.rect.right() - 1.0, y), true, Modifiers::NONE);
        for k in 1..=4 {
            t.frame(vec![Event::PointerMoved(pos2(t.rect.right() - 1.0 - k as f32 * 74.0, y))]);
        }
        t.mouse(pos2(t.rect.left() + 1.0, y), false, Modifiers::NONE);
        assert_eq!(t.selected(), t.text);
        // Ctrl+arrow goes by words, the way it points
        t.keys(Key::Home, Modifiers::NONE, 1);
        t.keys(Key::ArrowLeft, Modifiers::CTRL | Modifiers::COMMAND, 1);
        assert!(t.at() == 4 || t.at() == 5, "{}", t.at());
        // typing replaces it
        t.keys(Key::A, Modifiers::CTRL | Modifiers::COMMAND, 1);
        t.write("כ");
        assert_eq!(t.text, "כ");
    }

    /// A double click takes the word that's under the pointer, on any part of it, and that one only.
    #[test]
    fn a_double_click_takes_one_word() {
        for (text, words) in [
            ("שלום Dan עולם", &["שלום", "Dan", "עולם"][..]),
            ("hello big world", &["hello", "big", "world"]),
            ("a b ג ד", &["a", "b", "ג", "ד"]),
            ("ראו (12.5) Danny's 👍🏽", &["ראו", "12.5", "Danny's", "👍🏽"]),
            ("one,two", &["one", ",", "two"]),
        ] {
            for multiline in [false, true] {
                let mut t = Typing::new(text, multiline);
                let y = t.rect.center().y;
                for w in words {
                    let (l, r) = t.edges(w);
                    for x in [l + 0.4, (l + r) / 2.0, r - 0.4] {
                        let at = pos2(x, y);
                        t.click(at);
                        assert!(t.range().is_empty(), "one click only puts the cursor there");
                        // the same while the button is down and after it
                        t.mouse(at, true, Modifiers::NONE);
                        assert_eq!(t.selected(), *w, "{text}: {x} of {l}..{r}, pressed");
                        t.frame(vec![]);
                        assert_eq!(t.selected(), *w, "{text}: held");
                        t.mouse(at, false, Modifiers::NONE);
                        assert_eq!(t.selected(), *w, "{text}: let go of");
                        t.frame(vec![]);
                        assert_eq!(t.selected(), *w, "{text}: afterwards");
                        // the third takes the line, and so does another one
                        for _ in 0..2 {
                            t.mouse(at, true, Modifiers::NONE);
                            assert_eq!(t.selected(), text);
                            t.mouse(at, false, Modifiers::NONE);
                            assert_eq!(t.selected(), text);
                        }
                    }
                }
                // beside the text: its last word
                let far = if starts_rtl(text) { t.rect.left() + 1.0 } else { t.rect.right() - 1.0 };
                t.click(pos2(far, y));
                t.time -= 5.0;
                t.click(pos2(far, y));
                assert_eq!(t.selected(), *words.last().unwrap());
                // somewhere else: a click of its own
                t.click(pos2(t.edges(words[0]).0 + 0.4, y));
                t.time -= 5.0;
                t.click(pos2(t.edges(words[1]).0 + 0.4, y));
                assert!(t.range().is_empty());
                // much later: too
                t.click(pos2(t.edges(words[1]).0 + 0.4, y));
                assert!(t.range().is_empty());
            }
        }
        // typing goes on at the right place, and an empty box or row has no words
        let mut t = Typing::new("hello big world", false);
        let at = pos2(t.edges("big").0 + 0.4, t.rect.center().y);
        t.click(at);
        t.time -= 5.0;
        t.click(at);
        t.write("small");
        assert_eq!(t.text, "hello small world");
        for text in ["", "ab\n", "\nab", "אב\n"] {
            let mut t = Typing::new(text, true);
            let (g, _) = t.laid();
            let r = g.rows.iter().position(|r| r.glyphs.is_empty()).unwrap();
            let at = pos2(t.rect.center().x, t.rect.top() + g.rows[r].rect().center().y);
            for _ in 0..3 {
                t.click(at);
                t.time -= 5.0;
                assert!(t.range().is_empty(), "{text:?}: {:?}", t.selected());
            }
        }
    }

    /// Dragging on from a double click takes whole words, to both sides.
    #[test]
    fn dragging_on_takes_whole_words() {
        for (text, words) in [("שלום Dan עולם טוב", ["שלום", "Dan", "עולם", "טוב"]), ("hello big old world", ["hello", "big", "old", "world"])] {
            let mut t = Typing::new(text, false);
            let y = t.rect.center().y;
            let mid = |t: &Typing, w: &str| { let (l, r) = t.edges(w); pos2((l + r) / 2.0, y) };
            let (a, b, c, d) = (mid(&t, words[0]), mid(&t, words[1]), mid(&t, words[2]), mid(&t, words[3]));
            t.click(b);
            t.mouse(b, true, Modifiers::NONE);
            assert_eq!(t.selected(), words[1]);
            // (in steps: egui only drags once it has moved enough)
            let go = |t: &mut Typing, from: Pos2, to: Pos2| (1..=4).for_each(|k| t.frame(vec![Event::PointerMoved(from + (to - from) * (k as f32 / 4.0))]));
            go(&mut t, b, d);
            assert_eq!(t.selected(), words[1..].join(" "));
            assert_eq!(t.at(), text.chars().count(), "the cursor is at the side the pointer is on");
            go(&mut t, d, c);
            assert_eq!(t.selected(), words[1..3].join(" "));
            go(&mut t, c, a);
            assert_eq!(t.selected(), words[..2].join(" "));
            assert_eq!(t.at(), 0);
            t.mouse(a, false, Modifiers::NONE);
            assert_eq!(t.selected(), words[..2].join(" "));
            t.frame(vec![]);
            assert_eq!(t.selected(), words[..2].join(" "));
            // an ordinary drag still goes by letters
            t.time += 5.0;
            let from = pos2(t.edges(words[0]).0 + 0.4, y);
            let to = pos2(t.edges(words[0]).1 - 0.4, y);
            t.mouse(from, true, Modifiers::NONE);
            go(&mut t, from, to);
            t.mouse(to, false, Modifiers::NONE);
            assert_eq!(t.selected(), words[0]);
            // and Shift with a click goes from where the cursor is
            t.click(pos2(t.edges(words[1]).0 + 0.4, y));
            t.frame(vec![Event::ModifiersChanged(Modifiers::SHIFT)]);
            t.click(pos2(t.edges(words[1]).1 - 0.4, y));
            assert_eq!(t.selected(), words[1]);
        }
    }

    #[test]
    fn rows() {
        let text = "מילה ועוד מילה ".repeat(12) + "\nEnglish\n\nסוף";
        let mut t = Typing::new(&text, true);
        let (g, lines) = t.laid();
        assert!(g.rows.len() > 5 && lines.len() == g.rows.len());
        assert_eq!(g.rows.iter().map(|r| r.glyphs.iter().map(|g| g.chr).collect::<String>() + if r.ends_with_newline { "\n" } else { "" }).collect::<String>(), text);
        assert!(lines.iter().flat_map(|l| &l.signs).all(|s| s.right <= 300.5));
        // up and down keep to their place
        t.keys(Key::Home, Modifiers::CTRL | Modifiers::COMMAND, 1);
        t.keys(Key::ArrowLeft, Modifiers::NONE, 3);
        let x = t.caret.unwrap().center().x;
        for _ in 0..3 {
            let y = t.caret.unwrap().center().y;
            t.keys(Key::ArrowDown, Modifiers::NONE, 1);
            let c = t.caret.unwrap().center();
            assert!((c.x - x).abs() < 9.0 && c.y > y + 5.0, "{c:?} {x} {y}");
        }
        t.keys(Key::ArrowUp, Modifiers::NONE, 3);
        assert_eq!(t.at(), 3);
        // over the end of a row to the next one, and back
        let first: usize = g.rows[0].glyphs.len();
        t.keys(Key::ArrowLeft, Modifiers::NONE, first - 3);
        assert!(t.at() == first && (t.caret.unwrap().right() - t.rect.right()).abs() < 2.5, "{} {:?}", t.at(), t.caret);
        t.keys(Key::ArrowRight, Modifiers::NONE, 1);
        assert_eq!(t.at(), first - 1);
        // to the very end
        t.keys(Key::ArrowDown, Modifiers::NONE, g.rows.len());
        assert_eq!(t.at(), text.chars().count());
        // a selection over several rows marks all of them
        t.keys(Key::A, Modifiers::CTRL | Modifiers::COMMAND, 1);
        assert_eq!(t.marks.len(), g.rows.len(), "{:?}", t.marks);
        assert!(t.marks[1].width() > 200.0);
        // a word that's too long is cut
        let t = Typing::new(&format!("א {}", "x".repeat(200)), true);
        let (g, _) = t.laid();
        assert!(g.rows.len() > 3 && g.rect.width() <= 301.0);
    }

    #[test]
    fn emoji_are_one_sign() {
        let mut t = Typing::new("היי 👍🏽❤️", false);
        t.keys(Key::End, Modifiers::NONE, 1);
        t.keys(Key::Backspace, Modifiers::NONE, 1);
        assert_eq!(t.text, "היי 👍🏽");
        t.keys(Key::Backspace, Modifiers::NONE, 1);
        assert_eq!(t.text, "היי ");
        // in English text too
        let mut t = Typing::new("a👨‍👩‍👧b", false);
        t.keys(Key::Home, Modifiers::NONE, 1);
        t.keys(Key::ArrowRight, Modifiers::NONE, 2);
        assert_eq!(t.at(), 6);
        t.keys(Key::ArrowLeft, Modifiers::NONE, 1);
        assert_eq!(t.at(), 1);
        t.keys(Key::Delete, Modifiers::NONE, 1);
        assert_eq!(t.text, "ab");
        // vowel points go one by one
        let mut t = Typing::new("שָׁ", false);
        t.keys(Key::End, Modifiers::NONE, 1);
        t.keys(Key::Backspace, Modifiers::NONE, 1);
        assert_eq!(t.text.chars().count(), 2);
    }

    /// A text to read, 300 wide, at the top left; what's copied when Ctrl+C is pressed.
    struct Reader {
        ctx: Context,
        text: String,
        links: Vec<Range<usize>>,
        rows: usize,
        time: f64,
        link: Option<usize>,
        marks: usize,
    }

    impl Reader {
        fn new(text: &str, links: &[&str], rows: usize) -> Reader {
            let links = links.iter().map(|l| text.find(l).unwrap()..text.find(l).unwrap() + l.len()).collect();
            let mut r = Reader { ctx: context(), text: text.into(), links, rows, time: 0.0, link: None, marks: 0 };
            r.frame(vec![]);
            r
        }

        fn frame(&mut self, events: Vec<Event>) -> Option<String> {
            self.time += 0.02;
            let input = egui::RawInput { time: Some(self.time), events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 600.0))), ..Default::default() };
            let links: Vec<(Range<usize>, Color32)> = self.links.iter().map(|l| (l.clone(), Color32::BLUE)).collect();
            let (text, rows) = (self.text.clone(), self.rows);
            let (mut link, mut fill) = (None, Color32::BLACK);
            let mut out = self.ctx.run_ui(input, |ui| {
                fill = ui.visuals().selection.bg_fill;
                link = reading(&text, &links, rows).show(ui).1;
            });
            self.link = link;
            self.marks = out.shapes.iter().filter(|s| matches!(&s.shape, egui::Shape::Rect(r) if r.fill == fill)).count();
            out.textures_delta.clear();
            out.platform_output.commands.into_iter().find_map(|c| if let egui::OutputCommand::CopyText(t) = c { Some(t) } else { None })
        }

        /// The middle of the first `what`, and both its sides.
        fn at(&self, what: &str) -> (Pos2, Pos2, Pos2) {
            let mut got = None;
            let links: Vec<(Range<usize>, Color32)> = self.links.iter().map(|l| (l.clone(), Color32::BLUE)).collect();
            let mut out = context().run_ui(Default::default(), |ui| {
                let p = reading(&self.text, &links, self.rows).place(ui).unwrap();
                let from = p.text[..p.text.find(what).unwrap()].chars().count();
                let r = marked(&p.g, &p.lines, from..from + what.chars().count())[0];
                let r = r.translate(ui.max_rect().min.to_vec2());
                got = Some((r.center(), r.left_center() + vec2(0.5, 0.0), r.right_center() - vec2(0.5, 0.0)));
            });
            out.textures_delta.clear();
            got.unwrap()
        }

        fn press(&mut self, p: Pos2, pressed: bool) {
            self.frame(vec![Event::PointerMoved(p), Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
        }

        fn clicks(&mut self, p: Pos2, n: usize) {
            self.time += 5.0;
            for _ in 0..n {
                self.press(p, true);
                self.press(p, false);
            }
        }

        fn drag(&mut self, a: Pos2, b: Pos2) {
            self.time += 5.0;
            self.press(a, true);
            for k in 1..=5 {
                self.frame(vec![Event::PointerMoved(a + (b - a) * (k as f32 / 5.0))]);
            }
            self.press(b, false);
        }

        fn copied(&mut self) -> Option<String> {
            self.frame(vec![Event::Copy])
        }
    }

    fn reading<'a>(text: &'a str, links: &'a [(Range<usize>, Color32)], rows: usize) -> Reading<'a> {
        Reading { links, width: 300.0, full: true, rows, gap: 6.0, empty: Some(6.0), ..Reading::new(text, TextFormat::simple(crate::theme::font(14.0), Color32::WHITE)) }
    }

    /// A comment in Hebrew is copied as it's read, also a part of it.
    #[test]
    fn what_is_read_can_be_copied() {
        let text = "שלום Dan, מה נשמע? (הכל טוב)\n\nהנה קישור: https://example.com/a ועוד #תגית אחת, ואחרי זה עוד כמה מילים\nEnglish (שלום) line 👍🏽 כן";
        let mut r = Reader::new(text, &["https://example.com/a", "#תגית"], usize::MAX);
        assert_eq!(r.copied(), None);
        // all of it
        r.drag(r.at("שלום").2, r.at("👍🏽 כן").2 + vec2(200.0, 0.0));
        assert_eq!(r.copied().as_deref(), Some(text));
        assert!(r.marks >= 4, "{}", r.marks);
        // from the middle of one line to the middle of another
        let (from, to) = (r.at("Dan").1, r.at("קישור").1);
        r.drag(from, to);
        assert_eq!(r.copied().as_deref(), Some("Dan, מה נשמע? (הכל טוב)\n\nהנה קישור"));
        // a word: on any part of it
        for w in ["נשמע", "Dan", "קישור", "שלום", "English"] {
            let (mid, left, right) = r.at(w);
            for p in [mid, left, right] {
                r.clicks(p, 2);
                assert_eq!(r.copied().as_deref(), Some(w));
            }
        }
        // beside a line: its last word; an empty one has none
        r.clicks(pos2(r.at("הכל").1.x - 60.0, r.at("הכל").0.y), 2);
        assert_eq!(r.copied().as_deref(), Some(")"));
        // a line
        r.clicks(r.at("Dan").0, 3);
        assert_eq!(r.copied().as_deref(), Some("שלום Dan, מה נשמע? (הכל טוב)"));
        // a click lets go of it, here or somewhere else
        r.clicks(r.at("Dan").0, 1);
        assert_eq!((r.copied(), r.marks), (None, 0));
        r.clicks(r.at("Dan").0, 2);
        r.clicks(pos2(500.0, 500.0), 1);
        assert_eq!((r.copied(), r.marks), (None, 0));
        // links
        for (k, w) in ["example", "תגית"].into_iter().enumerate() {
            r.frame(vec![Event::PointerMoved(r.at(w).0)]);
            assert_eq!(r.link, Some(k));
        }
        r.frame(vec![Event::PointerMoved(r.at("ועוד").0)]);
        assert_eq!(r.link, None);
        // two rows of each paragraph: the links that are left know which ones they are
        let long = format!("{} #ראשון\nועוד #שני", "מילים ועוד מילים ".repeat(12));
        let mut r = Reader::new(&long, &["#ראשון", "#שני"], 2);
        r.frame(vec![Event::PointerMoved(r.at("#שני").0)]);
        assert_eq!(r.link, Some(1));
        r.clicks(r.at("#שני").0, 3);
        assert_eq!(r.copied().as_deref(), Some("ועוד #שני"));
    }

    /// A Hebrew name between numbers: they stay where they are.
    #[test]
    fn names_in_a_line() {
        let ctx = context();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let line = |s: &str| seen(&galley(ui.painter(), s, crate::theme::font(14.0), Color32::WHITE, 2000.0, 1)).replace(['\u{2068}', '\u{2069}'], "");
            assert_eq!(line(&format!("{}  •  12:34 left", isolate("כאן 11"))), "11 ןאכ  •  12:34 left");
            assert_eq!(line(&format!("1:02 / 4:05  •  {}", isolate("פרק 2"))), "1:02 / 4:05  •  2 קרפ");
            assert_eq!(isolate("Dan"), "Dan");
            // whether it was cut
            let title = "כותרת ארוכה מאוד של סרטון שלא נכנסת";
            let g = |w: f32| galley(ui.painter(), title, crate::theme::font(14.0), Color32::WHITE, w, 1);
            assert!(is_cut(&g(80.0), title) && !is_cut(&g(2000.0), title));
            let two = galley(ui.painter(), title, crate::theme::font(14.0), Color32::WHITE, 150.0, 5);
            assert!(two.rows.len() > 1 && !is_cut(&two, title));
        });
        out.textures_delta.clear();
    }

    /// A box that only blinks doesn't keep the app busy.
    #[test]
    fn nothing_to_do() {
        for text in ["שלום Dan", "Dan"] {
            let mut t = Typing::new(text, false);
            t.keys(Key::ArrowLeft, Modifiers::NONE, 2);
            (0..5).for_each(|_| t.frame(vec![]));
            assert!(t.wake > 0.1, "{text}: {}", t.wake);
        }
    }
}
