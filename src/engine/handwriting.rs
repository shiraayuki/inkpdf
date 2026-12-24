//! Reads handwriting: lines of text, to search in. It runs on this device.
//! The model it takes is downloaded only when it is asked for, and checked
//! against the sum it had when this version was made.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use gtk::{cairo, glib};
use rten_tensor::prelude::*;
use rten_tensor::{NdTensor, NdTensorView};

/// A stroke's points, as the document holds them.
pub type Ink = Arc<[(f64, f64)]>;

struct ModelFile {
    name: &'static str,
    url: &'static str,
    len: u64,
    sha256: &'static str,
}

/// Reads lines of (German) text: DE·HTR v2, Apache-2.0.
const MODEL: ModelFile = ModelFile {
    name: "de-htr-v2.onnx",
    url: "https://huggingface.co/naeyn/de-htr-web-v2/resolve/6241c1ff0fd42725e0dc46fcd3217469cac851bb/model-fp32.onnx",
    len: 40_259_857,
    sha256: "68b46411b8236b44d0d98865909d217ef13b41f12db769993c67eeb8d6e8c45a",
};

/// The size of the model in bytes.
pub const MODEL_SIZE: u64 = MODEL.len;

/// Whether the model is there.
pub fn is_installed() -> bool {
    std::fs::metadata(path_of(&MODEL)).is_ok_and(|m| m.len() == MODEL.len)
}

/// Deletes the model.
pub fn remove_model() -> std::io::Result<()> {
    match std::fs::remove_file(path_of(&MODEL)) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// Downloads the model, keeping `done` at the number of bytes that are
/// there, until `cancelled` is set.
pub fn download_model(done: &AtomicU64, cancelled: &AtomicBool) -> Result<()> {
    std::fs::create_dir_all(models_dir()).context("making the folder for it")?;
    fetch(&MODEL, |len| done.store(len, Ordering::Relaxed), cancelled)
}

fn models_dir() -> PathBuf {
    glib::user_data_dir().join("inkpdf").join("models")
}

fn path_of(file: &ModelFile) -> PathBuf {
    models_dir().join(file.name)
}

/// Downloads `file` with curl, which Windows and practically every Linux
/// have, and which knows the system's proxies and certificates.
fn fetch(file: &ModelFile, progress: impl Fn(u64), cancelled: &AtomicBool) -> Result<()> {
    let part = models_dir().join(format!("{}.part", file.name));
    let result = (|| {
        let mut command = Command::new("curl");
        command
            .args(["--disable", "--fail", "--location", "--proto", "=https", "--silent", "--show-error"])
            .args(["--connect-timeout", "20", "--speed-limit", "1000", "--speed-time", "30", "--max-filesize"])
            .arg(file.len.to_string())
            .arg("--output")
            .arg(&part)
            .arg(file.url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // No console window.
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
        let mut curl = command.spawn().context("curl, which downloads it, could not be started")?;
        while curl.try_wait().context("waiting for curl")?.is_none() {
            if cancelled.load(Ordering::Relaxed) {
                curl.kill().ok();
                curl.wait().ok();
                anyhow::bail!("cancelled");
            }
            progress(std::fs::metadata(&part).map_or(0, |m| m.len()));
            std::thread::sleep(Duration::from_millis(100));
        }
        let output = curl.wait_with_output().context("waiting for curl")?;
        ensure!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr).trim());
        let bytes = std::fs::read(&part).context("reading the download")?;
        let mut sum = glib::Checksum::new(glib::ChecksumType::Sha256).context("no SHA-256")?;
        sum.update(&bytes);
        ensure!(sum.string().as_deref() == Some(file.sha256), "the download isn't the file it should be");
        std::fs::rename(&part, path_of(file)).context("keeping the download")
    })();
    std::fs::remove_file(&part).ok();
    result
}

fn load(file: &ModelFile) -> Result<rten::Model> {
    rten::Model::load_file(path_of(file)).map_err(|err| anyhow::anyhow!("loading {}: {err}", file.name))
}

/// (left, top, right, bottom).
type Bounds = (f64, f64, f64, f64);

fn bounds<'a>(points: impl IntoIterator<Item = &'a (f64, f64)>) -> Bounds {
    let nothing = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    points.into_iter().fold(nothing, |(l, t, r, b), &(x, y)| (l.min(x), t.min(y), r.max(x), b.max(y)))
}

