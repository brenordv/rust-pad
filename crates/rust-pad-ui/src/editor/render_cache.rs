//! Galley render cache for the editor widget.
//!
//! Caches egui `Galley` layouts per row, with their pen positions, so that
//! unchanged rows skip syntax highlighting and text layout on subsequent
//! frames; the cells of rows drawn on special-character badge cells, so that
//! looking up such a row's geometry skips copying it; the widest drawn row
//! seen in the current content version; the link ranges of the last
//! scanned lines so that an unchanged view skips the link scan; and the
//! word-wrap map with the char widths it was measured from, so that an
//! unchanged text and row width skip the wrap.

use std::collections::HashMap;
use std::sync::Arc;

use egui::Galley;

use super::links::LinkRangeCache;
use super::row_geometry::{pen_positions, RowFingerprint};
use super::wrap_map::WrapMap;
use super::wrap_widths::{GlyphCells, WrapKey};

/// Hash of the active syntect colour theme (e.g. `"base16-eighties.dark"`).
///
/// Newtype rather than a bare `u64` so [`RenderCache::validate`] cannot
/// silently take a syntax-language hash in this slot (or vice versa):
/// both invalidation keys are `u64` and an argument swap would only
/// surface as a visual glitch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SyntaxThemeHash(pub u64);

/// Hash of the active syntect syntax-language name (e.g. `"Markdown"`).
///
/// Bumped when the detected language changes (a typical trigger is the
/// user saving an Untitled tab under a new extension). Newtype-wrapped
/// for the same reason as [`SyntaxThemeHash`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SyntaxNameHash(pub u64);

/// Cached galley for a single row.
struct CachedGalley {
    /// Hash of the row content (used to detect changes).
    content_hash: u64,
    /// The cached galley.
    galley: Arc<Galley>,
    /// The pen positions of the galley's first row.
    pens: Arc<[f32]>,
    /// The row text the entry was last checked against, or `None` until it
    /// is checked.
    verified: Option<RowFingerprint>,
}

/// The cells of a row drawn on special-character badge cells.
struct CachedBadgeRow {
    /// The row text the cells were computed from.
    fingerprint: RowFingerprint,
    /// The character cell width the cells were computed with.
    cell_width: f32,
    /// The x where each column starts, relative to the row, and the row's
    /// end.
    cells: Arc<Vec<f32>>,
}

/// A row's galley with the pen positions of its first row.
#[derive(Clone)]
pub(crate) struct RowEntry {
    pub(crate) galley: Arc<Galley>,
    pub(crate) pens: Arc<[f32]>,
}

impl RowEntry {
    /// Pairs `galley` with its pen positions.
    pub(crate) fn new(galley: Arc<Galley>) -> Self {
        let pens = pen_positions(&galley);
        Self { galley, pens }
    }
}

/// Per-document render cache stored as `Box<dyn Any + Send>` on `Document::render_cache`.
pub(crate) struct RenderCache {
    /// Cached galleys keyed by row: the logical line unwrapped, the visual
    /// line wrapped.
    galleys: HashMap<usize, CachedGalley>,
    /// Badge cells of rows drawn on special-character badge cells, keyed
    /// like `galleys`. Only filled while special characters are shown.
    badge_rows: HashMap<usize, CachedBadgeRow>,
    /// Content version when the cache was last validated.
    last_version: u64,
    /// Font size used when galleys were cached (invalidate on zoom change).
    last_font_size: f32,
    /// Pixel line height used when galleys were cached. Aurora and Graphite
    /// share a syntect theme but differ in line-height factor, so a
    /// theme switch at constant font size must still invalidate.
    last_line_height: f32,
    /// Hash of the syntax colour-theme name (invalidate on theme change).
    last_syntax_theme: SyntaxThemeHash,
    /// Hash of the active syntax-language name (invalidate when the file
    /// extension changes, e.g. Untitled saved as `*.md`).
    last_syntax_name: SyntaxNameHash,
    /// Whether special characters were shown when the galleys were cached.
    /// A row holding a badge char is drawn on badge cells, not as a galley,
    /// only while they are shown, so a change clears the galleys.
    last_special_chars: bool,
    /// A content version and the widest drawn row end measured in it, or
    /// `None` before the first measurement and after a clear.
    widest_row: Option<(u64, f32)>,
    /// The link ranges of the logical lines last scanned with clickable
    /// links on, or `None` before the first scan. Font, theme and grammar
    /// changes leave it alone, since link ranges depend only on the text.
    pub(super) link_ranges: Option<LinkRangeCache>,
    /// The word-wrap map last built and what it was built for, or `None`
    /// before the first one. Its key holds everything its rows depend on.
    wrap_map: Option<(WrapKey, Arc<WrapMap>)>,
    /// The width each non-ASCII char draws in the editor font, in cells.
    pub(super) glyph_cells: GlyphCells,
}

