// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Offline bundled sticker catalog (`STICKER-MEDIA-SPEC-01`) and local MRU recents.
//!
//! All 48 curated stickers (2 packs x 24 stickers) and their 192x192 inline
//! thumbnails are statically embedded at compile time from
//! `assets/stickers/manifest.json` so `cargo test`, `cargo run`, Linux
//! packages, and macOS `.app` bundles work 100% offline with zero filesystem
//! path dependencies.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use serde::Deserialize;

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/stickers_embedded.rs"));
}

/// Embedded JSON manifest of bundled sticker packs.
const MANIFEST_JSON: &str = include_str!("../assets/stickers/manifest.json");

/// Maximum number of recent stickers or emojis kept in local view state.
pub const MAX_RECENTS: usize = 16;

/// Pre-baked inline sticker thumbnail width in pixels.
pub const STICKER_THUMB_WIDTH: u32 = 192;

/// Pre-baked inline sticker thumbnail height in pixels.
pub const STICKER_THUMB_HEIGHT: u32 = 192;

/// Raw JSON schema for `assets/stickers/manifest.json`.
#[derive(Debug, Deserialize)]
struct RawManifest {
    schema_version: u32,
    packs: Vec<RawPack>,
}

#[derive(Debug, Deserialize)]
struct RawPack {
    id: String,
    license: String,
    source_repo: String,
    names: BTreeMap<String, String>,
    icon_id: String,
    stickers: Vec<RawSticker>,
}

#[derive(Debug, Deserialize)]
struct RawSticker {
    id: String,
    file: String,
    thumb: String,
    width: u32,
    height: u32,
    bytes: usize,
    thumb_bytes: usize,
    sha256: String,
    emoji: String,
    labels: BTreeMap<String, String>,
}

/// One curated sticker pack.
pub struct StickerPack {
    /// Stable pack identifier (`fluent3d`, `blobs`).
    pub id: String,
    /// Upstream license identifier (`MIT`, `Apache-2.0`).
    pub license: String,
    /// Upstream repository URL.
    pub source_repo: String,
    /// Localized pack display names (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`).
    pub names: BTreeMap<String, String>,
    /// Representative sticker id used for the pack selector icon.
    pub icon_id: String,
    /// Stickers in display order.
    pub stickers: Vec<StickerEntry>,
}

impl StickerPack {
    /// Localized pack display name for `locale`, falling back to language
    /// prefix, then English, then the pack id.
    #[must_use]
    pub fn name<'a>(&'a self, locale: &str) -> &'a str {
        resolve_localized(&self.names, locale, &self.id)
    }

    /// Representative sticker for the pack strip tab icon.
    #[must_use]
    pub fn icon_sticker(&self) -> Option<&StickerEntry> {
        self.stickers.iter().find(|s| s.id == self.icon_id).or_else(|| self.stickers.first())
    }
}

/// One curated static WebP sticker entry.
pub struct StickerEntry {
    /// Stable sticker identifier within its pack.
    pub id: String,
    /// Owning pack identifier.
    pub pack_id: String,
    /// Relative asset path to the 256x256 static WebP file.
    pub file: String,
    /// Relative asset path to the 192x192 static WebP inline thumbnail.
    pub thumb: String,
    /// Main pixel width (256).
    pub width: u32,
    /// Main pixel height (256).
    pub height: u32,
    /// Declared byte length of the main WebP file.
    pub declared_bytes: usize,
    /// Declared byte length of the thumbnail WebP file.
    pub declared_thumb_bytes: usize,
    /// SHA-256 hex digest recorded in the manifest.
    pub sha256: String,
    /// Associated Unicode emoji.
    pub emoji: String,
    /// Localized accessible labels (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`).
    pub labels: BTreeMap<String, String>,
    /// Embedded main 256x256 RGBA WebP bytes.
    payload: &'static [u8],
    /// Embedded 192x192 RGBA WebP thumbnail bytes.
    thumb_payload: &'static [u8],
    /// Lazily cached GPUI image for popover previews (uses the compact thumbnail).
    preview: OnceLock<Arc<gpui_kit::Image>>,
}

impl StickerEntry {
    /// Deterministic wire filename (`rf-sticker-<pack>-<id>.webp`).
    #[must_use]
    pub fn wire_file_name(&self) -> String {
        format!("rf-sticker-{}-{}.webp", self.pack_id, self.id)
    }

