//! M21: very long editor lines in Hebrew, Arabic, Thai without spaces and mixed English and
//! Hebrew, about 224 KB each, shaped once and then typed into in the middle: what shaping the
//! line costs, what a keystroke costs (the edited line shaped again from the run before it, as
//! the text field does), and how many bytes each keystroke shapes. No window is opened.
//!
//! `cargo run --release -p kvero-ui --example long_line_bench`

use kvero_ui::text::{Face, Run, Text};
use std::time::{Duration, Instant};

/// About the size M21 is measured at.
const SIZE: usize = 224 * 1024;

/// `unit` repeated to about [`SIZE`] bytes.
fn line(unit: &str) -> String {
    unit.repeat(SIZE / unit.len() + 1)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn main() {
    let mut text = Text::new(14.0).expect("fonts");
    let lines = [
        ("Hebrew", line("שלום עולם, זהו טקסט בעברית (מספר 123) "), "ש"),
        ("Arabic", line("مرحبا بالعالم، هذا نص عربي (رقم ١٢٣) "), "م"),
        ("Thai, no spaces", line("ภาษาไทยเป็นภาษาที่ไม่มีการเว้นวรรคระหว่างคำ"), "ม"),
        ("English and Hebrew", line("select name, 'שלום עולם' as greeting from users where id = 42; "), "x"),
    ];
    println!("{:<20} {:>8} {:>11} {:>13} {:>13} {:>10} {:>7}", "line", "bytes", "shape ms", "key med ms", "key max ms", "bytes/key", "pieces");
    for (name, s, typed) in lines {
        let mut run = Run::default();
        let t = Instant::now();
        text.shape_line(&s, Face::Mono, &mut run);
        let shape = t.elapsed();
        // Typing in the middle: a letter of the line's script, each edit reshaped from the run
        // before it, as the text field does.
        let mut s = s;
        let mut at = (s.len() / 2..).find(|&i| s.is_char_boundary(i)).expect("a boundary");
        let n = 40;
        let mut keys = Vec::new();
        let before = text.shaped_bytes();
        for _ in 0..n {
            let old = s.clone();
            s.insert_str(at, typed);
            at += typed.len();
            let t = Instant::now();
            text.reshape_line(&old, &s, Face::Mono, &mut run);
            keys.push(t.elapsed());
        }
        let per_key = (text.shaped_bytes() - before) / n as u64;
        keys.sort();
        println!("{name:<20} {:>8} {:>11.2} {:>13.2} {:>13.2} {:>10} {:>7}", s.len(), ms(shape), ms(keys[n / 2]), ms(keys[n - 1]), per_key, run.pieces_len());
    }
}