impl RenderCache {
    pub fn new() -> Self {
        Self {
            galleys: HashMap::new(),
            badge_rows: HashMap::new(),
            last_version: u64::MAX, // force miss on first use
            last_font_size: 0.0,
            last_line_height: 0.0,
            last_syntax_theme: SyntaxThemeHash(0),
            last_syntax_name: SyntaxNameHash(0),
            last_special_chars: false,
            widest_row: None,
            link_ranges: None,
            wrap_map: None,
            glyph_cells: GlyphCells::new(),
        }
    }

    /// Returns the wrap map kept for `key`, or `None` when none is kept or
    /// the kept one was built for another key.
    pub(super) fn kept_wrap_map(&self, key: WrapKey) -> Option<Arc<WrapMap>> {
        self.wrap_map
            .as_ref()
            .filter(|(kept, _)| *kept == key)
            .map(|(_, wrap_map)| Arc::clone(wrap_map))
    }

    /// Keeps `wrap_map` as the map built for `key`, replacing the one kept.
    pub(super) fn keep_wrap_map(&mut self, key: WrapKey, wrap_map: Arc<WrapMap>) {
        self.wrap_map = Some((key, wrap_map));
    }

    /// The kept wrap map, whatever key it was built for.
    #[cfg(test)]
    pub(super) fn wrap_map(&self) -> Option<&Arc<WrapMap>> {
        self.wrap_map.as_ref().map(|(_, wrap_map)| wrap_map)
    }

    /// Removes every cached galley, the kept badge cells and the widest
    /// measured row.
    fn clear_rows(&mut self) {
        self.galleys.clear();
        self.badge_rows.clear();
        self.widest_row = None;
    }

    /// Validates the cache against the current font size, colour theme, and
    /// syntax language.
    ///
    /// Font size, colour theme, and syntax-language changes all require a
    /// full clear of the galleys, their checked row texts, the kept badge
    /// cells and the widest measured row: every galley embeds font metrics,
    /// highlight colours, and the per-token colouring produced by the active
    /// language definition, and badge cells follow the font's cell width.
    /// Content version changes do **not** clear the cache: per-line content
    /// hashes in [`get`] already handle correctness by returning `None` when
    /// a line's content has changed.
    pub fn validate(
        &mut self,
        version: u64,
        font_size: f32,
        line_height: f32,
        syntax_theme: SyntaxThemeHash,
        syntax_name: SyntaxNameHash,
    ) {
        // Font size change: must clear everything (galleys are font-dependent).
        if (self.last_font_size - font_size).abs() > f32::EPSILON {
            self.clear_rows();
            self.last_font_size = font_size;
        }
        // Line-height change (theme switch at constant font size): clear so
        // rows lay out with the new metrics instead of stale cached ones.
        if (self.last_line_height - line_height).abs() > f32::EPSILON {
            self.clear_rows();
            self.last_line_height = line_height;
        }
        // Syntax theme change: must clear everything (galleys embed highlight colors).
        if self.last_syntax_theme != syntax_theme {
            self.clear_rows();
            self.last_syntax_theme = syntax_theme;
        }
        // Syntax-language change (e.g. Untitled saved as *.md): clear so
        // existing lines re-highlight under the new grammar. Without this
        // step, lines whose textual content did not change keep their old
        // Plain Text galleys until the user retypes them.
        if self.last_syntax_name != syntax_name {
            tracing::debug!(
                "RenderCache cleared: syntax-language change ({:#x} -> {:#x})",
                self.last_syntax_name.0,
                syntax_name.0
            );
            self.clear_rows();
            self.last_syntax_name = syntax_name;
        }
        // Version change: do NOT clear. Per-line content hashes handle correctness.
        self.last_version = version;
    }

