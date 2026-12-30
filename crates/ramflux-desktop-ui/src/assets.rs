// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The window's asset source: GPUI Kit's default component icons plus the
//! few catalog icons the application uses beyond them (calls), embedded
//! one by one instead of the whole catalog.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(pub ExtraIcons, [
    Phone, PhoneCall, PhoneIncoming, PhoneOutgoing, PhoneMissed, PhoneOff, Mic, MicOff,
    Video, VideoOff,
    SignalHigh, SignalMedium, SignalLow, SignalZero,
    Cpu, Shield, ShieldAlert, Signature, User, UserPen, Users, UserX,
    MessagesSquare, Contact, SquareCheck,
    MessageSquare, UserPlus, ListChecks, ShieldCheck, Reply, Flag, Pencil,
    Paperclip, Clock, CheckCheck, ScrollText, FileCode,
    AtSign, Link, LockKeyhole, Trash, FaceSlightlySmiling, Sticker,
    Archive, ArchiveRestore,
]);

/// GPUI Kit's default icons and [`ExtraIcons`].
#[derive(Clone, Copy, Debug, Default)]
pub struct AppAssets;

/// The brand signature (design `RF / Signature`), drawn as a mask in the
/// text colour.
pub const SIGNATURE: &str = "brand/signature.svg";

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == SIGNATURE {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/brand/signature.svg"))));
        }
        match ExtraIcons.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = gpui_kit::assets::Assets.list(path)?;
        all.extend(ExtraIcons.list(path)?);
        Ok(all)
    }
}

/// The interface's Latin face (design token `rf-font-latin`).
pub const LATIN_FAMILY: &str = "Hanken Grotesk";

/// The interface's CJK face (design token `rf-font`).
pub const CJK_FAMILY: &str = "Noto Sans SC";

/// The interface font: Hanken Grotesk with Noto Sans SC for the glyphs it
/// lacks (CJK), at `weight`.
pub fn design_font(weight: gpui_kit::FontWeight) -> gpui_kit::Font {
    font(LATIN_FAMILY, CJK_FAMILY, weight)
}

fn font(family: &str, fallback: &str, weight: gpui_kit::FontWeight) -> gpui_kit::Font {
    gpui_kit::Font {
        family: family.to_owned().into(),
        features: gpui_kit::FontFeatures::default(),
        fallbacks: Some(gpui_kit::FontFallbacks::from_fonts(vec![fallback.to_owned()])),
        weight,
        style: gpui_kit::FontStyle::Normal,
    }
}

/// Whether an interface in `tag` is set in the CJK face
/// ([`ramflux_desktop_navigation::scale::text_font`]).
pub fn cjk_interface(tag: &str) -> bool {
    let language = tag.split(['-', '_']).next().unwrap_or(tag);
    matches!(language, "zh" | "ja" | "ko")
}

/// Registers the bundled design fonts with the text system: Hanken Grotesk
/// and Noto Sans SC (the official SC subset), each as static 400, 500 and
/// 600 faces instanced from the upstream variable fonts, so the design's
/// medium and semibold weights render, and JetBrains Mono (upstream file,
/// Regular) for short ids and fingerprints (all SIL OFL 1.1, see NOTICE). Call
/// it once before the first window opens; the bytes are linked only into
/// binaries that call it.
///
/// # Errors
/// A font file the platform's text system cannot read.
pub fn load_fonts(cx: &gpui_kit::App) -> Result<()> {
    cx.text_system().add_fonts(vec![
        Cow::Borrowed(include_bytes!("../assets/fonts/HankenGrotesk-Regular.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/HankenGrotesk-Medium.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/HankenGrotesk-SemiBold.ttf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/NotoSansSC-Regular.otf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/NotoSansSC-Medium.otf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/NotoSansSC-SemiBold.otf").as_slice()),
        Cow::Borrowed(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf").as_slice()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_languages_take_the_cjk_face() {
        for tag in ["zh-CN", "zh-TW", "ja", "ko-KR"] {
            assert!(cjk_interface(tag), "{tag}");
        }
        for tag in ["en", "en-XA", "ar-XB", "de-DE", "ru"] {
            assert!(!cjk_interface(tag), "{tag}");
        }
    }

    #[test]
    fn call_icons_and_default_icons_load() {
        use gpui_kit::assets::IconName as I;
        for icon in [
            I::Archive,
            I::ArchiveRestore,
            I::ArrowDown,
            I::ArrowLeft,
            I::ArrowUp,
            I::AtSign,
            I::Ban,
            I::Bell,
            I::Bot,
            I::Building2,
            I::Check,
            I::CheckCheck,
            I::ChevronDown,
            I::ChevronRight,
            I::CircleAlert,
            I::CircleCheck,
            I::CircleUser,
            I::CircleX,
            I::Clock,
            I::Close,
            I::Contact,
            I::Copy,
            I::Cpu,
            I::Dash,
            I::Ellipsis,
            I::Eye,
            I::EyeOff,
            I::FaceSlightlySmiling,
            I::File,
            I::FileCode,
            I::FileText,
            I::Flag,
            I::Folder,
            I::FolderOpen,
            I::Globe,
            I::HardDrive,
            I::Inbox,
            I::Info,
            I::LayoutDashboard,
            I::Link,
            I::ListChecks,
            I::LoaderCircle,
            I::LockKeyhole,
            I::MessageSquare,
            I::MessagesSquare,
            I::Mic,
            I::MicOff,
            I::Moon,
            I::Palette,
            I::Paperclip,
            I::Pause,
            I::Pencil,
            I::Phone,
            I::PhoneCall,
            I::PhoneIncoming,
            I::PhoneMissed,
            I::PhoneOff,
            I::PhoneOutgoing,
            I::Play,
            I::Plus,
            I::RefreshCw,
            I::Replace,
            I::Reply,
            I::RotateCw,
            I::ScrollText,
            I::Search,
            I::Settings,
            I::Shield,
            I::ShieldAlert,
            I::ShieldCheck,
            I::SignalHigh,
            I::SignalLow,
            I::SignalMedium,
            I::SignalZero,
            I::Signature,
            I::Square,
            I::SquareCheck,
            I::Star,
            I::StarOff,
            I::Sticker,
            I::Sun,
            I::ThumbsUp,
            I::Trash,
            I::TriangleAlert,
            I::Undo2,
            I::User,
            I::UserPen,
            I::UserPlus,
            I::UserX,
            I::Users,
            I::Video,
            I::VideoOff,
        ] {
            let path = icon.path();
            assert!(AppAssets.load(&path).ok().flatten().is_some(), "{path}");
        }
    }
}
