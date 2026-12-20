//! Timings for comparing how inkpdf performs on different systems (Linux
//! and Windows, say), switched on with the environment variable
//! `INKPDF_PERF`: `1` writes them to `inkpdf-perf.log` in the temporary
//! folder, any other value is taken as the log file's path. Each line also
//! goes to stderr, and starts with the seconds since the app started.
//!
//! What is noted: when the first frame was drawn, how long loading a PDF
//! took, each page render (the worker's own time and the whole round trip,
//! so the hand-over's cost shows), and while the canvas redraws without
//! pause - scrolling, zooming, drawing - one line per second of frames: how
//! many, how long drawing them took, and the longest wait between two.
//!
//! Off, every call here returns at once.

use std::fmt;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

struct Log {
    start: Instant,
    file: Option<Mutex<std::fs::File>>,
}

static LOG: OnceLock<Option<Log>> = OnceLock::new();

/// Where the log goes, from the variable's value.
fn log_path(value: &str) -> PathBuf {
    if value == "1" { std::env::temp_dir().join("inkpdf-perf.log") } else { PathBuf::from(value) }
}

/// The log, once `start` opened it.
fn log() -> Option<&'static Log> {
    LOG.get().and_then(Option::as_ref)
}

fn open() -> Option<&'static Log> {
    LOG.get_or_init(|| {
        let value = std::env::var("INKPDF_PERF").ok().filter(|v| !v.is_empty() && v != "0")?;
        let path = log_path(&value);
        let file = std::fs::File::create(&path).ok().map(Mutex::new);
        let log = Log { start: Instant::now(), file };
        if log.file.is_some() {
            eprintln!("inkpdf: timings go to {}", path.display());
        }
        Some(log)
    })
    .as_ref()
}

/// Whether timings are being noted.
pub fn enabled() -> bool {
    log().is_some()
}

/// Opens the log and starts the clock the timings count from; called
/// first thing by the app. Workers (separate processes, which inherit the
/// variable) never call it, so they note nothing and leave the file alone.
pub fn start() {
    let _ = open();
}

/// Notes one line.
pub fn note(line: fmt::Arguments) {
    let Some(log) = log() else { return };
    let text = format!("[{:9.3}s] {line}", log.start.elapsed().as_secs_f64());
    eprintln!("{text}");
    if let Some(file) = &log.file
        && let Ok(mut file) = file.lock()
    {
        let _ = writeln!(file, "{text}");
    }
}

/// `perf!("...", args)`: notes a line when timings are on, without even
/// formatting it when they are off.
#[macro_export]
macro_rules! perf {
    ($($arg:tt)*) => {
        if $crate::engine::perf::enabled() {
            $crate::engine::perf::note(format_args!($($arg)*));
        }
    };
}

/// Milliseconds, for a line.
pub fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// A pause longer than this between two frames ends a run of frames: the
/// canvas was idle, not slow.
const IDLE: Duration = Duration::from_millis(250);
/// A run is reported in pieces this long.
const WINDOW: Duration = Duration::from_secs(1);
/// Runs shorter than this many frames say nothing worth a line.
const MIN_FRAMES: usize = 10;

/// The canvas's frames while it redraws without pause, summed up a second
/// at a time.
#[derive(Default)]
pub struct Frames {
    first: Option<Instant>,
    last: Option<Instant>,
    count: usize,
    draw_total: Duration,
    draw_max: Duration,
    gap_max: Duration,
    seen_one: bool,
}

impl Frames {
    /// Counts a frame that began at `began` and took `took` to draw.
    pub fn frame(&mut self, began: Instant, took: Duration) {
        if !self.seen_one {
            self.seen_one = true;
            crate::perf!("first frame drawn ({:.1} ms)", ms(took));
        }
        if let Some(last) = self.last {
            let gap = began.duration_since(last);
            if gap > IDLE {
                self.report();
            } else {
                self.gap_max = self.gap_max.max(gap);
            }
        }
        self.first.get_or_insert(began);
        self.last = Some(began);
        self.count += 1;
        self.draw_total += took;
        self.draw_max = self.draw_max.max(took);
        if began.duration_since(self.first.unwrap_or(began)) >= WINDOW {
            self.report();
        }
    }

    /// Notes the frames counted so far, if they were enough, and starts
    /// counting anew.
    fn report(&mut self) {
        if self.count >= MIN_FRAMES
            && let (Some(first), Some(last)) = (self.first, self.last)
        {
            let span = last.duration_since(first).as_secs_f64().max(1e-3);
            crate::perf!(
                "frames: {} in {:.2} s = {:.0}/s; drawing {:.1} ms on average, {:.1} ms at most; longest wait {:.1} ms",
                self.count,
                span,
                (self.count - 1) as f64 / span,
                ms(self.draw_total) / self.count as f64,
                ms(self.draw_max),
                ms(self.gap_max),
            );
        }
        *self = Frames { seen_one: self.seen_one, ..Frames::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_goes_to_the_temporary_folder_or_where_it_is_told() {
        assert_eq!(log_path("1"), std::env::temp_dir().join("inkpdf-perf.log"));
        assert_eq!(log_path("/x/y.log"), PathBuf::from("/x/y.log"));
    }

    #[test]
    fn a_pause_ends_a_run_and_a_run_is_reported_a_second_at_a_time() {
        let mut frames = Frames::default();
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        for i in 0..5 {
            frames.frame(t0 + ms(16 * i), ms(2));
        }
        assert_eq!(frames.count, 5);
        // A pause: the five are dropped (too few for a line), counting starts anew.
        frames.frame(t0 + ms(1000), ms(3));
        assert_eq!((frames.count, frames.gap_max), (1, Duration::ZERO));
        // A long run is cut into windows of a second.
        for i in 1..=70 {
            frames.frame(t0 + ms(1000 + 16 * i), ms(1));
        }
        assert!(frames.count < 70, "reported and started anew: {}", frames.count);
        assert_eq!(frames.gap_max, ms(16));
    }
}