    /// Records whether special characters are shown, and clears the galleys,
    /// their checked row texts, the kept badge cells and the widest measured
    /// row when that differs from what the cache was filled under, in either
    /// direction.
    pub(super) fn validate_badge_mode(&mut self, show_special_chars: bool) {
        if self.last_special_chars != show_special_chars {
            self.clear_rows();
            self.last_special_chars = show_special_chars;
        }
    }

    /// Looks up a cached galley for a line.
    pub fn get(&self, line_idx: usize, content_hash: u64) -> Option<RowEntry> {
        self.galleys.get(&line_idx).and_then(|entry| {
            if entry.content_hash == content_hash {
                Some(entry.row_entry())
            } else {
                None
            }
        })
    }

    /// Records that the entry under `line_idx` holds the galley of the row
    /// text `fingerprint` names. Does nothing when there is no entry.
    pub(super) fn verify(&mut self, line_idx: usize, fingerprint: RowFingerprint) {
        if let Some(entry) = self.galleys.get_mut(&line_idx) {
            entry.verified = Some(fingerprint);
        }
    }

    /// Looks up the entry under `line_idx` when it was last checked against
    /// the row text `fingerprint` names.
    pub(super) fn get_verified(
        &self,
        line_idx: usize,
        fingerprint: RowFingerprint,
    ) -> Option<RowEntry> {
        self.galleys
            .get(&line_idx)
            .filter(|entry| entry.verified == Some(fingerprint))
            .map(CachedGalley::row_entry)
    }

    /// Keeps `cells`, the badge cells of the row text `fingerprint` names
    /// computed at `cell_width`, under `line_idx`, replacing whatever was
    /// kept there.
    pub(super) fn insert_badge_row(
        &mut self,
        line_idx: usize,
        fingerprint: RowFingerprint,
        cell_width: f32,
        cells: Arc<Vec<f32>>,
    ) {
        self.badge_rows.insert(
            line_idx,
            CachedBadgeRow {
                fingerprint,
                cell_width,
                cells,
            },
        );
    }

    /// Looks up the badge cells kept under `line_idx` for the row text
    /// `fingerprint` names at `cell_width`.
    ///
    /// The cells can hold one more value than the fingerprint's char range
    /// (an unwrapped row's range leaves out a `'\r'` its text keeps), so they
    /// are read only through the row geometry's column and x mappings, which
    /// never index past the last cell.
    pub(super) fn get_badge_row(
        &self,
        line_idx: usize,
        fingerprint: RowFingerprint,
        cell_width: f32,
    ) -> Option<Arc<Vec<f32>>> {
        self.badge_rows
            .get(&line_idx)
            .filter(|row| {
                row.fingerprint == fingerprint && row.cell_width.to_bits() == cell_width.to_bits()
            })
            .map(|row| Arc::clone(&row.cells))
    }

    /// Returns the widest drawn row end kept, whatever content version it
    /// was measured in, or `None` when none is kept.
    pub(super) fn widest_row(&self) -> Option<f32> {
        self.widest_row.map(|(_, width)| width)
    }

    /// Keeps `width` as the widest drawn row end for content version
    /// `version`: the larger of it and the width kept for that version, or
    /// `width` alone when the kept width belongs to another version or none
    /// is kept. Returns whether the kept width changed.
    pub(super) fn merge_widest_row(&mut self, version: u64, width: f32) -> bool {
        let previous = self.widest_row();
        let merged = match self.widest_row {
            Some((kept_version, kept)) if kept_version == version => kept.max(width),
            Some(_) | None => width,
        };
        self.widest_row = Some((version, merged));
        previous.map(f32::to_bits) != Some(merged.to_bits())
    }

    /// Removes cached galleys and kept badge cells whose line index falls
    /// outside the visible range extended by `margin` lines on each side.
    ///
    /// Call once per frame after rendering to bound memory usage when the
    /// cache is no longer cleared on every content-version change.
    pub fn prune(&mut self, first_visible: usize, last_visible: usize, margin: usize) {
        let lo = first_visible.saturating_sub(margin);
        let hi = last_visible.saturating_add(margin);
        self.galleys
            .retain(|&line_idx, _| line_idx >= lo && line_idx <= hi);
        self.badge_rows
            .retain(|&line_idx, _| line_idx >= lo && line_idx <= hi);
    }