/// Draws `strokes`, black on white, on a picture of `width` × `height`
/// pixels and returns its gray values from 0 to 1. `matrix` takes their
/// points to the picture, `line` is how wide they are drawn before it.
fn picture(strokes: &[&Ink], (width, height): (usize, usize), matrix: cairo::Matrix, line: f64) -> Result<Vec<f32>> {
    let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, width as i32, height as i32)?;
    {
        let c = cairo::Context::new(&surface)?;
        c.set_source_rgb(1.0, 1.0, 1.0);
        c.paint()?;
        c.set_source_rgb(0.0, 0.0, 0.0);
        c.set_matrix(matrix);
        c.set_line_width(line);
        c.set_line_cap(cairo::LineCap::Round);
        c.set_line_join(cairo::LineJoin::Round);
        for stroke in strokes {
            for (i, &(x, y)) in stroke.iter().enumerate() {
                if i == 0 {
                    c.move_to(x, y);
                }
                c.line_to(x, y);
            }
            c.stroke()?;
        }
    }
    let stride = surface.stride() as usize;
    let data = surface.data()?;
    Ok((0..height).flat_map(|y| (0..width).map(move |x| (y, x))).map(|(y, x)| f32::from(data[y * stride + x * 4]) / 255.0).collect())
}

// --- Lines of text -----------------------------------------------------

/// A line of handwriting as it was read.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Its characters, each with where it begins and ends across the page.
    pub chars: Vec<(char, f64, f64)>,
    /// The points it consists of, to find how high a part of it is.
    ink: Vec<Ink>,
}

impl Line {
    /// The box (x, y, width, height) around the characters `first` to
    /// `last`.
    pub fn box_of(&self, first: usize, last: usize) -> (f64, f64, f64, f64) {
        let (from, to) = (self.chars[first].1, self.chars[last].2);
        let inside = |p: &&(f64, f64)| (from..=to).contains(&p.0);
        let (_, mut top, _, mut bottom) = bounds(self.ink.iter().flat_map(|s| s.iter()).filter(inside));
        if top > bottom {
            (_, top, _, bottom) = bounds(self.ink.iter().flat_map(|s| s.iter()));
        }
        (from, top, to - from, bottom - top)
    }
}

/// What the text model can write, from its `config.json`; 0 is nothing.
const ALPHABET: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZäöüÄÖÜß0123456789 .,;:!?\"'()[]{}<>-–—_/\\@#%&*+=|€§°²³→←↑↓×÷";
/// The height of the pictures the text model takes, the most they may be
/// wide, and how many pixels each step of what it says stands for.
const LINE_HEIGHT: usize = 64;
const LINE_WIDTH: usize = 1024;
const LINE_STEP: usize = 4;
/// The room left around a line in them.
const LINE_ROOM: f64 = 4.0;
/// How sure (0 to 1) the model has to be of a line on average; what it is
/// less sure of is a drawing rather than writing.
const SURE: f32 = 0.6;

/// Reads lines of text.
pub struct TextReader {
    model: rten::Model,
}

impl TextReader {
    pub fn load() -> Result<Self> {
        Ok(Self { model: load(&MODEL)? })
    }

    /// The lines of text in a page's `strokes`, from top to bottom.
    pub fn read(&self, strokes: &[Ink]) -> Result<Vec<Line>> {
        let mut lines = Vec::new();
        for line in lines_of(strokes) {
            for part in parts_of(strokes, line) {
                let ink: Vec<&Ink> = part.iter().map(|&i| &strokes[i]).collect();
                let chars = self.read_line(&ink)?;
                if !chars.is_empty() {
                    lines.push(Line { chars, ink: ink.into_iter().cloned().collect() });
                }
            }
        }
        let top = |line: &Line| line.box_of(0, line.chars.len() - 1).1;
        lines.sort_by(|a, b| top(a).total_cmp(&top(b)));
        Ok(lines)
    }

