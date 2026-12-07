//! Measures how long Local's text rules take to sort 100,000 strings, as SQLite's sorts call
//! them (`docs/dev/measurements.md`): `cargo run --release -p kvero-core --example text_sort`.
//!
//! The strings are words made of syllables, in five groups: plain ASCII, Latin with accents and
//! the letters beyond the basic alphabet (German, Polish, Danish, Icelandic), Cyrillic (Russian
//! and Ukrainian), Greek, and an ASCII word followed by one of the others, so that comparisons
//! also run past an equal start. Each sort is run five times; the median is printed.

use std::time::{Duration, Instant};

use kvero_core::collate::Collate;
use kvero_core::driver::{Alphabet, Forms, TextRules};

const SYLLABLES: &[&[&str]] = &[
    &["ka", "Ro", "mi", "sta", "Ben", "lo", "tur", "ex", "Qui", "dan"],
    &["mü", "Łó", "ße", "ør", "Æs", "þa", "ðu", "Że", "ńa", "år"],
    &["ки", "Їж", "ле", "ґа", "Ще", "ір", "ов", "Єн", "ся", "ну"],
    &["αλ", "Κό", "ση", "ος", "Ψυ", "χή", "τε", "ρό", "Ωμ", "νι"],
];

fn strings(n: usize) -> Vec<String> {
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move |m: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % m as u64) as usize
    };
    let word = |script: usize, next: &mut dyn FnMut(usize) -> usize| (0..2 + next(3)).map(|_| SYLLABLES[script][next(10)]).collect::<String>();
    (0..n)
        .map(|i| match i % 5 {
            4 => {
                let script = 1 + next(3);
                format!("{} {}", word(0, &mut next), word(script, &mut next))
            }
            group => word(group, &mut next),
        })
        .collect()
}

fn median(collate: Collate, values: &[String]) -> Duration {
    let mut times: Vec<Duration> = (0..5)
        .map(|_| {
            let mut v = values.to_vec();
            let start = Instant::now();
            v.sort_by(|a, b| collate.compare(a, b));
            start.elapsed()
        })
        .collect();
    times.sort();
    times[2]
}

fn main() {
    let mixed = strings(100_000);
    let ascii: Vec<String> = strings(500_000).into_iter().filter(|s| s.is_ascii()).take(100_000).collect();
    let rules = |accents, forms, alphabet| Collate::Text(TextRules { case: true, accents, forms, alphabet, ..TextRules::EXACT });
    let cases = [
        ("ci_ai, by code point", rules(true, Forms::Final, Alphabet::CodePoint)),
        ("ci_ai_win (SQL Server)", rules(true, Forms::Final, Alphabet::Windows)),
        ("ci_forms_ai_uca (utf8mb4_0900_ai_ci)", rules(true, Forms::Compatible, Alphabet::Unicode)),
        ("ci, by code point", rules(false, Forms::Final, Alphabet::CodePoint)),
        ("ci_win (SQL Server, _CI_AS)", rules(false, Forms::Final, Alphabet::Windows)),
    ];
    for (name, collate) in cases {
        println!("{name}: mixed {:.1} ms, ASCII {:.1} ms", ms(median(collate, &mixed)), ms(median(collate, &ascii)));
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}