    /// Stores a galley in the cache with its pen positions, not yet checked
    /// against any row text, and returns it.
    pub fn insert(&mut self, line_idx: usize, content_hash: u64, galley: Arc<Galley>) -> RowEntry {
        let entry = RowEntry::new(galley);
        self.galleys.insert(
            line_idx,
            CachedGalley {
                content_hash,
                galley: Arc::clone(&entry.galley),
                pens: Arc::clone(&entry.pens),
                verified: None,
            },
        );
        entry
    }
}

impl CachedGalley {
    fn row_entry(&self) -> RowEntry {
        RowEntry {
            galley: Arc::clone(&self.galley),
            pens: Arc::clone(&self.pens),
        }
    }
}

/// Retrieves or creates the `RenderCache` from a document's opaque `render_cache` slot.
pub(crate) fn get_render_cache(
    render_cache: &mut Option<Box<dyn std::any::Any + Send>>,
) -> &mut RenderCache {
    if render_cache.is_none()
        || render_cache
            .as_ref()
            .unwrap()
            .downcast_ref::<RenderCache>()
            .is_none()
    {
        *render_cache = Some(Box::new(RenderCache::new()));
    }
    render_cache
        .as_mut()
        .unwrap()
        .downcast_mut::<RenderCache>()
        .unwrap()
}

