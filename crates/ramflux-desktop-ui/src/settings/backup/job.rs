// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! A job in the backup section: its progress while it runs (fetching
//! missing files, what it is working on, bytes and items, cancel until a
//! restore installs), the review of a checked backup before it is
//! installed (what it holds, its file check, and that it merges with the
//! account here, the newer item kept), and the result (counts, file size,
//! the file check, what was kept because it was newer here, per category,
//! or why it failed, with the explicit way past files that could not be
//! fetched).

use gpui_kit::TestSupportExt as _;
use gpui_kit::component::alert::Alert;
use gpui_kit::component::button::Button;
use gpui_kit::component::description_list::DescriptionList;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, Context, Role, SharedString, Window, div};
use ramflux_desktop_core::{
    AccountCodeProblem, AttachmentCheck, BackupFailure, BackupJob, BackupJobKind, BackupPhase,
    BackupProgress, LockState, check_account_code,
};
use ramflux_desktop_navigation::direction::h_flex;
use ramflux_desktop_navigation::scale::{space, text_secondary};

use super::text::{self, count};
use super::{BackupPanel, running};
use crate::i18n::{self, tr, tr_args};
use crate::style::DesignButton as _;

fn muted(text: SharedString, cx: &App) -> AnyElement {
    div()
        .text_size(text_secondary())
        .text_color(cx.theme().muted_foreground)
        .child(text)
        .into_any_element()
}

/// "1.2 GiB of 3.4 GiB · 5,120 of 13,983 items", as far as totals are known.
fn amounts(progress: &BackupProgress) -> SharedString {
    let bytes = progress.bytes_total.map(|total| {
        tr_args(
            "settings.backup.job.of",
            &[("done", &i18n::bytes(progress.bytes_done)), ("total", &i18n::bytes(total))],
        )
    });
    let items = progress.items_total.map(|total| {
        tr_args(
            "settings.backup.job.items",
            &[("done", &count(progress.items_done)), ("total", &count(total))],
        )
    });
    let parts: Vec<SharedString> = bytes.into_iter().chain(items).collect();
    i18n::join_all(&parts)
}

/// What a finished restore's file check says.
fn file_check_text(files: &AttachmentCheck) -> SharedString {
    if files.all_verified() {
        // Files recorded as unavailable at the source are noted below this
        // line, so the matched files are counted among the available ones.
        let key = if files.unavailable_at_source > 0 {
            "settings.backup.done.files_verified_available"
        } else {
            "settings.backup.done.files_verified"
        };
        tr_args(key, &[("count", &count(files.verified))])
    } else {
        let total = files.verified + files.mismatched + files.missing;
        let bad = files.mismatched + files.unapproved_missing();
        tr_args(
            "settings.backup.done.files_problem",
            &[("bad", &count(bad)), ("count", &count(total))],
        )
    }
}

/// A finished restore's file check: the alert, inside a status node that
/// names it. The alert's own text is not exposed to assistive technology in
/// GPUI Kit 0.8.0, so the node's name and the alert's text come from the one
/// value and cannot drift apart.
fn file_check(files: &AttachmentCheck) -> AnyElement {
    let text = file_check_text(files);
    let alert = if files.all_verified() {
        Alert::success("restore-files-alert", text.clone()).small()
    } else {
        Alert::warning("restore-files-alert", text.clone()).small()
    };
    status_text("restore-files", text, alert)
}

/// A node that announces `text`, which `child` shows.
fn status_text(id: &'static str, text: SharedString, child: impl IntoElement) -> AnyElement {
    div().id(id).role(Role::Status).aria_label(text).test_support().child(child).into_any_element()
}

