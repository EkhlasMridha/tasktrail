//! Syntax highlighting with syntect's bundled grammars (copied from prdigger). Colors are
//! plain RGB so this crate has no UI types; the front end turns them into its own.

use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};

/// An RGB color.
pub type Rgb = (u8, u8, u8);

/// One line's colored pieces. Empty means "plain".
pub type Segs = Vec<(Rgb, String)>;

pub struct Highlighter {
    ps: SyntaxSet,
    theme: Theme,
}

impl Default for Highlighter {
    fn default() -> Self {
        Self::new()
    }
}

impl Highlighter {
    pub fn new() -> Self {
        let ps = SyntaxSet::load_defaults_newlines();
        let mut ts = ThemeSet::load_defaults();
        let theme = ts.themes.remove("base16-ocean.dark").expect("bundled theme");
        Self { ps, theme }
    }

    fn syntax(&self, path: &str) -> &SyntaxReference {
        let name = path.rsplit('/').next().unwrap_or(path);
        let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
        // syntect's bundled set has no TypeScript/SCSS/Vue grammars: use the closest ones.
        let mapped = match ext.as_str() {
            "ts" | "tsx" | "mts" | "cts" | "jsx" | "mjs" | "cjs" => "js",
            "scss" | "sass" | "less" => "css",
            "vue" | "svelte" => "html",
            e => e,
        };
        self.ps
            .find_syntax_by_extension(mapped)
            .or_else(|| self.ps.find_syntax_by_extension(name))
            .unwrap_or_else(|| self.ps.find_syntax_plain_text())
    }

    /// Highlight consecutive lines of one file.
    pub fn highlight<'a>(&self, path: &str, lines: impl Iterator<Item = &'a str>) -> Vec<Segs> {
        let mut h = HighlightLines::new(self.syntax(path), &self.theme);
        lines
            .map(|line| {
                if line.len() > 2000 {
                    return Vec::new();
                }
                let with_nl = format!("{line}\n");
                match h.highlight_line(&with_nl, &self.ps) {
                    Ok(regions) => regions
                        .into_iter()
                        .filter_map(|(st, s)| {
                            let s = s.trim_end_matches('\n');
                            (!s.is_empty()).then(|| ((st.foreground.r, st.foreground.g, st.foreground.b), s.to_string()))
                        })
                        .collect(),
                    Err(_) => Vec::new(),
                }
            })
            .collect()
    }
}
