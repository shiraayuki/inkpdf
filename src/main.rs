// A release build on Windows is a GUI program: no console window opens
// with it. Debug builds keep theirs, for the output.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> gtk::glib::ExitCode {
    inkpdf::run()
}