/// Simple FNV-1a hash for line content strings.
pub(crate) fn hash_str(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in s.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::run_headless;

    // ── hash_str ───────────────────────────────────────────────────

    #[test]
    fn hash_str_deterministic() {
        let h1 = hash_str("hello world");
        let h2 = hash_str("hello world");
        assert_eq!(h1, h2);
    }

    #[test]
    fn hash_str_different_strings() {
        assert_ne!(hash_str("abc"), hash_str("def"));
    }

    #[test]
    fn hash_str_empty() {
        // Should not panic, returns the FNV offset basis
        let h = hash_str("");
        assert_eq!(h, 0xcbf29ce484222325);
    }

    #[test]
    fn hash_str_single_char_differs() {
        assert_ne!(hash_str("a"), hash_str("b"));
    }

    #[test]
    fn hash_str_similar_strings_differ() {
        // Near-identical strings should produce different hashes
        assert_ne!(hash_str("hello world"), hash_str("hello worle"));
    }

    #[test]
    fn hash_str_unicode() {
        let h1 = hash_str("café");
        let h2 = hash_str("café");
        assert_eq!(h1, h2);
        assert_ne!(hash_str("café"), hash_str("cafe"));
    }

    // ── RenderCache ────────────────────────────────────────────────

    #[test]
    fn cache_new_is_empty() {
        let cache = RenderCache::new();
        assert!(cache.get(0, 123).is_none());
    }

    /// Creates a test galley using egui's font system.
    fn test_galley() -> Arc<Galley> {
        let ctx = egui::Context::default();
        // Must call run() once to initialize fonts
        run_headless(&ctx, egui::RawInput::default(), |_| {});
        ctx.fonts_mut(|fonts| {
            let job = egui::text::LayoutJob::simple_singleline(
                "test".to_string(),
                egui::FontId::monospace(14.0),
                egui::Color32::WHITE,
            );
            fonts.layout_job(job)
        })
    }

    #[test]
    fn cache_validate_version_change_preserves_entries() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));

        cache.insert(0, 42, test_galley());
        assert!(cache.get(0, 42).is_some());

        // Same version → preserved
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
        assert!(cache.get(0, 42).is_some());

        // Different version → still preserved (per-line hash guards correctness)
        cache.validate(2, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
        assert!(cache.get(0, 42).is_some());
    }

    #[test]
    fn cache_validate_font_size_change_clears() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));

        cache.insert(0, 42, test_galley());
        assert!(cache.get(0, 42).is_some());

        // Different font size → cleared
        cache.validate(1, 16.0, 22.4, SyntaxThemeHash(0), SyntaxNameHash(0));
        assert!(cache.get(0, 42).is_none());
    }

    // Regression: Aurora Dark and Graphite Dark share a syntect theme, so a
    // theme switch at constant font size only differs in line height; the
    // cache must still invalidate or rows render with stale metrics until
    // the next edit.
    #[test]
    fn cache_validate_line_height_change_at_constant_font_size_clears() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 14.0 * 1.62, SyntaxThemeHash(0), SyntaxNameHash(0));

        cache.insert(0, 42, test_galley());
        assert!(cache.get(0, 42).is_some());

        // Same line height → preserved.
        cache.validate(1, 14.0, 14.0 * 1.62, SyntaxThemeHash(0), SyntaxNameHash(0));
        assert!(cache.get(0, 42).is_some());

        // Aurora (1.62) → Graphite (1.55) at the same font size → cleared.
        cache.validate(1, 14.0, 14.0 * 1.55, SyntaxThemeHash(0), SyntaxNameHash(0));
        assert!(cache.get(0, 42).is_none());
    }

    #[test]
    fn cache_validate_syntax_theme_change_clears() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(100), SyntaxNameHash(0));

        cache.insert(0, 42, test_galley());
        assert!(cache.get(0, 42).is_some());

        // Same theme → preserved
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(100), SyntaxNameHash(0));
        assert!(cache.get(0, 42).is_some());

        // Different syntax theme → cleared
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(200), SyntaxNameHash(0));
        assert!(cache.get(0, 42).is_none());
    }

    // Regression: an Untitled tab saved as `*.md` left existing lines
    // rendered as Plain Text because the cache only invalidated on colour-
    // theme changes, not on syntax-language changes.
    #[test]
    fn cache_validate_syntax_name_change_clears() {
        let mut cache = RenderCache::new();
        let plain = SyntaxNameHash(hash_str("Plain Text"));
        let markdown = SyntaxNameHash(hash_str("Markdown"));

        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), plain);
        cache.insert(0, 42, test_galley());
        assert!(cache.get(0, 42).is_some());

        // Same language → preserved
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), plain);
        assert!(cache.get(0, 42).is_some());

        // Plain Text → Markdown: must clear so existing lines re-highlight.
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), markdown);
        assert!(cache.get(0, 42).is_none());
    }

    #[test]
    fn cache_get_mismatched_hash() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));

        cache.insert(0, 42, test_galley());

        // Correct line, wrong hash
        assert!(cache.get(0, 99).is_none());
        // Wrong line, correct hash
        assert!(cache.get(1, 42).is_none());
        // Correct line and hash
        assert!(cache.get(0, 42).is_some());
    }

    #[test]
    fn cache_insert_and_get() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));

        cache.insert(5, 100, test_galley());

        assert!(cache.get(5, 100).is_some());
        assert!(cache.get(5, 101).is_none());
    }

    #[test]
    fn cache_insert_overwrites_same_line() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));

        cache.insert(0, 42, test_galley());
        cache.insert(0, 99, test_galley());

        assert!(cache.get(0, 42).is_none());
        assert!(cache.get(0, 99).is_some());
    }

    // ── get_render_cache ───────────────────────────────────────────

    #[test]
    fn get_render_cache_creates_new_when_none() {
        let mut slot: Option<Box<dyn std::any::Any + Send>> = None;
        let cache = get_render_cache(&mut slot);
        assert!(cache.get(0, 0).is_none()); // fresh cache is empty
    }

    #[test]
    fn get_render_cache_reuses_existing() {
        let mut slot: Option<Box<dyn std::any::Any + Send>> = None;

        {
            let cache = get_render_cache(&mut slot);
            cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
            cache.insert(5, 100, test_galley());
        }

        {
            let cache = get_render_cache(&mut slot);
            assert!(cache.get(5, 100).is_some());
        }
    }

    #[test]
    fn get_render_cache_replaces_wrong_type() {
        let mut slot: Option<Box<dyn std::any::Any + Send>> = Some(Box::new(42u32));
        let cache = get_render_cache(&mut slot);
        assert!(cache.get(0, 0).is_none());
    }

    // ── Selective invalidation ────────────────────────────────────

    #[test]
    fn version_change_with_same_hash_is_cache_hit() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
        cache.insert(10, 42, test_galley());

        // Bump version; line 10 content unchanged (same hash)
        cache.validate(2, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
        assert!(
            cache.get(10, 42).is_some(),
            "unchanged line should remain a cache hit after version bump"
        );
    }

    #[test]
    fn version_change_with_different_hash_is_cache_miss() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
        cache.insert(10, 42, test_galley());

        // Bump version; line 10 content changed (different hash)
        cache.validate(2, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
        assert!(
            cache.get(10, 99).is_none(),
            "changed line should be a cache miss"
        );
    }

    #[test]
    fn line_shift_causes_miss_for_shifted_lines() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));

        // Lines 0-3 cached with distinct hashes.
        for i in 0..4 {
            cache.insert(i, 100 + i as u64, test_galley());
        }

        // Simulate inserting a line at index 1: old line 1 (hash 101) is now
        // at index 2. Querying index 2 with hash 101 should miss because the
        // cache still holds (index 2, hash 102).
        cache.validate(2, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
        assert!(
            cache.get(2, 101).is_none(),
            "shifted line should miss (wrong hash at old index)"
        );
        // The original index 0 hasn't shifted.
        assert!(cache.get(0, 100).is_some());
    }

    // ── prune ─────────────────────────────────────────────────────

    #[test]
    fn prune_removes_entries_outside_range() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));

        for i in 0..200 {
            cache.insert(i, i as u64, test_galley());
        }

        // Visible range 50..60, margin 10 → keep lines 40..70
        cache.prune(50, 60, 10);

        assert!(cache.get(39, 39).is_none(), "line below margin removed");
        assert!(cache.get(40, 40).is_some(), "line at lower margin kept");
        assert!(cache.get(55, 55).is_some(), "visible line kept");
        assert!(cache.get(70, 70).is_some(), "line at upper margin kept");
        assert!(cache.get(71, 71).is_none(), "line above margin removed");
    }

    #[test]
    fn prune_handles_start_of_file() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));

        for i in 0..100 {
            cache.insert(i, i as u64, test_galley());
        }

        // Visible range 0..5, margin 50 → keep lines 0..55
        cache.prune(0, 5, 50);

        assert!(cache.get(0, 0).is_some(), "first line kept");
        assert!(cache.get(55, 55).is_some(), "upper margin line kept");
        assert!(cache.get(56, 56).is_none(), "line past margin removed");
    }

    #[test]
    fn prune_with_zero_margin() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));

        for i in 0..10 {
            cache.insert(i, i as u64, test_galley());
        }

        cache.prune(3, 5, 0);

        assert!(cache.get(2, 2).is_none());
        assert!(cache.get(3, 3).is_some());
        assert!(cache.get(5, 5).is_some());
        assert!(cache.get(6, 6).is_none());
    }

    #[test]
    fn prune_on_empty_cache_is_noop() {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
        cache.prune(0, 10, 50); // should not panic
    }

    // ── widest_row ────────────────────────────────────────────────

    const WIDEST: f32 = 120.0;

    fn cache_with_widest_row() -> RenderCache {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
        cache.validate_badge_mode(false);
        cache.insert(0, 42, test_galley());
        cache.merge_widest_row(1, WIDEST);
        cache
    }

    fn kept_width_is(cache: &RenderCache, width: f32) -> bool {
        cache
            .widest_row()
            .is_some_and(|kept| (kept - width).abs() < f32::EPSILON)
    }

    #[test]
    fn merge_widest_row_keeps_the_larger_width_within_one_version() {
        let mut cache = RenderCache::new();

        let first = cache.merge_widest_row(1, 10.0);
        let narrower = cache.merge_widest_row(1, 5.0);

        assert_eq!((first, narrower), (true, false));
        assert!(kept_width_is(&cache, 10.0));
    }

    #[test]
    fn merge_widest_row_replaces_the_width_on_a_new_content_version() {
        let mut cache = RenderCache::new();
        cache.merge_widest_row(1, 10.0);

        let changed = cache.merge_widest_row(2, 5.0);

        assert!(changed);
        assert!(kept_width_is(&cache, 5.0));
    }

    #[test]
    fn validate_with_unchanged_settings_keeps_the_widest_row() {
        let mut cache = cache_with_widest_row();

        cache.validate(2, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
        cache.validate_badge_mode(false);

        assert!(kept_width_is(&cache, WIDEST));
        assert!(cache.get(0, 42).is_some());
    }

    #[test]
    fn validate_font_size_change_clears_the_widest_row() {
        let mut cache = cache_with_widest_row();

        cache.validate(1, 16.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));

        assert_eq!(cache.widest_row(), None);
    }

    #[test]
    fn validate_line_height_change_clears_the_widest_row() {
        let mut cache = cache_with_widest_row();

        cache.validate(1, 14.0, 22.4, SyntaxThemeHash(0), SyntaxNameHash(0));

        assert_eq!(cache.widest_row(), None);
    }

    #[test]
    fn validate_syntax_theme_change_clears_the_widest_row() {
        let mut cache = cache_with_widest_row();

        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(7), SyntaxNameHash(0));

        assert_eq!(cache.widest_row(), None);
    }

    #[test]
    fn validate_syntax_name_change_clears_the_widest_row() {
        let mut cache = cache_with_widest_row();

        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(7));

        assert_eq!(cache.widest_row(), None);
    }

    #[test]
    fn validate_badge_mode_change_clears_the_rows_and_the_widest_row_both_ways() {
        let mut cache = cache_with_widest_row();

        cache.validate_badge_mode(true);
        let after_on = (cache.widest_row(), cache.get(0, 42).is_none());
        cache.insert(0, 42, test_galley());
        cache.merge_widest_row(1, WIDEST);
        cache.validate_badge_mode(false);
        let after_off = (cache.widest_row(), cache.get(0, 42).is_none());

        assert_eq!(after_on, (None, true));
        assert_eq!(after_off, (None, true));
    }

    // ── badge rows ────────────────────────────────────────────────

    const CELL: f32 = 8.0;

    fn fingerprint(content_version: u64) -> RowFingerprint {
        RowFingerprint {
            content_version,
            char_start: 0,
            char_end: 2,
        }
    }

    fn badge_cells() -> Arc<Vec<f32>> {
        Arc::new(vec![0.0, CELL, 2.0 * CELL])
    }

    fn cache_with_badge_row(cells: &Arc<Vec<f32>>) -> RenderCache {
        let mut cache = RenderCache::new();
        cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
        cache.validate_badge_mode(true);
        cache.insert_badge_row(0, fingerprint(1), CELL, Arc::clone(cells));
        cache
    }

    #[test]
    fn badge_row_is_returned_only_for_the_fingerprint_and_cell_width_it_was_kept_for() {
        let cells = badge_cells();
        let cache = cache_with_badge_row(&cells);

        let kept = cache.get_badge_row(0, fingerprint(1), CELL);
        let misses = [
            cache.get_badge_row(0, fingerprint(2), CELL),
            cache.get_badge_row(0, fingerprint(1), CELL + 0.5),
            cache.get_badge_row(1, fingerprint(1), CELL),
        ];

        assert!(kept.is_some_and(|kept| Arc::ptr_eq(&kept, &cells)));
        assert!(misses.iter().all(Option::is_none));
    }

    #[test]
    fn every_clear_trigger_drops_the_badge_rows() {
        let cells = badge_cells();
        let triggers: [fn(&mut RenderCache); 5] = [
            |cache| cache.validate(1, 16.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0)),
            |cache| cache.validate(1, 14.0, 22.4, SyntaxThemeHash(0), SyntaxNameHash(0)),
            |cache| cache.validate(1, 14.0, 19.6, SyntaxThemeHash(7), SyntaxNameHash(0)),
            |cache| cache.validate(1, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(7)),
            |cache| cache.validate_badge_mode(false),
        ];

        let kept = triggers.map(|trigger| {
            let mut cache = cache_with_badge_row(&cells);
            trigger(&mut cache);
            cache.get_badge_row(0, fingerprint(1), CELL).is_some()
        });

        assert_eq!(kept, [false; 5]);
    }

    #[test]
    fn validate_with_unchanged_settings_keeps_the_badge_rows() {
        let mut cache = cache_with_badge_row(&badge_cells());

        cache.validate(2, 14.0, 19.6, SyntaxThemeHash(0), SyntaxNameHash(0));
        cache.validate_badge_mode(true);

        assert!(cache.get_badge_row(0, fingerprint(1), CELL).is_some());
    }

    #[test]
    fn prune_drops_badge_rows_outside_the_range() {
        let cells = badge_cells();
        let mut cache = RenderCache::new();
        cache.insert_badge_row(39, fingerprint(1), CELL, Arc::clone(&cells));
        cache.insert_badge_row(40, fingerprint(1), CELL, Arc::clone(&cells));
        cache.insert_badge_row(70, fingerprint(1), CELL, Arc::clone(&cells));
        cache.insert_badge_row(71, fingerprint(1), CELL, Arc::clone(&cells));

        cache.prune(50, 60, 10);

        let kept = [39, 40, 70, 71].map(|line_idx| {
            cache
                .get_badge_row(line_idx, fingerprint(1), CELL)
                .is_some()
        });
        assert_eq!(kept, [false, true, true, false]);
    }
}
