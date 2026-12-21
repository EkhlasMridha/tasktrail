//! How wide text is on a terminal, counted the way Ratatui lays it out: by grapheme
//! cluster (what a reader sees as one letter), each as wide as `unicode-width` says.
//!
//! Counting characters is wrong for many scripts. Bangla `কি` is two characters (a
//! consonant and a vowel sign) drawn as one letter, `ক্ষ` is three, and a vowel sign alone
//! takes no cell of its own. Code that pads, clips, wraps or puts a cursor after such text
//! by its character count lines things up wrong, and code that cuts it between two
//! characters of one letter leaves a broken letter (a vowel sign on a dotted circle).
//! Everything here cuts only between clusters.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// The grapheme clusters of `text`: what a reader sees as one letter each.
pub fn clusters(text: &str) -> impl Iterator<Item = &str> {
    text.graphemes(true)
}

/// Cells one grapheme cluster takes. Control characters take none (Ratatui drops them).
pub fn cluster_width(g: &str) -> usize {
    if g.contains(char::is_control) {
        0
    } else {
        g.width()
    }
}

/// Cells `text` takes on one row.
pub fn width(text: &str) -> usize {
    text.graphemes(true).map(cluster_width).sum()
}

/// Cells the characters `chars` take on one row.
pub fn chars_width(chars: &[char]) -> usize {
    width(&chars.iter().collect::<String>())
}

/// The longest start of `text` that fits in `max` cells, cut between clusters.
pub fn fit(text: &str, max: usize) -> &str {
    let mut used = 0;
    for (i, g) in text.grapheme_indices(true) {
        used += cluster_width(g);
        if used > max {
            return &text[..i];
        }
    }
    text
}

/// `text` shortened to `max` cells, with … at the end when cut.
pub fn clip(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut s = fit(text, max - 1).to_string();
    s.push('…');
    s
}

/// `text` with spaces after it up to `cells` cells (as `{:<N}` would, if it counted cells).
pub fn pad(text: &str, cells: usize) -> String {
    let w = width(text);
    format!("{text}{}", " ".repeat(cells.saturating_sub(w)))
}

/// Where the clusters of `chars` start, as character indexes, with `chars.len()` last
/// (`[0]` for no characters).
pub fn boundaries(chars: &[char]) -> Vec<usize> {
    let text: String = chars.iter().collect();
    let mut out: Vec<usize> = text.graphemes(true).scan(0, |at, g| {
        let start = *at;
        *at += g.chars().count();
        Some(start)
    }).collect();
    out.push(chars.len());
    out
}

/// The cluster boundary before `at` (0 at the start).
pub fn prev_boundary(chars: &[char], at: usize) -> usize {
    boundaries(chars).into_iter().take_while(|b| *b < at).last().unwrap_or(0)
}

/// The cluster boundary after `at` (`chars.len()` at the end).
pub fn next_boundary(chars: &[char], at: usize) -> usize {
    boundaries(chars).into_iter().find(|b| *b > at).unwrap_or(chars.len())
}

/// `at` moved back to the start of the cluster it is inside (itself at a boundary).
pub fn snap(chars: &[char], at: usize) -> usize {
    boundaries(chars).into_iter().take_while(|b| *b <= at).last().unwrap_or(0)
}

/// The character (an index) where the cluster drawn on `cell` starts; past the end, the
/// number of characters.
pub fn char_at_cell(text: &str, cell: usize) -> usize {
    let mut x = 0;
    let mut at = 0;
    for g in text.graphemes(true) {
        let w = cluster_width(g);
        if cell < x + w.max(1) {
            return at;
        }
        x += w;
        at += g.chars().count();
    }
    at
}

/// A letter of a script that terminals have to shape: its letters join vowel signs and
/// other letters into one shape (Bangla, Devanagari and the other Indic scripts, Thai,
/// Lao, Tibetan, Myanmar, Khmer, Javanese, Balinese), or it is written right to left
/// (Hebrew, Arabic, Syriac, Thaana, N'Ko). Terminals don't agree on how many cells such
/// text takes, so the drawing code doesn't trust the cursor after it.
pub fn shaped(c: char) -> bool {
    matches!(c as u32,
        0x0590..=0x08FF // Hebrew, Arabic, Syriac, Thaana, N'Ko and others
        | 0x0900..=0x0DFF // Devanagari, Bangla, Gurmukhi, Gujarati, Odia, Tamil, Telugu, Kannada, Malayalam, Sinhala
        | 0x0E00..=0x0FFF // Thai, Lao, Tibetan
        | 0x1000..=0x109F // Myanmar
        | 0x1780..=0x17FF // Khmer
        | 0x1B00..=0x1B7F // Balinese
        | 0xA8E0..=0xA8FF // Devanagari Extended
        | 0xA980..=0xA9DF // Javanese
        | 0xFB1D..=0xFDFF // Hebrew and Arabic presentation forms
        | 0xFE70..=0xFEFF
        | 0x11000..=0x1107F // Brahmi
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const BANGLA: &str = "আমার সোনার বাংলা";

    #[test]
    fn counts_cells_not_characters() {
        assert_eq!(BANGLA.chars().count(), 16);
        assert_eq!(width(BANGLA), 12);
        assert_eq!(width("ক্ষ"), 2, "consonant, virama, consonant: one cluster");
        assert_eq!(width("TT-1 fix"), 8);
        assert_eq!(width("表"), 2);
    }

    #[test]
    fn cuts_only_between_clusters() {
        // শে is one letter two cells wide: its vowel sign never stays behind alone.
        assert_eq!(fit("কাজ শেষ", 4), "কাজ ");
        assert_eq!(fit("কাজ শেষ", 5), "কাজ শে");
        assert_eq!(clip("কাজ শেষ করো", 7), "কাজ শেষ…");
        assert_eq!(clip("কাজ শেষ করো", 6), "কাজ শে…");
        assert_eq!(width(&clip(BANGLA, 9)), 9);
        assert_eq!(clip("short", 9), "short");
        assert_eq!(clip("abc", 0), "");
        assert_eq!(pad("বাংলা", 6), "বাংলা   ");
    }

    #[test]
    fn finds_clusters_and_cells() {
        let chars: Vec<char> = "কিছু".chars().collect();
        assert_eq!(chars.len(), 4);
        assert_eq!(boundaries(&chars), [0, 2, 4]);
        assert_eq!(prev_boundary(&chars, 4), 2);
        assert_eq!(next_boundary(&chars, 0), 2);
        assert_eq!(snap(&chars, 1), 0);
        assert_eq!(boundaries(&[]), [0]);
        // কি takes cells 0-1, ছু cell 2.
        assert_eq!(char_at_cell("কিছু", 1), 0);
        assert_eq!(char_at_cell("কিছু", 2), 2);
        assert_eq!(char_at_cell("কিছু", 9), 4);
        assert!(shaped('ক') && !shaped('a') && !shaped('…'));
    }
}
