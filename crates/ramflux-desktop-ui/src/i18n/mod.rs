// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Interface strings and locale-aware labels.
//!
//! Every user-facing string comes from the catalogues in `locales/`, one
//! flat JSON file per locale (`en.json` is the source). Code and comments
//! never contain translated text; keys describe stable intent. The build
//! compiles the catalogues into static tables and fails when a key written
//! in the code is missing from the English catalogue (`build.rs`).
//!
//! - [`locale`]: the shipped locales, system-tag resolution, the fallback
//!   chain (locale, language, English) and the current locale.
//! - [`plural`]: CLDR plural categories for every shipped language.
//! - [`bidi`]: isolation of untrusted text, left-to-right identifiers and
//!   the direction of a message.
//! - [`pseudo`]: the long and right-to-left pseudo-locales.
//! - [`format`]: dates, times, relative times, numbers, sizes and list
//!   joins in the patterns of the current locale.
//! - [`labels`]: names of contract enums (lifecycle, risk, roles, states).
//!
//! A message whose text depends on a count is a plural message: its key
//! has one child per CLDR plural category its language uses (`one`, `few`,
//! `other`, …), and [`tr_args`] picks the child for the `count` argument (or
//! `total`). A locale serves a plural message only when it has every
//! category its language needs; otherwise the next locale of the chain
//! serves it whole. Count arguments are formatted as numbers of the locale.
//! Every other argument is isolated when the interface reads right to left
//! or the argument holds right-to-left text or directional controls.

pub mod bidi;
mod catalog;
pub mod format;
pub mod labels;
pub mod locale;
pub mod plural;
pub mod pseudo;

use std::borrow::Cow;

use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::{App, AppContext as _, Context, Entity, Global, SharedString, Subscription, Window};
use ramflux_desktop_core::{EffectFailure, Store};
use ramflux_desktop_navigation::direction;

pub use format::{
    bytes, clause, clauses, date_time, day_label, join, join_all, labeled, list, number, offset,
    percent, relative, same_day, sentences, size, time_of_day,
};
pub use labels::*;
pub use locale::Locale;

/// Locale used when nothing else is selected and the system's language is
/// not known (tests, screenshots).
pub const DEFAULT_LOCALE: &str = "zh-CN";

/// Every locale this build lets the user pick, in picker order (the
/// pseudo-locales only in developer builds).
pub fn locales() -> impl Iterator<Item = &'static Locale> {
    locale::selectable()
}

/// The shipped locale serving a language tag (`zh-Hans-CN`, `en_US.UTF-8`).
pub fn resolve_locale(tag: &str) -> &'static str {
    locale::resolve(tag).tag
}

/// The shipped locale serving the operating system's preferred language.
pub fn system_locale() -> &'static str {
    sys_locale::get_locale().as_deref().map_or(locale::SOURCE, resolve_locale)
}

/// The text of `key` in catalogue `tag`: for a count, the plural form when
/// `tag` has every category of its language (else the plain key).
fn in_catalogue(tag: &str, key: &str, count: Option<u64>) -> Option<&'static str> {
    serve(tag, key, count, catalog::get)
}

/// [`in_catalogue`] over any lookup `get(tag, key)`, so the plural rule can
/// be checked against a deliberately incomplete catalogue.
fn serve(
    tag: &str,
    key: &str,
    count: Option<u64>,
    get: impl Fn(&str, &str) -> Option<&'static str>,
) -> Option<&'static str> {
    let form = |category: plural::Category| get(tag, &format!("{key}.{}", category.name()));
    let plural = count.and_then(|n| {
        let complete = plural::categories(tag).iter().all(|c| form(*c).is_some());
        complete.then(|| form(plural::category(tag, n))).flatten()
    });
    match count {
        Some(_) => plural.or_else(|| get(tag, key)),
        None => get(tag, key).or_else(|| form(plural::Category::Other)),
    }
}

/// The text of `key` in the current locale or the first locale of its
/// fallback chain that has it, as the current locale shows it.
fn resolve(key: &str, count: Option<u64>) -> Option<Cow<'static, str>> {
    let current = locale::current();
    let text = locale::chain(current).into_iter().find_map(|tag| in_catalogue(tag, key, count))?;
    Some(match current.pseudo {
        Some(pseudo) => Cow::Owned(pseudo::transform(pseudo, key, text)),
        None => Cow::Borrowed(text),
    })
}