    fn read_line(&self, ink: &[&Ink]) -> Result<Vec<(char, f64, f64)>> {
        let slope = slope_of(ink);
        // Set straight, the line fills the height better.
        let straight: Vec<Ink> = ink.iter().map(|s| s.iter().map(|&(x, y)| (x, y - slope * x)).collect()).collect();
        let (left, top, right, bottom) = bounds(straight.iter().flat_map(|s| s.iter()));
        let scale = ((LINE_HEIGHT as f64 - 2.0 * LINE_ROOM) / (bottom - top).max(1.0))
            .min((LINE_WIDTH as f64 - 2.0 * LINE_ROOM) / (right - left).max(1.0));
        let width = (((right - left) * scale + 2.0 * LINE_ROOM) as usize).next_multiple_of(LINE_STEP).clamp(2 * LINE_STEP, LINE_WIDTH);
        let below = (LINE_HEIGHT as f64 - (bottom - top) * scale) / 2.0;
        let matrix = cairo::Matrix::new(scale, 0.0, 0.0, scale, LINE_ROOM - left * scale, below - top * scale);
        let pixels = picture(&straight.iter().collect::<Vec<_>>(), (width, LINE_HEIGHT), matrix, 2.5 / scale)?;
        let input = NdTensor::from_data([1, 1, LINE_HEIGHT, width], pixels);
        let output: NdTensor<f32, 3> = self.model.run_one(input.view().into(), None)?.try_into()?;

        // One guess a step; the same one again belongs to the same letter.
        let alphabet: Vec<char> = ALPHABET.chars().collect();
        let mut read: Vec<(char, usize)> = Vec::new();
        let (mut before, mut sure) = (0, 0.0);
        for step in 0..output.size(1) {
            let (best, probability) = likeliest(output.slice((0, step)));
            if best != 0 && best != before {
                read.push((*alphabet.get(best - 1).context("not a letter it knows")?, step));
                sure += probability;
            }
            before = best;
        }
        if read.is_empty() || sure / (read.len() as f32) < SURE {
            return Ok(Vec::new());
        }
        // A letter reaches halfway to the ones beside it.
        let across = |step: f64| ((step * LINE_STEP as f64 - LINE_ROOM) / scale + left).clamp(left, right);
        let middle = |i: usize| read[i].1 as f64 + 0.5;
        Ok((0..read.len())
            .map(|i| {
                let from = if i == 0 { left } else { across((middle(i - 1) + middle(i)) / 2.0) };
                let to = if i + 1 == read.len() { right } else { across((middle(i) + middle(i + 1)) / 2.0) };
                (read[i].0, from, to)
            })
            .collect())
    }
}

/// The likeliest of the choices the model weighs, and how likely it is.
fn likeliest(weights: NdTensorView<f32, 1>) -> (usize, f32) {
    let best = (0..weights.size(0)).max_by(|&a, &b| weights[[a]].total_cmp(&weights[[b]])).unwrap_or(0);
    let all: f32 = weights.iter().map(|w| (w - weights[[best]]).exp()).sum();
    (best, 1.0 / all)
}

