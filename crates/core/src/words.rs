//! Values written as one of a few words: a field of `connections.toml` (the engine, the TLS
//! mode) or a property of a chart's render hint (the kind, the stacking). One table per type
//! gives the word Kvero writes and the other spellings it reads as the same value, so reading,
//! writing and the messages that list what is accepted cannot drift apart.

/// A value written as one of a few words. A reader parses it through this trait, and a message
/// that says what is accepted lists [`Keyword::all`].
pub trait Keyword: Copy + PartialEq + 'static {
    /// Every value, in the order a message or a menu lists them, with its words: the one Kvero
    /// writes first, then the other spellings people use, which are read as it too.
    const WORDS: &'static [(Self, &'static [&'static str])];

    /// Every value, in the order a message lists them.
    fn all() -> impl Iterator<Item = Self> {
        Self::WORDS.iter().map(|(k, _)| *k)
    }

    /// The word Kvero writes for it.
    fn key(self) -> &'static str {
        Self::WORDS.iter().find(|(k, _)| *k == self).map(|(_, words)| words[0]).expect("every value has its words")
    }

    /// Reads a word, in any case and with spaces around it.
    fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        Self::WORDS.iter().find(|(_, words)| words.iter().any(|w| s.eq_ignore_ascii_case(w))).map(|(k, _)| *k)
    }
}

/// Writes the words of a [`Keyword`] type once: its `WORDS`, and on the type itself `ALL`, `key`
/// and `parse`, so callers need no trait in scope. A value left out of the list fails to compile,
/// as the match at the end then misses it.
macro_rules! keywords {
    ($t:ty { $($v:path => [$($w:literal),+ $(,)?]),+ $(,)? }) => {
        impl $crate::words::Keyword for $t {
            const WORDS: &'static [(Self, &'static [&'static str])] = &[$(($v, &[$($w),+])),+];
        }

        impl $t {
            /// Every value, in the order a message or a menu lists them.
            pub const ALL: [$t; [$(stringify!($v)),+].len()] = [$($v),+];

            /// The word Kvero writes for it.
            pub fn key(self) -> &'static str {
                <$t as $crate::words::Keyword>::key(self)
            }

            /// Reads a word, in any case, also accepting the other spellings people use.
            pub fn parse(s: &str) -> Option<$t> {
                <$t as $crate::words::Keyword>::parse(s)
            }
        }

        const _: fn($t) = |k| match k {
            $($v => {})+
        };
    };
}

pub(crate) use keywords;

#[cfg(test)]
mod tests {
    use super::Keyword;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Pace {
        Slow,
        Fast,
    }

    keywords!(Pace {
        Pace::Slow => ["slow", "steady"],
        Pace::Fast => ["fast"],
    });

    /// The first word is the one written; every word reads back, in any case and with spaces
    /// around it; `ALL` and `all` list the values in the table's order.
    #[test]
    fn the_first_word_is_written_and_every_word_is_read() {
        assert_eq!(Pace::ALL, [Pace::Slow, Pace::Fast]);
        assert_eq!(<Pace as Keyword>::all().collect::<Vec<_>>(), Pace::ALL);
        assert_eq!((Pace::Slow.key(), Pace::Fast.key()), ("slow", "fast"));
        assert_eq!(Pace::parse(" Steady "), Some(Pace::Slow));
        assert_eq!(Pace::parse("FAST"), Some(Pace::Fast));
        assert_eq!(Pace::parse("quick"), None);
        for p in Pace::ALL {
            assert_eq!(Pace::parse(p.key()), Some(p));
        }
    }
}