/// Looks up a translated string for the current locale. A key no catalogue
/// has (a bug the catalogue checks catch) shows as itself.
pub fn tr(key: &str) -> SharedString {
    match resolve(key, None) {
        Some(Cow::Borrowed(text)) => SharedString::new_static(text),
        Some(Cow::Owned(text)) => SharedString::from(text),
        None => SharedString::from(key.to_owned()),
    }
}

/// Arguments that are counts: formatted as numbers of the locale.
const COUNT_ARGS: [&str; 4] = ["count", "total", "done", "bad"];

/// Looks up a translated string and substitutes `%{name}` placeholders.
///
/// When `key` is a plural message, the child for the `count` argument (else
/// `total`) is used. Count arguments that are whole numbers are written as
/// numbers of the current locale; other arguments are isolated where their
/// direction could reorder the message (see [`bidi::argument`]).
pub fn tr_args(key: &str, args: &[(&str, &str)]) -> SharedString {
    let operand = ["count", "total"]
        .iter()
        .find_map(|name| args.iter().find(|(n, _)| n == name))
        .and_then(|(_, value)| parse_count(value));
    let mut text = resolve(key, operand).map_or_else(|| key.to_owned(), Cow::into_owned);
    let interface = direction::layout_direction();
    for (name, value) in args {
        let placeholder = format!("%{{{name}}}");
        if !text.contains(&placeholder) {
            continue;
        }
        let count = COUNT_ARGS.contains(name).then(|| parse_count(value)).flatten();
        let value = count.map_or_else(|| (*value).to_owned(), format::number);
        text = text.replace(&placeholder, &bidi::argument(&value, interface));
    }
    SharedString::from(text)
}

/// A count argument as a number: plain digits, or digits already grouped
/// with the locale's separator.
fn parse_count(value: &str) -> Option<u64> {
    let group = tr("format.number.group");
    let digits =
        if group.is_empty() { value.to_owned() } else { value.replace(group.as_ref(), "") };
    digits.parse::<u64>().ok()
}

/// A plural message for `n`, with `n` as its `count` argument.
pub fn tr_count(key: &str, n: u64) -> SharedString {
    tr_args(key, &[("count", &n.to_string())])
}

/// The current locale's tag.
pub fn locale() -> String {
    locale::current().tag.to_owned()
}

/// The current locale.
pub fn current_locale() -> &'static Locale {
    locale::current()
}

/// Makes `tag` the current locale without telling any view: the layout
/// direction and GPUI Kit's own strings follow. For startup and tests;
/// a running interface uses [`select_locale`].
pub fn set_locale(tag: &str) {
    let locale = locale::set_current(tag);
    direction::set_layout_direction(locale.direction);
    ramflux_desktop_navigation::scale::set_cjk_interface(crate::assets::cjk_interface(locale.tag));
    gpui_kit::component::set_locale(locale.kit);
}

/// Marks a locale switch: views observe it to translate again what they
/// keep between frames (input placeholders, table headers, cached reasons).
struct LocaleSwitch;

impl Global for LocaleSwitch {}

/// Selects a locale, tells the views keeping translated state, and redraws
/// every window. The switch applies at once; no restart is needed.
pub fn select_locale(locale: &str, cx: &mut App) {
    set_locale(locale);
    crate::preferences::sync_with_active_locale(locale::current().tag, cx);
    cx.set_global(LocaleSwitch);
    cx.refresh_windows();
}

/// Calls `f` on the view after every locale switch.
pub fn observe_locale<T: 'static>(
    window: &Window,
    cx: &mut Context<T>,
    f: impl FnMut(&mut T, &mut Window, &mut Context<T>) + 'static,
) -> Subscription {
    cx.observe_global_in::<LocaleSwitch>(window, f)
}

/// Calls `f` on the view after every locale switch, for views that need no
/// window to translate again.
pub fn on_locale_switch<T: 'static>(
    cx: &mut Context<T>,
    f: impl FnMut(&mut T, &mut Context<T>) + 'static,
) -> Subscription {
    cx.observe_global::<LocaleSwitch>(f)
}

/// A text input whose placeholder is the translation of `key`, translated
/// again after every locale switch for as long as the input lives.
/// `configure` sets everything else (masking, a starting value).
pub fn localized_input(
    key: &'static str,
    window: &mut Window,
    cx: &mut App,
    configure: impl FnOnce(InputState) -> InputState,
) -> Entity<InputState> {
    cx.new(|cx| {
        observe_locale(window, cx, move |input: &mut InputState, window, cx| {
            input.set_placeholder(tr(key), window, cx);
        })
        .detach();
        configure(InputState::new(window, cx).placeholder(tr(key)))
    })
}

