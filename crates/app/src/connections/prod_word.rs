//! The words of a connection's name, group or host that say it is production
//! ([`prod_word`]): what the connection form sets the environment by while the user has not
//! chosen one.

/// The words as they stand alone.
const WORDS: &[&str] = &["prod", "production", "live"];

/// What makes the word after it, or the rest of the same word, no production: `pre-prod`,
/// `nonprod`.
const NOT: &[&str] = &["non", "not", "pre"];

/// The first word of `text` that says production, as written. Words are what stands between
/// characters that are neither letters nor digits (`ERP_PROD`, `sql-live.acme.example`). A number
/// after one does not change it (`prod2`), and a server's name may end in "prod"
/// (`erpprod01`): no word of the language does. What only starts with one is another word
/// (`product`), and so is what ends in one of the others (`reproduction`, `olive`).
pub(super) fn prod_word(text: &str) -> Option<&str> {
    let mut before = "";
    for word in text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        let stem = word.trim_end_matches(|c: char| c.is_ascii_digit());
        let is = |w: &str, words: &[&str]| words.iter().any(|x| w.eq_ignore_ascii_case(x));
        let said =
            if is(stem, WORDS) { !is(before, NOT) } else { strip_end(stem, "prod").is_some_and(|name| NOT.iter().all(|n| strip_end(name, n).is_none())) };
        if said {
            return Some(word);
        }
        before = word;
    }
    None
}

/// `word` without `end`, its case ignored.
fn strip_end<'a>(word: &'a str, end: &str) -> Option<&'a str> {
    let at = word.len().checked_sub(end.len())?;
    word.get(at..).filter(|e| e.eq_ignore_ascii_case(end)).map(|_| &word[..at])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_say_production() {
        for (text, word) in [
            ("ERP PROD", "PROD"),
            ("erp-prod", "prod"),
            ("erp_prod_02", "prod"),
            ("Shop (production)", "production"),
            ("Prod2", "Prod2"),
            ("webshop.live.example.com", "live"),
            ("SQL01\\LIVE", "LIVE"),
            ("erpprod01", "erpprod01"),
            ("ERPProd", "ERPProd"),
            ("01prod", "01prod"),
            ("shöp-prod", "prod"),
            ("pre-prod copy of prod", "prod"),
        ] {
            assert_eq!(prod_word(text), Some(word), "{text}");
        }
    }

    #[test]
    fn names_that_only_look_like_it() {
        for text in [
            "", "ERP", "Products", "product", "product01", "reproduce", "reproduction", "delivery", "delivery01", "olive", "alive2", "livestock", "prodigy",
            "proddb", "Liverpool", "pre-prod", "nonprod", "erp_preprod_01", "ERP non-production", "not live", "prõd",
        ] {
            assert_eq!(prod_word(text), None, "{text}");
        }
    }
}
