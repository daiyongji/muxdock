//! Text shaping — groups terminal cells into runs and produces shaped
//! glyph sequences (with ligature support).

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

#[derive(Debug, Clone)]
pub struct ShapedGlyph {
    pub glyph_id: u16,
    pub font_face_id: u16,
    pub cluster: u16,
    pub cell_span: u8,
    pub advance: f32,
    pub x_offset: f32,
    pub y_offset: f32,
}

#[derive(Debug, Clone)]
pub struct ShapedRun {
    pub glyphs: Vec<ShapedGlyph>,
    pub start_col: u16,
}

pub trait TextShaper: Send {
    fn shape_run(&mut self, text: &[char], font_face_id: u16, size_px: f32) -> ShapedRun;
}

#[derive(Clone, Debug)]
struct RunCacheKey {
    chars: Vec<char>,
    font_face_id: u16,
    size_px_x100: u16,
}

impl PartialEq for RunCacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.chars == other.chars
            && self.font_face_id == other.font_face_id
            && self.size_px_x100 == other.size_px_x100
    }
}

impl Eq for RunCacheKey {}

impl Hash for RunCacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.chars.hash(state);
        self.font_face_id.hash(state);
        self.size_px_x100.hash(state);
    }
}

pub struct ShapingCache {
    cache: HashMap<RunCacheKey, ShapedRun>,
    max_entries: usize,
}

impl ShapingCache {
    #[must_use]
    pub fn new(max_entries: usize) -> Self {
        Self {
            cache: HashMap::new(),
            max_entries,
        }
    }

    #[must_use]
    pub fn get(&self, chars: &[char], font_face_id: u16, size_px: f32) -> Option<&ShapedRun> {
        let key = RunCacheKey {
            chars: chars.to_vec(),
            font_face_id,
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            size_px_x100: (size_px * 100.0) as u16,
        };
        self.cache.get(&key)
    }

    pub fn insert(&mut self, chars: &[char], font_face_id: u16, size_px: f32, run: ShapedRun) {
        if self.cache.len() >= self.max_entries {
            self.cache.clear();
        }
        let key = RunCacheKey {
            chars: chars.to_vec(),
            font_face_id,
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            size_px_x100: (size_px * 100.0) as u16,
        };
        self.cache.insert(key, run);
    }

    pub fn clear(&mut self) {
        self.cache.clear();
    }
}

/// Fallback shaper that produces one glyph per character (no ligatures).
/// Used when the platform shaper is unavailable.
pub struct IdentityShaper;

impl TextShaper for IdentityShaper {
    fn shape_run(&mut self, text: &[char], font_face_id: u16, _size_px: f32) -> ShapedRun {
        let glyphs = text
            .iter()
            .enumerate()
            .map(|(i, &ch)| ShapedGlyph {
                glyph_id: ch as u16,
                font_face_id,
                #[allow(clippy::cast_possible_truncation)]
                cluster: i as u16,
                cell_span: 1,
                advance: 0.0,
                x_offset: 0.0,
                y_offset: 0.0,
            })
            .collect();
        ShapedRun {
            glyphs,
            start_col: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_shaper_one_glyph_per_char() {
        let mut shaper = IdentityShaper;
        let text = ['H', 'i', '!'];
        let run = shaper.shape_run(&text, 0, 14.0);
        assert_eq!(run.glyphs.len(), 3);
        assert_eq!(run.glyphs[0].cluster, 0);
        assert_eq!(run.glyphs[1].cluster, 1);
        assert_eq!(run.glyphs[2].cluster, 2);
        assert!(run.glyphs.iter().all(|g| g.cell_span == 1));
    }

    #[test]
    fn cache_stores_and_retrieves() {
        let mut cache = ShapingCache::new(100);
        let chars = ['=', '='];
        let run = ShapedRun {
            glyphs: vec![ShapedGlyph {
                glyph_id: 42,
                font_face_id: 0,
                cluster: 0,
                cell_span: 2,
                advance: 16.0,
                x_offset: 0.0,
                y_offset: 0.0,
            }],
            start_col: 0,
        };
        cache.insert(&chars, 0, 14.0, run);
        let hit = cache.get(&chars, 0, 14.0);
        assert!(hit.is_some());
        assert_eq!(hit.map(|r| r.glyphs.len()), Some(1));
    }

    #[test]
    fn cache_miss_on_different_chars() {
        let mut cache = ShapingCache::new(100);
        let chars = ['=', '='];
        let run = ShapedRun {
            glyphs: vec![],
            start_col: 0,
        };
        cache.insert(&chars, 0, 14.0, run);
        assert!(cache.get(&['!', '='], 0, 14.0).is_none());
    }

    #[test]
    fn cache_evicts_on_overflow() {
        let mut cache = ShapingCache::new(2);
        let run = ShapedRun {
            glyphs: vec![],
            start_col: 0,
        };
        cache.insert(&['a'], 0, 14.0, run.clone());
        cache.insert(&['b'], 0, 14.0, run.clone());
        // Third insert triggers clear
        cache.insert(&['c'], 0, 14.0, run);
        assert!(cache.get(&['a'], 0, 14.0).is_none());
        assert!(cache.get(&['b'], 0, 14.0).is_none());
        assert!(cache.get(&['c'], 0, 14.0).is_some());
    }
}
