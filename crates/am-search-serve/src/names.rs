//! Finding a name by what a person types of it.

use unicode_normalization::char::is_combining_mark;
use unicode_normalization::UnicodeNormalization;

/// How well a name fits what was typed, the best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rank {
    /// It is the name.
    Exact,
    /// The name starts with it.
    Start,
    /// A word of the name starts with it.
    Word,
    /// The name holds it.
    Within,
}

/// What a person typed, compared with names: case and marks make no difference (`luc tri` finds `Lục Tri Vi`), and `đ` is
/// a `d`. A script without case or marks is compared as it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Names {
    typed: String,
}

impl Names {
    /// The matcher for `typed`; space around it is dropped.
    #[must_use]
    pub fn new(typed: &str) -> Names {
        Names { typed: plain(typed.trim()) }
    }

    /// How well the best of `names` (a label, a key) fits; none when none of them holds what was typed. Nothing typed is the
    /// start of every name.
    pub fn rank<S: AsRef<str>>(&self, names: impl IntoIterator<Item = S>) -> Option<Rank> {
        names.into_iter().filter_map(|name| self.fits(&plain(name.as_ref()))).min()
    }

    /// The first `limit` of `rows` that fit, the best first and equal ones in the order they came; `names` gives what a row
    /// can be found by.
    pub fn best<T, S: AsRef<str>, N: IntoIterator<Item = S>>(
        &self,
        rows: impl IntoIterator<Item = T>,
        limit: usize,
        names: impl Fn(&T) -> N,
    ) -> Vec<T> {
        let fit = rows.into_iter().filter_map(|row| self.rank(names(&row)).map(|rank| (rank, row)));
        let mut found: Vec<(Rank, T)> = fit.collect();
        found.sort_by_key(|(rank, _)| *rank);
        found.into_iter().take(limit).map(|(_, row)| row).collect()
    }

    fn fits(&self, name: &str) -> Option<Rank> {
        if self.typed.is_empty() {
            return Some(Rank::Start);
        }
        name.match_indices(&self.typed)
            .map(|(at, _)| match name[..at].chars().next_back() {
                None if name.len() == self.typed.len() => Rank::Exact,
                None => Rank::Start,
                Some(before) if !before.is_alphanumeric() => Rank::Word,
                Some(_) => Rank::Within,
            })
            .min()
    }
}

/// `text` without case and marks.
fn plain(text: &str) -> String {
    let bare = text.nfd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase);
    bare.map(|c| if c == 'đ' { 'd' } else { c }).collect()
}

#[cfg(test)]
mod tests {
    use super::{Names, Rank};

    fn rank(typed: &str, name: &str) -> Option<Rank> {
        Names::new(typed).rank([name])
    }

    #[test]
    fn a_name_ranks_by_where_it_holds_what_was_typed() {
        assert_eq!(rank("tulips", "Tulips"), Some(Rank::Exact));
        assert_eq!(rank("tul", "Tulips"), Some(Rank::Start));
        assert_eq!(rank("tulips", "Bulbs of tulips"), Some(Rank::Word));
        assert_eq!(rank("job", "settle_job.py"), Some(Rank::Word));
        assert_eq!(rank("lips", "Tulips"), Some(Rank::Within));
        assert_eq!(rank("lips", "Tulips, two lips"), Some(Rank::Word));
        assert_eq!(rank("roses", "Tulips"), None);
    }

    #[test]
    fn marks_and_case_make_no_difference() {
        assert_eq!(rank("luc tri vi", "Lục Tri Vi"), Some(Rank::Exact));
        assert_eq!(rank("dem", "Đêm chợ tro"), Some(Rank::Start));
        assert_eq!(rank("ĐÊM", "đêm chợ tro"), Some(Rank::Start));
        assert_eq!(rank("cafe\u{301}", "Café"), Some(Rank::Exact));
    }

    #[test]
    fn a_script_without_words_is_found_anywhere() {
        assert_eq!(rank("灰市", "灰市夜"), Some(Rank::Start));
        assert_eq!(rank("市夜", "灰市夜"), Some(Rank::Within));
        assert_eq!(rank("luc", "陆知微 · Lục Tri Vi"), Some(Rank::Word));
    }

    #[test]
    fn the_best_come_first_and_equal_ones_keep_their_order() {
        let rows = ["late tulips", "roses", "tulips", "tulips in rows", "early tulips"];
        let best = |typed: &str, limit: usize| Names::new(typed).best(rows, limit, |row| [*row]);
        assert_eq!(best("tulips", 9), ["tulips", "tulips in rows", "late tulips", "early tulips"]);
        assert_eq!(best("tulips", 2), ["tulips", "tulips in rows"]);
        assert_eq!(best("  ", 2), ["late tulips", "roses"]);
    }
}