    /// Localized label for tooltips and accessibility.
    #[must_use]
    pub fn label<'a>(&'a self, locale: &str) -> &'a str {
        resolve_localized(&self.labels, locale, &self.id)
    }

    /// Raw static WebP payload bytes (256x256 RGBA).
    #[must_use]
    pub const fn bytes(&self) -> &'static [u8] {
        self.payload
    }

    /// Raw static WebP inline thumbnail bytes (192x192 RGBA, <= 16 KiB).
    #[must_use]
    pub const fn thumb_bytes(&self) -> &'static [u8] {
        self.thumb_payload
    }

    /// Cached GPUI image handle for rendering crisp transparent WebP previews.
    #[must_use]
    pub fn preview_image(&self) -> Arc<gpui_kit::Image> {
        self.preview
            .get_or_init(|| {
                Arc::new(gpui_kit::Image::from_bytes(
                    gpui_kit::ImageFormat::Webp,
                    self.thumb_payload.to_vec(),
                ))
            })
            .clone()
    }
}

/// Bundled offline sticker catalog loaded from `assets/stickers/manifest.json`.
pub struct StickerCatalog {
    /// Manifest schema version (1).
    pub schema_version: u32,
    packs: Vec<StickerPack>,
}

impl StickerCatalog {
    /// Returns the shared bundled sticker catalog, parsed once per process.
    #[must_use]
    pub fn bundled() -> &'static Self {
        static CATALOG: OnceLock<StickerCatalog> = OnceLock::new();
        CATALOG.get_or_init(Self::load_bundled)
    }

    fn load_bundled() -> Self {
        let Ok(raw) = serde_json::from_str::<RawManifest>(MANIFEST_JSON) else {
            return Self { schema_version: 0, packs: Vec::new() };
        };
        let packs = raw
            .packs
            .into_iter()
            .map(|pack| {
                let pack_id = pack.id.clone();
                let stickers = pack
                    .stickers
                    .into_iter()
                    .filter_map(|s| {
                        let payload = embedded::embedded_bytes(&s.file)?;
                        let thumb_payload = embedded::embedded_bytes(&s.thumb)?;
                        Some(StickerEntry {
                            id: s.id,
                            pack_id: pack_id.clone(),
                            file: s.file,
                            thumb: s.thumb,
                            width: s.width,
                            height: s.height,
                            declared_bytes: s.bytes,
                            declared_thumb_bytes: s.thumb_bytes,
                            sha256: s.sha256,
                            emoji: s.emoji,
                            labels: s.labels,
                            payload,
                            thumb_payload,
                            preview: OnceLock::new(),
                        })
                    })
                    .collect();
                StickerPack {
                    id: pack.id,
                    license: pack.license,
                    source_repo: pack.source_repo,
                    names: pack.names,
                    icon_id: pack.icon_id,
                    stickers,
                }
            })
            .collect();
        Self { schema_version: raw.schema_version, packs }
    }

    /// All bundled sticker packs in manifest order.
    #[must_use]
    pub fn packs(&self) -> &[StickerPack] {
        &self.packs
    }

    /// Looks up a pack by id.
    #[must_use]
    pub fn pack(&self, id: &str) -> Option<&StickerPack> {
        self.packs.iter().find(|p| p.id == id)
    }

    /// Looks up a sticker by `(pack_id, sticker_id)`.
    #[must_use]
    pub fn sticker(&self, pack_id: &str, sticker_id: &str) -> Option<&StickerEntry> {
        self.pack(pack_id)?.stickers.iter().find(|s| s.id == sticker_id)
    }

    /// Total number of bundled stickers across all packs.
    #[must_use]
    pub fn total_stickers(&self) -> usize {
        self.packs.iter().map(|p| p.stickers.len()).sum()
    }
}

/// Resolves a localized string from a manifest map (`exact -> zh-Hant/zh-Hans -> language prefix -> en -> fallback`).
fn resolve_localized<'a>(
    map: &'a BTreeMap<String, String>,
    locale: &str,
    fallback: &'a str,
) -> &'a str {
    if let Some(exact) = map.get(locale)
        && !exact.trim().is_empty()
    {
        return exact;
    }
    let normalized = locale.replace('_', "-");
    if let Some(exact) = map.get(&normalized)
        && !exact.trim().is_empty()
    {
        return exact;
    }
    if normalized.starts_with("zh-Hant")
        || normalized.starts_with("zh-TW")
        || normalized.starts_with("zh-HK")
    {
        if let Some(tw) = map.get("zh-TW") {
            return tw;
        }
    } else if normalized.starts_with("zh")
        && let Some(cn) = map.get("zh-CN")
    {
        return cn;
    }
    if let Some(lang) = normalized.split('-').next()
        && let Some(by_lang) = map.get(lang)
        && !by_lang.trim().is_empty()
    {
        return by_lang;
    }
    map.get("en").map(String::as_str).unwrap_or(fallback)
}

/// Bounded MRU list for recently used stickers or emojis (up to [`MAX_RECENTS`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecentList<T> {
    items: Vec<T>,
}