/// What a finished restore says about files apart from its check: those
/// recorded as unavailable at the source, and those this device had not
/// downloaded yet.
fn file_notes(files: &AttachmentCheck, cx: &App) -> Vec<AnyElement> {
    let mut notes = Vec::new();
    if files.unavailable_at_source > 0 {
        let note = tr_args(
            "settings.backup.done.unavailable",
            &[("count", &count(files.unavailable_at_source))],
        );
        notes.push(
            div()
                .id("restore-unavailable")
                .test_support()
                .child(muted(note, cx))
                .into_any_element(),
        );
    }
    if files.local_missing_kept > 0 {
        let note = tr_args(
            "settings.backup.done.local_pending",
            &[("count", &count(files.local_missing_kept))],
        );
        notes.push(muted(note, cx));
    }
    notes
}

impl BackupPanel {
    pub(super) fn render_job(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(job) = self.displayed(cx) else {
            return div().into_any_element();
        };
        match job.phase {
            phase if running(phase) => self.render_running(&job, cx),
            BackupPhase::Verified => self.render_review(&job, cx),
            _ => self.render_result(&job, cx),
        }
    }

    fn render_running(&self, job: &BackupJob, cx: &mut Context<Self>) -> AnyElement {
        let progress = &job.progress;
        let doing = text::doing(job);
        let fraction = progress.fraction();
        let percent = fraction.map(|f| f * 100.0);
        let label = text::heading(job);
        let cancel = job.phase.is_cancellable().then(|| {
            let id = job.id.clone();
            let key = match job.kind {
                BackupJobKind::Backup => "settings.backup.job.cancel_backup",
                BackupJobKind::Restore => "settings.backup.job.cancel_restore",
            };
            Button::new("backup-job-cancel")
                .small()
                .design_secondary(cx)
                .design_label(tr(key))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.cancel(id.clone(), window, cx);
                }))
        });
        v_flex()
            .id("backup-job")
            .test_support()
            .gap(space(2.))
            .child(ramflux_desktop_navigation::generated::catalog::section_header(
                doing,
                div().children(percent.map(|p| {
                    crate::status::status_chip(
                        crate::status::Tone::Neutral,
                        i18n::percent(f64::from(p) / 100.0),
                        cx,
                    )
                })),
                ramflux_desktop_navigation::palette(cx),
            ))
            .child(
                Progress::new("backup-progress")
                    .loading(percent.is_none())
                    .value(percent.unwrap_or(0.0))
                    .accessibility_label(label),
            )
            .child(muted(amounts(progress), cx))
            .child(muted(SharedString::from(job.path.clone()), cx))
            .children(
                (job.phase == BackupPhase::Installing)
                    .then(|| muted(tr("settings.backup.job.installing_note"), cx)),
            )
            .children(cancel.map(|cancel| h_flex().child(cancel)))
            .into_any_element()
    }

    fn render_review(&self, job: &BackupJob, cx: &mut Context<Self>) -> AnyElement {
        let Some(preview) = job.preview.clone() else {
            return muted(tr("settings.backup.job.working"), cx);
        };
        let account =
            preview.account_label.clone().unwrap_or_else(|| preview.account_id.to_string());
        let list = DescriptionList::new()
            .columns(1)
            .item(tr("settings.backup.verified.account"), SharedString::from(account), 1)
            .item(
                tr("settings.backup.verified.made"),
                SharedString::from(i18n::date_time(preview.created_at)),
                1,
            )
            .item(
                tr("settings.backup.size"),
                SharedString::from(i18n::bytes(preview.file_bytes)),
                1,
            );
        // The wording follows the note under the list.
        let files_key = if preview.attachments.unavailable_at_source > 0 {
            "settings.backup.verified.files_value_available"
        } else {
            "settings.backup.verified.files_value"
        };
        let files_text = tr_args(files_key, &[("count", &count(preview.attachments.verified))]);
        let files_value =
            status_text("backup-review-files", files_text.clone(), div().child(files_text));
        let list = text::counts(list, &preview.counts).item(
            tr("settings.backup.verified.files"),
            files_value,
            1,
        );
        let unavailable = preview.attachments.unavailable_at_source;
        // A merge the daemon turned into a new account (it asks for the new
        // code) is no longer a merge: the merge banner would be false.
        let effect = if preview.merge && !self.code_requested(cx) {
            tr("settings.backup.verified.merge")
        } else {
            tr("settings.backup.verified.add")
        };
        let (install, discard) = (job.id.clone(), job.id.clone());
        if self.install_outcome_unknown(&job.id, cx) {
            // Rule 7: no second install, with no code to type and no install
            // button; the job is followed through the job list.
            return v_flex()
                .id("restore-install-unknown")
                .test_support()
                .gap(space(2.))
                .child(
                    div().id("restore-install-unknown-note").test_support().child(
                        Alert::warning(
                            "restore-install-unknown-alert",
                            tr("settings.backup.install_unknown"),
                        )
                        .small(),
                    ),
                )
                .child(
                    h_flex().child(
                        Button::new("restore-discard")
                            .small()
                            .design_secondary(cx)
                            .design_label(tr("settings.backup.install_unknown_discard"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.cancel(discard.clone(), window, cx);
                            })),
                    ),
                )
                .into_any_element();
        }
        let needs_code = self.needs_code(&preview, cx);
        // Too many restores of unknown outcome are held: policy refuses this
        // install, so the page says why and offers no Install.
        let capped = self.install_cap_reached(cx);
        let code_ready = !needs_code || self.code_ready(cx);
        v_flex()
            .id("backup-review")
            .test_support()
            .gap(space(3.))
            .child(list)
            .children((unavailable > 0).then(|| {
                let note = tr_args(
                    "settings.backup.verified.unavailable",
                    &[("count", &count(unavailable))],
                );
                div()
                    .id("backup-review-unavailable")
                    .test_support()
                    .child(Alert::warning("backup-review-unavailable-alert", note).small())
            }))
            .child(
                div()
                    .id("backup-review-effect")
                    .test_support()
                    .child(Alert::info("backup-review-effect-alert", effect).small()),
            )
            .children(needs_code.then(|| self.render_code_entry(cx)))
            .children(capped.then(|| {
                div().id("restore-install-cap").test_support().child(
                    Alert::warning("restore-install-cap-alert", tr("settings.backup.install_cap"))
                        .small(),
                )
            }))
            .children(self.refusal(cx))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(space(2.))
                    .child(
                        Button::new("restore-discard")
                            .small()
                            .design_secondary(cx)
                            .design_label(tr("common.cancel"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.cancel(discard.clone(), window, cx);
                            })),
                    )
                    .child(
                        Button::new("restore-install")
                            .small()
                            .design_primary(cx)
                            .design_label(tr("settings.backup.verified.install"))
                            .design_disabled(!code_ready || capped, cx)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.install(install.clone(), needs_code, window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    /// The new six-digit local code of a fresh installation, typed twice.
    /// It is not the backup passphrase.
    fn render_code_entry(&self, cx: &mut Context<Self>) -> AnyElement {
        let typed = self.new_code.read(cx).value();
        let repeated = self.new_code_repeat.read(cx).value();
        let problem = check_account_code(&typed).err();
        let mismatch = !repeated.is_empty() && repeated != typed;
        let hint = match problem {
            Some(AccountCodeProblem::NotSixDigits) => tr("ceremony.code.not_six_digits"),
            Some(AccountCodeProblem::Trivial) => tr("ceremony.code.trivial"),
            None => tr("ceremony.code.ok"),
        };
        let hint_color =
            if problem.is_some() { cx.theme().warning } else { cx.theme().muted_foreground };
        // "Usable" is never shown together with the mismatch line.
        let show_hint = !typed.is_empty() && (problem.is_some() || !mismatch);
        let secret = |input: &gpui_kit::Entity<InputState>, id: &'static str, key: &'static str| {
            crate::settings::presentation::field(
                tr(key),
                crate::secret_field::no_copy(
                    Input::new(input).id(id).aria_label(tr(key)).mask_toggle(),
                ),
                cx,
            )
        };
        v_flex()
            .id("restore-code")
            .test_support()
            .gap(space(2.))
            .child(muted(tr("settings.backup.code.help"), cx))
            .child(secret(&self.new_code, "restore-new-code", "settings.backup.code.label"))
            .children(show_hint.then(|| {
                status_text(
                    "restore-code-hint",
                    hint.clone(),
                    div().text_size(text_secondary()).text_color(hint_color).child(hint.clone()),
                )
            }))
            .child(secret(
                &self.new_code_repeat,
                "restore-new-code-repeat",
                "settings.backup.code.repeat",
            ))
            .children(mismatch.then(|| {
                let text = tr("ceremony.code.mismatch");
                div()
                    .id("restore-code-mismatch")
                    .role(Role::Alert)
                    .aria_label(text.clone())
                    .test_support()
                    .text_size(text_secondary())
                    .text_color(cx.theme().danger)
                    .child(text)
            }))
            .into_any_element()
    }

    fn render_result(&self, job: &BackupJob, cx: &mut Context<Self>) -> AnyElement {
        let mut body = v_flex().id("backup-result").test_support().gap(space(3.));
        match (job.kind, job.phase) {
            (BackupJobKind::Backup, BackupPhase::Done) => {
                let size = job.summary.as_ref().map_or(0, |s| s.file_bytes);
                let mut list = DescriptionList::new()
                    .columns(1)
                    .item(tr("settings.backup.file"), SharedString::from(job.path.clone()), 1)
                    .item(tr("settings.backup.size"), SharedString::from(i18n::bytes(size)), 1);
                if let Some(summary) = &job.summary {
                    list = text::counts(list, &summary.counts);
                }
                body = body.child(list);
            }
            (BackupJobKind::Restore, BackupPhase::Done) => {
                let report = job.report.clone().unwrap_or_default();
                let files = report.attachments;
                body = body
                    .child(file_check(&files))
                    .children(file_notes(&files, cx))
                    .child(text::counts(DescriptionList::new().columns(1), &report.restored));
                let merged = job.preview.as_ref().is_some_and(|p| p.merge);
                if job.preview.as_ref().is_some_and(|p| !p.merge) {
                    // A new installation: its content is here, but it is not
                    // on the network until the account is unlocked with the
                    // new code (no networking is started by a restore).
                    body = body.child(
                        div().id("restore-networking-pending").test_support().child(
                            Alert::info(
                                "restore-networking-alert",
                                tr("settings.backup.done.networking"),
                            )
                            .small(),
                        ),
                    );
                }
                if self.confirming_recovery {
                    body = body.child(self.render_recovery_confirm(job, cx));
                }
                if report.kept_newer.items() > 0 {
                    body = body.child(
                        v_flex()
                            .id("restore-kept-newer")
                            .test_support()
                            .gap(space(1.))
                            .child(
                                div()
                                    .text_size(text_secondary())
                                    .child(tr("settings.backup.done.kept_newer")),
                            )
                            .child(text::counts(
                                DescriptionList::new().columns(1),
                                &report.kept_newer,
                            )),
                    );
                } else if merged {
                    body = body.child(muted(tr("settings.backup.done.nothing_newer"), cx));
                }
            }
            (kind, BackupPhase::Failed) => {
                let why = job.failure.as_ref().map_or_else(
                    || tr_args("settings.backup.error_other", &[("code", "")]),
                    text::failure,
                );
                body = body.child(div().id("backup-failure").test_support().child(
                    crate::settings::presentation::notice(
                        "backup-failure-alert",
                        text::heading(job),
                        why,
                        ramflux_desktop_navigation::generated::catalog::StateKind::Error,
                        cx,
                    ),
                ));
                if kind == BackupJobKind::Restore {
                    body = body.child(muted(tr("settings.backup.failed.unchanged"), cx));
                }
                if let Some(BackupFailure::AttachmentsUnavailable { count: files, .. }) =
                    &job.failure
                {
                    let (job, files) = (job.clone(), *files);
                    body = body.child(muted(tr("settings.backup.missing.help"), cx)).child(
                        h_flex().child(
                            Button::new("backup-allow-missing")
                                .small()
                                .design_secondary(cx)
                                .design_label(tr("settings.backup.missing.allow"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.allow_missing(&job, files, window, cx);
                                })),
                        ),
                    );
                }
            }
            (_, _) => {
                body = body.child(muted(tr("settings.backup.cancelled.note"), cx));
            }
        }
        let close = job.id.clone();
        let failed = job.phase == BackupPhase::Failed;
        let retry = failed.then(|| {
            let job = job.clone();
            Button::new("backup-job-retry")
                .small()
                .design_primary(cx)
                .design_label(tr("settings.backup.failed.retry"))
                .on_click(cx.listener(move |this, _, window, cx| this.retry(&job, window, cx)))
        });
        // A restore that added an account, on the entry page: recovering its
        // networking, and entering it. The primary action is the trailing one.
        let added = job.kind == BackupJobKind::Restore
            && job.phase == BackupPhase::Done
            && self.standalone
            && job.preview.as_ref().is_some_and(|p| !p.merge);
        let recover = added.then(|| {
            Button::new("restore-recover-networking")
                .small()
                .design_secondary(cx)
                .design_label(tr("settings.backup.recover.button"))
                .on_click(cx.listener(|this, _, _, cx| this.ask_recovery(cx)))
        });
        // The restored account stays closed until it is unlocked with the
        // new local code: "Unlock with new code" opens its lock page. Only a
        // new-account restore whose account is closed offers it (rule 5): a
        // merge never does, and neither does an account the daemon already
        // reopened.
        let locked =
            job.preview.as_ref().filter(|p| !p.merge).map(|p| p.account_id.clone()).filter(|id| {
                self.store.read(cx).store().account(id).map(|a| a.lock_state)
                    == Some(LockState::Locked)
            });
        let unlock = (self.standalone
            && job.kind == BackupJobKind::Restore
            && job.phase == BackupPhase::Done)
            .then_some(locked)
            .flatten()
            .map(|account| {
                let id = job.id.clone();
                Button::new("entry-open-account")
                    .small()
                    .design_primary(cx)
                    .design_label(tr("entry.restore.open_account"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.unlock_restored(id.clone(), account.clone(), cx);
                    }))
            });
        body.child(
            h_flex()
                .flex_wrap()
                .gap(space(2.))
                .child(
                    Button::new("backup-job-close")
                        .small()
                        .design_secondary(cx)
                        .design_label(tr(if failed {
                            "common.close"
                        } else {
                            "settings.backup.close"
                        }))
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.dismiss(close.clone(), cx)),
                        ),
                )
                .children(recover)
                .children(retry)
                .children(unlock),
        )
        .into_any_element()
    }

    /// The question before recovery starts: it uses the recovery phrase and
    /// may sign out the account's other devices.
    fn render_recovery_confirm(&self, job: &BackupJob, cx: &mut Context<Self>) -> AnyElement {
        let account = job.preview.as_ref().map(|p| p.account_id.clone());
        let text = tr("settings.backup.recover.confirm");
        div()
            .id("restore-recover-confirm")
            .role(Role::Alert)
            .aria_label(text.clone())
            .test_support()
            .child(
                v_flex()
                    .gap(space(2.))
                    .child(Alert::warning("restore-recover-confirm-alert", text).small())
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap(space(2.))
                            .child(
                                Button::new("restore-recover-decline")
                                    .small()
                                    .design_secondary(cx)
                                    .design_label(tr("common.cancel"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.decline_recovery(cx);
                                    })),
                            )
                            .child(
                                Button::new("restore-recover-continue")
                                    .small()
                                    .design_primary(cx)
                                    .design_label(tr("settings.backup.recover.continue"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(account) = account.clone() {
                                            this.confirm_recovery(account, cx);
                                        }
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }
}