/// A multiline textarea whose placeholder is the translation of `key`,
/// updated automatically across every locale switch.
pub fn localized_textarea(
    key: &'static str,
    window: &mut Window,
    cx: &mut App,
    configure: impl FnOnce(TextareaState) -> TextareaState,
) -> Entity<TextareaState> {
    cx.new(|cx| {
        observe_locale(window, cx, move |input: &mut TextareaState, window, cx| {
            input.set_placeholder(tr(key), window, cx);
        })
        .detach();
        configure(TextareaState::new(window, cx).placeholder(tr(key)))
    })
}

/// Why `method` is unavailable on the attached backend, translated, or
/// `None` when it is available. Backend reasons are locale keys.
pub fn unsupported(store: &Store, method: &str) -> Option<SharedString> {
    store.unsupported_reason(method).map(backend_text)
}

/// What a refused username lookup or change says, by the directory's typed
/// code: a retry delay when the directory gave one, the unreachable state
/// for a directory that cannot be used now, else a generic sentence (the
/// code is never shown).
pub fn username_refusal(code: &str, retry_after_ms: Option<u64>) -> SharedString {
    match (code, retry_after_ms) {
        ("rate_limited" | "capacity", Some(ms)) => {
            let seconds = ms.div_ceil(1_000).max(1).to_string();
            tr_args("username.error.retry", &[("seconds", &seconds)])
        }
        ("directory_unavailable", _) => tr("settings.account.username_unavailable"),
        ("home_profile_stale", _) => tr("backend.contact.home_profile_stale"),
        ("home_profile_missing", _) => tr("backend.contact.no_home_node"),
        ("home_insecure_transport", _) => tr("backend.contact.home_insecure_transport"),
        ("transport" | "timeout", _) => tr("username.error.unreachable"),
        _ => tr("username.error.other"),
    }
}

fn is_catalogue_key(key: &str) -> bool {
    key.contains('.')
        && !key.contains(char::is_whitespace)
        && in_catalogue(locale::SOURCE, key, None).is_some()
}

/// A backend reason or message: translated when it is a locale key
/// (`backend.*` or another known catalogue key) or a typed code the desktop
/// knows. Any other text (a daemon or transport message) is never shown as
/// written: the user reads the generic sentence. This runs while views render,
/// so it logs nothing; the text went to the app log once, where the failure
/// entered the store ([`log_unmapped`]). A key may be followed by one space
/// and a JSON object of string arguments, substituted into the translation
/// (`backend.failure.partial {"done":"1","total":"2",…}`).
pub fn backend_text(text: &str) -> SharedString {
    let key_part = text.split_once(' ').map_or(text, |(k, _)| k);
    if !text.starts_with("backend.") && !is_catalogue_key(key_part) {
        return known_code(text).unwrap_or_else(|| tr("backend.failure.generic"));
    }
    let Some((key, args)) = text.split_once(' ') else { return tr(text) };
    let Ok(serde_json::Value::Object(args)) = serde_json::from_str::<serde_json::Value>(args)
    else {
        return tr("backend.failure.generic");
    };
    // An argument is a key to translate or the text it carries (a name).
    let args: Vec<(&str, String)> = args
        .iter()
        .map(|(name, value)| {
            let value = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
            let nested_key = value.split_once(' ').map_or(value.as_str(), |(k, _)| k);
            let value = if value.starts_with("backend.") || is_catalogue_key(nested_key) {
                backend_text(&value).to_string()
            } else {
                value
            };
            (name.as_str(), value)
        })
        .collect();
    let borrowed: Vec<(&str, &str)> = args.iter().map(|(n, v)| (*n, v.as_str())).collect();
    tr_args(key, &borrowed)
}

/// The sentence for a typed failure code the desktop knows, or `None`.
/// A code may carry its message after a colon (`code: message`): only the
/// code is read.
/// How many distinct unmapped texts [`log_unmapped`] remembers before it
/// starts afresh.
const LOGGED_TEXTS: usize = 256;