impl<T: PartialEq> RecentList<T> {
    /// Records `item` as the most recently used, deduplicating and capping at [`MAX_RECENTS`].
    pub fn record(&mut self, item: T) {
        if let Some(pos) = self.items.iter().position(|existing| existing == &item) {
            self.items.remove(pos);
        }
        self.items.insert(0, item);
        self.items.truncate(MAX_RECENTS);
    }

    /// Current items, most recent first.
    #[must_use]
    pub fn items(&self) -> &[T] {
        &self.items
    }

    /// Whether no recent items have been recorded yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_static_webp(bytes: &[u8]) -> bool {
        if bytes.len() < 21 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
            return false;
        }
        match &bytes[12..16] {
            b"VP8 " | b"VP8L" => true,
            b"VP8X" => bytes[20] & 0x02 == 0,
            _ => false,
        }
    }

    #[test]
    fn bundled_catalog_has_48_valid_static_webp_stickers_across_2_packs_and_6_locales() {
        let catalog = StickerCatalog::bundled();
        assert_eq!(catalog.schema_version, 1);
        assert_eq!(catalog.packs().len(), 2);
        assert_eq!(catalog.total_stickers(), 48);

        let beta_locales = ["en", "zh-CN", "zh-TW", "ja", "ko", "es"];
        let renderer = gpui_kit::SvgRenderer::new(Arc::new(crate::AppAssets));

        for pack in catalog.packs() {
            assert_eq!(pack.stickers.len(), 24, "pack {}", pack.id);
            assert!(pack.icon_sticker().is_some(), "pack {} icon", pack.id);
            for locale in beta_locales {
                assert!(
                    pack.names.get(locale).is_some_and(|n| !n.trim().is_empty()),
                    "pack {} missing name for {locale}",
                    pack.id
                );
                assert!(!pack.name(locale).trim().is_empty());
            }
            for sticker in &pack.stickers {
                assert_eq!(sticker.width, 256);
                assert_eq!(sticker.height, 256);
                assert!(
                    ramflux_desktop_core::is_sticker_filename(&sticker.wire_file_name()),
                    "invalid wire filename: {}",
                    sticker.wire_file_name()
                );
                let main_bytes = sticker.bytes();
                let thumb_bytes = sticker.thumb_bytes();
                assert_eq!(main_bytes.len(), sticker.declared_bytes, "{}", sticker.file);
                assert_eq!(thumb_bytes.len(), sticker.declared_thumb_bytes, "{}", sticker.thumb);
                assert!(
                    main_bytes.len() as u64 <= ramflux_desktop_core::STICKER_MAX_BYTES,
                    "{} exceeds 512 KiB",
                    sticker.file
                );
                assert!(
                    thumb_bytes.len() <= ramflux_desktop_core::STICKER_THUMB_MAX_BYTES,
                    "{} exceeds 16 KiB",
                    sticker.thumb
                );
                assert!(is_static_webp(main_bytes), "not static webp: {}", sticker.file);
                assert!(is_static_webp(thumb_bytes), "not static webp: {}", sticker.thumb);
                assert!(
                    ramflux_desktop_sdk::importer::received::thumbnail_drawable(
                        "image/webp",
                        thumb_bytes,
                        STICKER_THUMB_WIDTH,
                        STICKER_THUMB_HEIGHT,
                    ),
                    "thumbnail failed drawable guard: {}",
                    sticker.thumb
                );
                assert!(
                    sticker.preview_image().to_image_data(renderer.clone()).is_ok(),
                    "preview failed to decode: {}",
                    sticker.thumb
                );
                for locale in beta_locales {
                    assert!(
                        sticker.labels.get(locale).is_some_and(|l| !l.trim().is_empty()),
                        "{}/{} missing label for {locale}",
                        pack.id,
                        sticker.id
                    );
                    assert!(!sticker.label(locale).trim().is_empty());
                }
                assert_ne!(
                    sticker.label("zh-CN"),
                    sticker.label("en"),
                    "{}/{} should have localized zh-CN label",
                    pack.id,
                    sticker.id
                );
            }
        }
    }

    #[test]
    fn recent_list_deduplicates_moves_to_front_and_caps_at_16() {
        let mut recents = RecentList::default();
        assert!(recents.is_empty());
        for i in 0..20 {
            recents.record(("fluent3d".to_owned(), format!("s-{i}")));
        }
        assert_eq!(recents.items().len(), MAX_RECENTS);
        assert_eq!(recents.items()[0], ("fluent3d".to_owned(), "s-19".to_owned()));
        recents.record(("fluent3d".to_owned(), "s-10".to_owned()));
        assert_eq!(recents.items().len(), MAX_RECENTS);
        assert_eq!(recents.items()[0], ("fluent3d".to_owned(), "s-10".to_owned()));
    }
}