/// Which `strokes` make up a line of text each. Strokes beside each other
/// at about the same height belong together; dots and dashes go to the line
/// they are nearest to, and what is much bigger than the writing - drawings,
/// frames - to none.
fn lines_of(strokes: &[Ink]) -> Vec<Vec<usize>> {
    let boxes: Vec<Bounds> = strokes.iter().map(|s| bounds(s.iter())).collect();
    let height = |i: usize| boxes[i].3 - boxes[i].1;
    let mut heights: Vec<f64> = (0..boxes.len()).map(height).filter(|&h| h > 2.0 && h.is_finite()).collect();
    if heights.is_empty() {
        return Vec::new();
    }
    heights.sort_by(f64::total_cmp);
    // The height half of all ink is in: with the plain median, a page of
    // letters written in many small strokes would seem to be of those.
    let half = heights.iter().sum::<f64>() / 2.0;
    let mut so_far = 0.0;
    let usual = heights.iter().copied().find(|h| {
        so_far += h;
        so_far >= half
    });
    let usual = usual.unwrap_or(heights[heights.len() - 1]);
    let is_letter = |&i: &usize| (0.4 * usual..4.0 * usual).contains(&height(i)) && boxes[i].2 - boxes[i].0 < 40.0 * usual;
    let mut letters: Vec<usize> = (0..boxes.len()).filter(is_letter).collect();
    letters.sort_by(|&a, &b| boxes[a].0.total_cmp(&boxes[b].0));

    // Each stroke points to one of its line, the first of all to itself.
    let mut line_of: Vec<usize> = (0..boxes.len()).collect();
    fn first_of(line_of: &mut [usize], mut i: usize) -> usize {
        while line_of[i] != i {
            line_of[i] = line_of[line_of[i]];
            i = line_of[i];
        }
        i
    }
    let widest = letters.iter().map(|&i| boxes[i].2 - boxes[i].0).fold(0.0, f64::max);
    for (n, &a) in letters.iter().enumerate() {
        for &b in &letters[n + 1..] {
            let ((_, a_top, a_right, a_bottom), (b_left, b_top, _, b_bottom)) = (boxes[a], boxes[b]);
            if b_left > boxes[a].0 + widest + 2.5 * usual {
                break;
            }
            let shared = a_bottom.min(b_bottom) - a_top.max(b_top);
            let apart = ((a_top + a_bottom) - (b_top + b_bottom)).abs() / 2.0;
            if b_left - a_right < 2.5 * usual && shared > 0.4 * height(a).min(height(b)) && apart < 0.6 * height(a).max(height(b)) {
                let (a, b) = (first_of(&mut line_of, a), first_of(&mut line_of, b));
                line_of[b] = a;
            }
        }
    }
    for i in 0..boxes.len() {
        if is_letter(&i) || height(i) >= 0.4 * usual || !height(i).is_finite() {
            continue;
        }
        let (left, top, right, bottom) = boxes[i];
        let away = |&other: &usize| {
            let (l, t, r, b) = boxes[other];
            (l - right).max(left - r).max(0.0) + (t - bottom).max(top - b).max(0.0)
        };
        let nearest = letters.iter().map(|other| (away(other), *other)).min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((away, other)) = nearest
            && away < 1.5 * usual
            && right - left < 4.0 * usual
        {
            line_of[i] = first_of(&mut line_of, other);
        }
    }
    let mut lines: Vec<Vec<usize>> = vec![Vec::new(); boxes.len()];
    for i in 0..boxes.len() {
        let first = first_of(&mut line_of, i);
        if is_letter(&first) {
            lines[first].push(i);
        }
    }
    lines.retain(|line| !line.is_empty());
    joined(lines, strokes, usual)
}

/// `lines` with those put together that are parts of one: beside or within
/// each other at the same height.
fn joined(mut lines: Vec<Vec<usize>>, strokes: &[Ink], usual: f64) -> Vec<Vec<usize>> {
    let box_of = |line: &[usize]| bounds(line.iter().flat_map(|&i| strokes[i].iter()));
    let mut boxes: Vec<Bounds> = lines.iter().map(|line| box_of(line)).collect();
    let belong = |a: Bounds, b: Bounds| {
        let gap = (a.0 - b.2).max(b.0 - a.2);
        let (low, high) = ((a.3 - a.1).min(b.3 - b.1), (a.3 - a.1).max(b.3 - b.1));
        let shared = a.3.min(b.3) - a.1.max(b.1);
        let together = a.3.max(b.3) - a.1.min(b.1);
        gap < 2.5 * usual && shared > 0.6 * low && together < 1.35 * high.max(usual)
    };
    let mut a = 0;
    while a < lines.len() {
        match (a + 1..lines.len()).find(|&b| belong(boxes[a], boxes[b])) {
            Some(b) => {
                let other = lines.swap_remove(b);
                boxes.swap_remove(b);
                lines[a].extend(other);
                boxes[a] = box_of(&lines[a]);
                // It may reach others now.
                a = 0;
            }
            None => a += 1,
        }
    }
    lines
}