/// Writes a failure text that [`backend_text`] shows as the generic sentence
/// to the app log, once per distinct text: called where a failure enters the
/// store, never from a render path. Only a hash of each logged text is kept.
pub fn log_unmapped(text: &str) {
    use std::hash::{Hash as _, Hasher as _};
    let key_part = text.split_once(' ').map_or(text, |(k, _)| k);
    if text.is_empty()
        || text.starts_with("backend.")
        || is_catalogue_key(key_part)
        || known_code(text).is_some()
    {
        return;
    }
    // The store is applied on the UI thread: no lock is needed.
    thread_local! {
        static LOGGED: std::cell::RefCell<std::collections::HashSet<u64>> =
            std::cell::RefCell::new(std::collections::HashSet::new());
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    let digest = hasher.finish();
    let first = LOGGED.with(|logged| {
        let mut seen = logged.borrow_mut();
        if seen.len() >= LOGGED_TEXTS {
            seen.clear();
        }
        seen.insert(digest)
    });
    if first {
        ramflux_desktop_sdk::local::app_log::warn(&format!("unmapped failure text: {text}"));
    }
}

fn known_code(text: &str) -> Option<SharedString> {
    let code = text.split_once(':').map_or(text, |(code, _)| code).trim();
    match code {
        "directory_unavailable" | "UsernameDirectoryRefused" => {
            return Some(tr("settings.account.username_unavailable"));
        }
        "unsupported" => return Some(tr("backend.failure.unsupported")),
        "transport" | "transport error" | "timeout" | "unreachable" => {
            return Some(tr("backend.failure.network"));
        }
        "send_cost_required" | "send_cost_rejected" => {
            return Some(tr("backend.open.send_cost"));
        }
        "account_busy" => return Some(tr("backend.call.account_busy")),
        "NoNodeSelected" => return Some(tr("backend.failure.no_node_selected")),
        "NetworkingPending" => return Some(tr("backend.failure.networking_pending")),
        "CustodySetupFailed" => return Some(tr("backend.failure.custody_setup_failed")),
        "PrimaryRequired" => return Some(tr("pairing.error.primary_required")),
        "approval_expired" => return Some(tr("backend.failure.approval_expired")),
        "approval_not_found" | "approval_unknown" => {
            return Some(tr("backend.failure.approval_not_found"));
        }
        "approval_already_decided"
        | "approval_decided"
        | "not_pending"
        | "InboundPending"
        | "inbound_pending" => {
            return Some(tr("backend.failure.approval_already_decided"));
        }
        "StaleDecision" | "presence_required" | "PresenceRequired" => {
            return Some(tr("backend.failure.stale_decision"));
        }
        "HumanDecisionPending" => return Some(tr("backend.failure.human_decision_pending")),
        "home_profile_stale" => return Some(tr("backend.contact.home_profile_stale")),
        "home_profile_missing" => return Some(tr("backend.contact.no_home_node")),
        "home_insecure_transport" => return Some(tr("backend.contact.home_insecure_transport")),
        "ContactRequestPending" | "contact_request_pending" => {
            return Some(tr("backend.open.reach_closed"));
        }
        "peer_upgrade_required" | "PeerUpgradeRequired" => {
            return Some(tr("backend.media.peer_upgrade"));
        }
        "conversation absent"
        | "unknown conversation"
        | "ConversationAbsent"
        | "UnknownConversation"
        | "unknown_principal"
        | "target_not_found" => {
            return Some(tr("backend.gap.no_route"));
        }
        "account_command_backpressure" | "AccountCommandBackpressure" | "[redacted]" => {
            return Some(tr("group.error.rate_limited"));
        }
        "aura_unready"
        | "aura_offline"
        | "host_not_running"
        | "models_unready"
        | "models_not_ready"
        | "aura_unavailable"
        | "voice_host_unavailable"
        | "aura_startup_failed"
        | "aura_startup_timeout"
        | "aura_timeout"
        | "aura_protocol_error"
        | "aura_session_closed"
        | "socket_untrusted" => {
            return Some(tr("backend.aura.unready"));
        }
        "aura_missing" => {
            return Some(tr("backend.aura.unsupported"));
        }
        "translation_unavailable" | "translation_refused" => {
            return Some(tr("backend.call.translation_refused"));
        }
        _ => {}
    }
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("transport error:") || lower.contains("transport error") {
        return Some(tr("backend.failure.network"));
    }
    if lower.contains("approval_expired") || lower.contains("approval expired") {
        return Some(tr("backend.failure.approval_expired"));
    }
    if lower.contains("approval_not_found")
        || lower.contains("approval_unknown")
        || lower.contains("approval not found")
    {
        return Some(tr("backend.failure.approval_not_found"));
    }
    if lower.contains("approval_already_decided")
        || lower.contains("approval_decided")
        || lower.contains("already decided")
        || lower.contains("not_pending")
        || lower.contains("not pending")
        || lower.contains("inboundpending")
        || lower.contains("inbound_pending")
    {
        return Some(tr("backend.failure.approval_already_decided"));
    }
    if lower.contains("generated inner validation") || lower.contains("malformed message encoding")
    {
        return Some(tr("backend.failure.unsupported"));
    }
    if lower.contains("staledecision") || lower.contains("stale decision") {
        return Some(tr("backend.failure.stale_decision"));
    }
    if lower.contains("humandecisionpending") || lower.contains("human decision pending") {
        return Some(tr("backend.failure.human_decision_pending"));
    }
    if lower.contains("primaryrequired") {
        return Some(tr("pairing.error.primary_required"));
    }
    if lower.contains("no node selected") || lower.contains("nonodeselected") {
        return Some(tr("backend.failure.no_node_selected"));
    }
    if lower.contains("born-v3 network registration is pending")
        || lower.contains("network registration is pending")
        || lower.contains("networkingpending")
    {
        return Some(tr("backend.failure.networking_pending"));
    }
    if lower.contains("did not finish setup")
        || lower.contains("reservation is latched")
        || lower.contains("custodysetupfailed")
    {
        return Some(tr("backend.failure.custody_setup_failed"));
    }
    if lower.contains("voice call: account busy") || lower.contains("account busy") {
        return Some(tr("backend.call.account_busy"));
    }
    if lower.contains("voice transport is not open") {
        return Some(tr("backend.call.media"));
    }
    if lower.contains("send_cost_required") || lower.contains("send_cost_rejected") {
        return Some(tr("backend.open.send_cost"));
    }
    if lower.contains("reach_closed") {
        return Some(tr("backend.open.reach_closed"));
    }
    if lower.contains("recipient_blocked") {
        return Some(tr("backend.open.recipient_blocked"));
    }
    if lower.contains("home_profile_stale") {
        return Some(tr("backend.contact.home_profile_stale"));
    }
    if lower.contains("contactrequestpending") || lower.contains("contact_request_pending") {
        return Some(tr("backend.open.reach_closed"));
    }
    if lower.contains("peer_upgrade_required") {
        return Some(tr("backend.media.peer_upgrade"));
    }
    if lower.contains("presence_required") {
        return Some(tr("backend.failure.stale_decision"));
    }
    if lower.contains("conversation absent")
        || lower.contains("unknown conversation")
        || lower.contains("unknown_principal")
        || lower.contains("target_not_found")
    {
        return Some(tr("backend.gap.no_route"));
    }
    if lower.contains("account_command_backpressure") || lower == "[redacted]" {
        return Some(tr("group.error.rate_limited"));
    }
    if lower.contains("rfa-voice-host")
        || lower.contains("aura_offline")
        || lower.contains("host_not_running")
        || lower.contains("models_not_ready")
        || lower.contains("models_unready")
        || lower.contains("voice_host_unavailable")
    {
        return Some(tr("backend.aura.unready"));
    }
    None
}

/// What a failed request was about, in words (never the method name): the
/// family of the method (`call.answer` is a call), or a generic word.
pub fn action_name(method: &str) -> SharedString {
    tr(&format!("backend.failure.action.{}", action_family(method)))
}

/// The locale family of `method`'s action word (`other` for an unknown one).
pub(crate) fn action_family(method: &str) -> &'static str {
    match method.split_once('.').map_or(method, |(family, _)| family) {
        "restore" | "backup" => "backup",
        "context" | "conversation" => "conversation",
        "send_message" | "message" => "message",
        "account" => "account",
        "call" => "call",
        "contact" => "contact",
        "device" => "device",
        "grant" => "grant",
        "agent" if method.starts_with("agent.approval.") => "grant",
        "group" | "mls_group" => "group",
        "handoff" => "handoff",
        "node" => "node",
        "object" => "object",
        "surface" => "surface",
        "task" => "task",
        _ => "other",
    }
}

/// One failed effect for the status strip: the action in words, then the
/// reason. When the reason is itself about that kind of object (the key
/// `backend.contact.…` for a contact action), the action word would only
/// repeat it ("Contact: Contact requests can't be handled…"), so the reason
/// stands alone.
pub fn failure(failure: &EffectFailure) -> SharedString {
    let key_part = failure.message.split_once(' ').map_or(failure.message.as_str(), |(k, _)| k);
    let reason = if failure.message.starts_with("backend.") || is_catalogue_key(key_part) {
        backend_text(&failure.message)
    } else if let Some(mapped) = known_code(&failure.message) {
        mapped
    } else if let ramflux_desktop_core::FailureCode::Daemon(code) = &failure.code
        && let Some(mapped) = known_code(code)
    {
        mapped
    } else {
        tr("backend.failure.generic")
    };
    let family = action_family(&failure.method);
    let names_the_object = failure
        .message
        .strip_prefix("backend.")
        .and_then(|rest| rest.strip_prefix(family))
        .is_some_and(|rest| rest.starts_with('.'));
    if names_the_object {
        return reason;
    }
    tr_args(
        "backend.failure.value",
        &[("action", &action_name(&failure.method)), ("reason", &reason)],
    )
}

/// What a catalogue holds, for the coverage report and the checks.
pub mod coverage {
    /// Every key of the source catalogue that has text, sorted.
    pub fn source_keys() -> Vec<&'static str> {
        super::catalog::entries(super::locale::SOURCE).iter().map(|(key, _)| *key).collect()
    }

    /// The translated keys of catalogue `tag`, sorted.
    pub fn translated(tag: &str) -> Vec<&'static str> {
        super::catalog::entries(tag).iter().map(|(key, _)| *key).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_catalogue_serves_a_plural_message_only_with_every_category() {
        let key = "sections.groups.members";
        assert_eq!(in_catalogue("en", key, Some(1)), Some("%{count} member"));
        assert_eq!(in_catalogue("en", key, Some(0)), Some("%{count} members"));
        assert_eq!(in_catalogue("en", key, None), Some("%{count} members"), "no count: `other`");
        let chinese = in_catalogue("zh-CN", key, Some(1));
        assert!(chinese.is_some() && chinese == in_catalogue("zh-CN", key, Some(7)));
        // Not translated yet: the next locale of the chain serves it.
        assert_eq!(in_catalogue("ru", key, Some(3)), None);
        assert_eq!(in_catalogue("ru", "common.cancel", None), None);
        assert_eq!(in_catalogue("en", "no.such.key", None), None);
        // A complete Arabic catalogue serves each of its six categories.
        assert_eq!(in_catalogue("ar", key, Some(2)), Some("عضوان"));
    }

    #[test]
    fn an_incomplete_plural_set_is_not_served() {
        let get = |missing: Option<&'static str>| {
            move |_: &str, k: &str| -> Option<&'static str> {
                let name = k.strip_prefix("p.")?;
                (Some(name) != missing).then_some(match name {
                    "zero" => "zero",
                    "one" => "one",
                    "two" => "two",
                    "few" => "few",
                    "many" => "many",
                    "other" => "other",
                    _ => return None,
                })
            }
        };
        // Arabic needs all six categories: the full set serves the count's form.
        assert_eq!(serve("ar", "p", Some(2), get(None)), Some("two"));
        assert_eq!(serve("ar", "p", Some(3), get(None)), Some("few"));
        // With `two` missing, no plural form is served for any count, even
        // one that falls into a present category; the plain key is absent too.
        assert_eq!(serve("ar", "p", Some(2), get(Some("two"))), None);
        assert_eq!(serve("ar", "p", Some(3), get(Some("two"))), None);
        // Without a count the `other` form still serves.
        assert_eq!(serve("ar", "p", None, get(Some("two"))), Some("other"));
    }

    #[test]
    fn locale_data_is_set_where_it_differs_from_english() {
        assert_eq!(in_catalogue("de", "format.number.group", None), Some("."));
        assert_eq!(in_catalogue("hi", "format.number.group_sizes", None), Some("3,2"));
        assert_eq!(in_catalogue("tr", "format.percent", None), Some("%%{value}"));
    }

    #[test]
    fn known_code_maps_common_runtime_errors() {
        assert_eq!(
            known_code("transport error: connection reset by peer"),
            Some(tr("backend.failure.network"))
        );
        assert_eq!(
            known_code("local bus error: voice call: account busy"),
            Some(tr("backend.call.account_busy"))
        );
        assert_eq!(
            known_code("gateway session rejected: send_cost_required"),
            Some(tr("backend.open.send_cost"))
        );
        assert_eq!(
            known_code("gateway session rejected: reach_closed"),
            Some(tr("backend.open.reach_closed"))
        );
        assert_eq!(
            known_code("gateway session rejected: recipient_blocked"),
            Some(tr("backend.open.recipient_blocked"))
        );
        assert_eq!(known_code("NoNodeSelected"), Some(tr("backend.failure.no_node_selected")));
        assert_eq!(
            known_code("NoNodeSelected: no default node selected"),
            Some(tr("backend.failure.no_node_selected"))
        );
        assert_eq!(
            known_code("local bus error: no node selected"),
            Some(tr("backend.failure.no_node_selected"))
        );
        assert_eq!(known_code("NetworkingPending"), Some(tr("backend.failure.networking_pending")));
        assert_eq!(
            known_code("born-v3 network registration is pending; legacy proofs are forbidden"),
            Some(tr("backend.failure.networking_pending"))
        );
        assert_eq!(
            backend_text("born-v3 network registration is pending; legacy proofs are forbidden"),
            tr("backend.failure.networking_pending")
        );
        assert_eq!(backend_text("NoNodeSelected"), tr("backend.failure.no_node_selected"));
        assert_eq!(
            known_code("CustodySetupFailed"),
            Some(tr("backend.failure.custody_setup_failed"))
        );
        assert_eq!(
            known_code(
                "account acct-1 did not finish setup; its reservation is latched and cannot be unlocked"
            ),
            Some(tr("backend.failure.custody_setup_failed"))
        );
        assert_eq!(
            backend_text("CustodySetupFailed: did not finish setup"),
            tr("backend.failure.custody_setup_failed")
        );
        // Approval and task decision failure codes map to explicit localized messages.
        assert_eq!(known_code("approval_expired"), Some(tr("backend.failure.approval_expired")));
        assert_eq!(
            known_code("approval_not_found"),
            Some(tr("backend.failure.approval_not_found"))
        );
        assert_eq!(
            known_code("ValidationFailed: approval not found"),
            Some(tr("backend.failure.approval_not_found"))
        );
        assert_eq!(
            known_code("approval_already_decided"),
            Some(tr("backend.failure.approval_already_decided"))
        );
        assert_eq!(known_code("not_pending"), Some(tr("backend.failure.approval_already_decided")));
        assert_eq!(known_code("StaleDecision"), Some(tr("backend.failure.stale_decision")));
        assert_eq!(
            known_code("HumanDecisionPending"),
            Some(tr("backend.failure.human_decision_pending"))
        );
        let generic = tr("backend.failure.generic");
        for code in [
            "approval_expired",
            "approval_not_found",
            "approval not found",
            "approval_already_decided",
            "StaleDecision",
            "HumanDecisionPending",
            "not_pending",
        ] {
            assert_ne!(backend_text(code), generic, "{code} must not fall back to generic");
        }
        // EffectFailure also checks the typed daemon code when message text is opaque.
        let by_code = EffectFailure {
            method: ramflux_desktop_core::methods::GRANT_APPROVE.to_owned(),
            code: ramflux_desktop_core::FailureCode::Daemon("approval_expired".to_owned()),
            message: "opaque daemon wording".to_owned(),
            context_id: Some("c-1".to_owned()),
        };
        assert!(
            failure(&by_code).contains(tr("backend.failure.approval_expired").as_ref()),
            "daemon code maps cleanly even with opaque message text"
        );
        let non_backend_key = EffectFailure {
            method: "device.pair.begin".to_owned(),
            code: ramflux_desktop_core::FailureCode::Daemon("PrimaryRequired".to_owned()),
            message: "pairing.error.primary_required".to_owned(),
            context_id: None,
        };
        assert!(
            failure(&non_backend_key).contains(tr("pairing.error.primary_required").as_ref()),
            "non-backend catalogue keys must translate cleanly in EffectFailure status strip"
        );
        assert_eq!(
            backend_text("local bus error: generated inner validation: malformed message encoding"),
            tr("backend.failure.unsupported")
        );
        assert_eq!(backend_text("InboundPending"), tr("backend.failure.approval_already_decided"));
        assert_eq!(
            backend_text("local bus error: voice call: voice transport is not open"),
            tr("backend.call.media")
        );
        assert_eq!(known_code("some unknown internal error"), None);
    }
}