/// `line` in parts short enough for the model, cut at the widest gaps.
fn parts_of(strokes: &[Ink], mut line: Vec<usize>) -> Vec<Vec<usize>> {
    let (left, top, right, bottom) = bounds(line.iter().flat_map(|&i| strokes[i].iter()));
    let longest = (LINE_WIDTH as f64 - 2.0 * LINE_ROOM) / (LINE_HEIGHT as f64 - 2.0 * LINE_ROOM);
    if line.len() < 2 || right - left <= longest * (bottom - top).max(1.0) {
        return vec![line];
    }
    let box_of = |i: usize| bounds(strokes[i].iter());
    line.sort_by(|&a, &b| box_of(a).0.total_cmp(&box_of(b).0));
    // Not too near an end, or it would go on forever.
    let mut reached = box_of(line[0]).2;
    let mut widest: Option<(f64, usize)> = None;
    for (n, &i) in line.iter().enumerate().skip(1) {
        let (from, _, to, _) = box_of(i);
        let inside = (left + 0.25 * (right - left)..right - 0.25 * (right - left)).contains(&from);
        if inside && widest.is_none_or(|(gap, _)| from - reached > gap) {
            widest = Some((from - reached, n));
        }
        reached = reached.max(to);
    }
    let Some((_, cut)) = widest else {
        return vec![line];
    };
    let rest = line.split_off(cut);
    [parts_of(strokes, line), parts_of(strokes, rest)].concat()
}

/// How far a line goes down for each point across; 0 for a short one.
fn slope_of(ink: &[&Ink]) -> f64 {
    let (left, top, right, bottom) = bounds(ink.iter().flat_map(|s| s.iter()));
    if ink.len() < 4 || right - left < 3.0 * (bottom - top) {
        return 0.0;
    }
    let middles: Vec<(f64, f64)> = ink.iter().map(|s| bounds(s.iter())).map(|(l, t, r, b)| ((l + r) / 2.0, (t + b) / 2.0)).collect();
    let n = middles.len() as f64;
    let (mx, my) = middles.iter().fold((0.0, 0.0), |(x, y), p| (x + p.0 / n, y + p.1 / n));
    let (up, across) = middles.iter().fold((0.0, 0.0), |(u, a), p| (u + (p.0 - mx) * (p.1 - my), a + (p.0 - mx).powi(2)));
    if across > 0.0 { (up / across).clamp(-0.3, 0.3) } else { 0.0 }
}

/// Where `needle` occurs in what was read as `chars`: the first and last
/// character of each place. Both are compared in lower case; as reading
/// goes wrong at times, longer words may differ in a few letters.
pub fn find(chars: &[(char, f64, f64)], needle: &str) -> Vec<(usize, usize)> {
    let fold = |ch: char| ch.to_lowercase().next().unwrap_or(ch);
    let letters = needle.chars().filter(|c| !c.is_whitespace()).count();
    let allowed = match letters {
        0 => return Vec::new(),
        1..=3 => 0,
        4..=6 => 1,
        7..=10 => 2,
        n => n / 4,
    };
    // Where a word ends is misread most often: spaces only count for the
    // short ones that have to be there exactly.
    let counts = |ch: char| allowed == 0 || !ch.is_whitespace();
    let needle: Vec<char> = needle.trim().chars().filter(|&c| counts(c)).map(fold).collect();
    let text: Vec<(usize, char)> = chars.iter().enumerate().filter(|(_, c)| counts(c.0)).map(|(i, c)| (i, fold(c.0))).collect();

    // For each beginning of the needle, the fewest differences to a part of
    // the text that ends at the character looked at, and where that begins.
    let mut row: Vec<(usize, usize)> = (0..=needle.len()).map(|n| (n, 0)).collect();
    let mut found: Vec<(usize, usize, usize)> = Vec::new();
    for (at, &(_, ch)) in text.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = (0, at + 1);
        for n in 1..=needle.len() {
            let same = (diagonal.0 + usize::from(needle[n - 1] != ch), diagonal.1);
            diagonal = row[n];
            row[n] = same.min((row[n].0 + 1, row[n].1)).min((row[n - 1].0 + 1, row[n - 1].1));
        }
        let (differences, from) = row[needle.len()];
        if differences <= allowed && from <= at {
            found.push((differences, from, at));
        }
    }
    // The best of those that overlap.
    found.sort();
    let mut places: Vec<(usize, usize)> = Vec::new();
    for (_, from, to) in found {
        if places.iter().all(|&(f, t)| to < f || from > t) {
            places.push((from, to));
        }
    }
    places.sort();
    places.into_iter().map(|(from, to)| (text[from].0, text[to].0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(points: &[(f64, f64)]) -> Ink {
        points.into()
    }

    /// Something letter-like, 10 high and 6 wide.
    fn letter(x: f64, y: f64) -> Ink {
        stroke(&[(x, y), (x + 6.0, y + 5.0), (x, y + 10.0)])
    }

    fn typed(text: &str) -> Vec<(char, f64, f64)> {
        text.chars().enumerate().map(|(i, c)| (c, i as f64, i as f64 + 1.0)).collect()
    }

    #[test]
    fn strokes_are_put_into_lines() {
        let mut strokes = Vec::new();
        for line in 0..3 {
            for n in 0..10 {
                // Slightly downhill, lines 18 apart.
                strokes.push(letter(20.0 + n as f64 * 9.0, 50.0 + line as f64 * 18.0 + n as f64 * 0.5));
            }
        }
        // A dot over the second line, a frame around it all, a column far
        // to the right.
        strokes.push(stroke(&[(40.0, 66.0), (40.5, 66.5)]));
        strokes.push(stroke(&[(0.0, 0.0), (300.0, 0.0), (300.0, 300.0)]));
        strokes.push(letter(250.0, 50.0));
        let mut lines = lines_of(&strokes);
        lines.sort();
        let dotted: Vec<usize> = (10..20).chain([30]).collect();
        assert_eq!(lines, [(0..10).collect(), dotted, (20..30).collect(), vec![32]]);
        assert!(lines_of(&[]).is_empty());
        assert!(lines_of(&[stroke(&[(1.0, 1.0)])]).is_empty());
    }

    #[test]
    fn long_lines_are_cut_at_gaps() {
        let mut strokes: Vec<Ink> = (0..60).map(|n| letter(n as f64 * 8.0 + if n >= 25 { 9.0 } else { 0.0 }, 0.0)).collect();
        let parts = parts_of(&strokes, (0..60).collect());
        assert!(parts.len() > 1 && parts.concat() == (0..60).collect::<Vec<_>>());
        assert!(parts.iter().any(|p| p.last() == Some(&24)), "{parts:?}");
        // One endless stroke can't be cut.
        strokes.truncate(1);
        strokes.push(stroke(&[(0.0, 0.0), (5000.0, 5.0)]));
        assert_eq!(parts_of(&strokes, vec![0, 1]).concat(), [0, 1]);
    }

    #[test]
    fn words_are_found_although_misread() {
        let line = typed("Der Eigen wert und die Matnix, dre Eigenwerte");
        assert_eq!(find(&line, "eigenwert"), [(4, 13), (35, 43)]);
        assert_eq!(find(&line, "Matrix"), [(23, 28)]);
        assert_eq!(find(&line, "und"), [(15, 17)]);
        assert_eq!(find(&line, "das"), []);
        assert_eq!(find(&line, "Vektor"), []);
        assert_eq!(find(&line, " "), []);
        assert_eq!(find(&[], "wort"), []);
    }

    /// Reads the strokes in the JSON file `INKPDF_TEST_INK` (a list of
    /// `[name, strokes]`), downloading the model if need be, and
    /// prints what it says.
    #[test]
    fn real_handwriting_is_read() {
        let Ok(path) = std::env::var("INKPDF_TEST_INK") else {
            eprintln!("INKPDF_TEST_INK not set - skipping");
            return;
        };
        let samples: Vec<(String, Vec<Vec<(f64, f64)>>)> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        if !is_installed() {
            download_model(&AtomicU64::new(0), &AtomicBool::new(false)).unwrap();
        }
        let text = TextReader::load().unwrap();
        // The words on each page, to see how many of them are found.
        let words: std::collections::BTreeMap<String, Vec<String>> = std::env::var("INKPDF_TEST_WORDS")
            .map(|path| serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap())
            .unwrap_or_default();
        for (name, strokes) in samples {
            let ink: Vec<Ink> = strokes.into_iter().map(Ink::from).collect();
            let start = std::time::Instant::now();
            let lines = text.read(&ink).unwrap();
            let is_there = |word: &&String| lines.iter().any(|line| !find(&line.chars, word).is_empty());
            for (page, words) in &words {
                println!("{name} words of {page}: {} of {}", words.iter().filter(is_there).count(), words.len());
            }
            for line in &lines {
                println!("{name}\t{}", line.chars.iter().map(|c| c.0).collect::<String>());
            }
            println!("{name}: {:?}", start.elapsed());
        }
    }
}
