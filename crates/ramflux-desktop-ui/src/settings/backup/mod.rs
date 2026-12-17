// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Settings · Backup: a full backup of the open account (everything it
//! holds, every file, no count limits) and a full restore from a backup
//! file (checked completely, reviewed, then installed; merged with the
//! account when it is already here, the newer item kept).
//!
//! The job itself lives in the store (`BackupJob`, from the daemon); this
//! panel holds only what the user is typing and choosing (view-local, R4):
//! which form is open, the chosen file, the masked passphrases (handed to
//! the root as a secret and cleared at once), the jobs it followed and the
//! finished ones the user closed. While a job runs, it is shown instead of
//! the forms: one job at a time.
//!
//! - `forms`: the backup and restore forms.
//! - `job`: a job in progress, the review of a checked backup, and the
//!   result.
//! - `text`: passphrase strength, phases, categories, failures, counts.

mod forms;
mod job;
pub mod text;

use ramflux_desktop_navigation::scale::{space, text_secondary};
use std::collections::BTreeSet;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::setting::{SettingGroup, SettingItem, SettingPage};
use gpui_kit::{AnyElement, App, Context, Entity, EventEmitter, Subscription, Window};
use ramflux_desktop_core::{
    AccountId, BackupJob, BackupJobId, BackupJobKind, BackupPhase, EffectFailure, Intent,
    IntentKind, Listing, LockState, RestorePreview, SecretInput, Store, methods, selectors,
};
use ramflux_desktop_sdk::local::generate_account_code;

use crate::app::{StoreEvent, StoreHandle};
use crate::i18n::tr;
use crate::root::IntentRoot;

/// The contract methods of this section.
const BACKUP_METHODS: [&str; 4] = [
    methods::BACKUP_CREATE,
    methods::RESTORE_VERIFY,
    methods::RESTORE_INSTALL,
    methods::BACKUP_CANCEL,
];

/// Which form is open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    /// Create a backup.
    Backup,
    /// Restore from a backup file.
    Restore,
}

/// What the panel asks of the page that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackupEvent {
    /// The user confirmed recovering the networking of the account a restore
    /// added: the phrase recovery of that account starts (nothing is sent
    /// by the panel itself).
    RecoverNetworking(AccountId),
    /// The user chose "Unlock with new code" for the account a restore
    /// added, which stays closed until it is unlocked: its lock page opens.
    Unlock(AccountId),
}

/// A part of the section, rendered by its setting item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Backup,
    Restore,
    Job,
}

/// A restore the panel installed.
struct Installed {
    id: BackupJobId,
    /// A store that had not listed the jobs was active since: the session
    /// switch happened, so the first listing ends the hold.
    seen_unlisted: bool,
}

/// The backup section's view state.
pub struct BackupPanel {
    store: Entity<StoreHandle>,
    root: Entity<IntentRoot>,
    form: Option<Form>,
    /// Where the backup goes.
    location: Option<String>,
    /// A file is already there: the daemon never replaces one.
    location_exists: bool,
    /// The backup file to restore.
    file: Option<String>,
    passphrase: Entity<InputState>,
    repeat: Entity<InputState>,
    restore_secret: Entity<InputState>,
    /// Auto-generated credential staged for an installing fresh restore
    /// (`(job_id, account_id)`); kept on Done, deleted on Failed/Cancelled.
    staged_restore_credential: Option<(BackupJobId, String)>,
    /// The failed effects counted when a form was submitted: a later
    /// failure of a backup request is shown in the form.
    failures_mark: Option<u64>,
    /// Jobs seen running here, or started from here: their result is
    /// shown when they end.
    followed: BTreeSet<BackupJobId>,
    /// The jobs known when a job was asked for: the next one is its job,
    /// even when it ends at once (a wrong passphrase).
    asked: Option<BTreeSet<BackupJobId>>,
    /// Finished jobs the user closed.
    dismissed: BTreeSet<BackupJobId>,
    /// The restore this panel installed, until the account session that
    /// takes over has listed the jobs: the entry page holds its result in
    /// view meanwhile (see [`Self::awaits_listing`]).
    installed: Option<Installed>,
    /// The followed job as last seen, kept to show while its row is not in
    /// the (still empty) store of the session that took over.
    last_followed: Option<BackupJob>,
    /// The backup form records files that could not be fetched as missing:
    /// how many the user agreed to (explicitly, after a backup failed on
    /// them). `None`: every file must be backed up.
    allow_missing: Option<u64>,
    /// Rendered on its own (the entry page): restore only, its form always
    /// open, no account needed.
    standalone: bool,
    /// The "Recover networking" confirmation is open on the result.
    confirming_recovery: bool,
    /// Accounts a restore added here: their networking waits for the phrase
    /// recovery (it does not update by itself).
    restored_pending: BTreeSet<AccountId>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<BackupEvent> for BackupPanel {}

impl BackupPanel {
    /// The panel over `store`, submitting through `root`.
    pub fn new(
        store: Entity<StoreHandle>,
        root: Entity<IntentRoot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let masked = |key: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            crate::i18n::localized_input(key, window, cx, |input| input.masked(true))
        };
        let passphrase = masked("settings.backup.passphrase", window, cx);
        let repeat = masked("settings.backup.repeat", window, cx);
        let restore_secret = masked("settings.backup.passphrase", window, cx);
        let mut subscriptions = vec![cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
            if let StoreEvent::Changed(_) = event
                && this.installed.is_some()
            {
                // The answer to the install (or its loss) changes what the
                // review shows; the mark itself is the session's.
                cx.notify();
            }
            if let StoreEvent::Changed(changes) = event
                && (changes.touches_settings() || changes.touches_listings())
            {
                this.follow_jobs(cx);
                cx.notify();
            }
        })];
        for input in [&passphrase, &repeat, &restore_secret] {
            subscriptions.push(cx.subscribe(input, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
        }
        let mut panel = Self {
            store,
            root,
            form: None,
            location: None,
            location_exists: false,
            file: None,
            passphrase,
            repeat,
            restore_secret,
            staged_restore_credential: None,
            failures_mark: None,
            followed: BTreeSet::new(),
            asked: None,
            dismissed: BTreeSet::new(),
            installed: None,
            last_followed: None,
            allow_missing: None,
            standalone: false,
            confirming_recovery: false,
            restored_pending: BTreeSet::new(),
            _subscriptions: subscriptions,
        };
        panel.follow_jobs(cx);
        panel
    }

    /// A restore-only panel rendered on its own (the entry page, with no
    /// account open): the restore form is always open, and a job it
    /// started is shown in its place until closed.
    pub fn standalone(
        store: Entity<StoreHandle>,
        root: Entity<IntentRoot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut panel = Self::new(store, root, window, cx);
        panel.standalone = true;
        panel.form = Some(Form::Restore);
        panel
    }

    /// Whether `account` was added here by a restore: its networking waits
    /// for the recovery phrase.
    pub fn restored_pending(&self, account: &AccountId, cx: &App) -> bool {
        self.restored_pending.contains(account)
            || self.displayed(cx).is_some_and(|job| {
                job.kind == BackupJobKind::Restore
                    && job.phase == BackupPhase::Done
                    && job.preview.as_ref().is_some_and(|p| !p.merge && &p.account_id == account)
            })
    }

    /// Opens the "Recover networking" confirmation: recovery may sign out
    /// the account's other devices, so it asks first.
    pub fn ask_recovery(&mut self, cx: &mut Context<Self>) {
        self.confirming_recovery = true;
        cx.notify();
    }

    /// "Unlock with new code": the restore result is closed and the page
    /// opens the lock page of `account`.
    pub fn unlock_restored(
        &mut self,
        job_id: BackupJobId,
        account: AccountId,
        cx: &mut Context<Self>,
    ) {
        self.dismiss(job_id, cx);
        cx.emit(BackupEvent::Unlock(account));
    }

    /// Closes the confirmation; nothing starts.
    pub fn decline_recovery(&mut self, cx: &mut Context<Self>) {
        self.confirming_recovery = false;
        cx.notify();
    }

    /// The user confirmed: the page starts the phrase recovery of `account`.
    pub fn confirm_recovery(&mut self, account: AccountId, cx: &mut Context<Self>) {
        self.confirming_recovery = false;
        cx.emit(BackupEvent::RecoverNetworking(account));
        cx.notify();
    }

    /// Whether a job is shown (running, or ended and not closed yet).
    pub fn shows_job(&self, cx: &App) -> bool {
        self.shown(self.store.read(cx).store()).is_some()
    }

    /// The open form.
    pub fn form(&self) -> Option<Form> {
        self.form
    }

    /// The masked inputs: new passphrase, its repetition, restore passphrase.
    pub fn inputs(&self) -> [&Entity<InputState>; 3] {
        [&self.passphrase, &self.repeat, &self.restore_secret]
    }

    /// Every masked input the panel holds: cleared together.
    fn typed_inputs(&self) -> [&Entity<InputState>; 3] {
        [&self.passphrase, &self.repeat, &self.restore_secret]
    }

    /// Follows a running job: its result is shown when it ends, and the
    /// form that started it closes.
    fn follow_jobs(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx).store();
        let asked = self.asked.as_ref().and_then(|known| {
            selectors::latest_backup_job(store).filter(|job| !known.contains(&job.id))
        });
        // A standalone panel (the entry page, alive for the whole session)
        // follows only the jobs it asked for, never one started elsewhere.
        let seen_running =
            || (!self.standalone).then(|| selectors::running_backup_job(store)).flatten();
        let new = asked
            .or_else(seen_running)
            .filter(|job| !self.followed.contains(&job.id))
            .map(|job| job.id.clone());
        if self.code_requested(cx) {
            // Refused for want of the code: nothing is installing, so
            // nothing is held for a session to take over.
            self.installed = None;
        }
        if let Some(inst) = &mut self.installed {
            if !store.is_listed(Listing::BackupJobs) {
                inst.seen_unlisted = true;
            } else if inst.seen_unlisted {
                // The first listing of the session that took over: the hold
                // is over, whatever it says about the job.
                self.installed = None;
            }
        }
        if let Some(job) = self.shown(store).filter(|job| self.followed.contains(&job.id)) {
            let job_clone = job.clone();
            self.last_followed = Some(job_clone.clone());
            if job_clone.kind == BackupJobKind::Restore {
                match job_clone.phase {
                    BackupPhase::Done => {
                        if let Some(preview) = job_clone.preview.as_ref().filter(|p| !p.merge) {
                            self.restored_pending.insert(preview.account_id.clone());
                        }
                        if self
                            .staged_restore_credential
                            .as_ref()
                            .is_some_and(|(id, _)| *id == job_clone.id)
                        {
                            // Keep the OS-keychain credential for the restored account.
                            self.staged_restore_credential = None;
                        }
                    }
                    BackupPhase::Failed | BackupPhase::Cancelled => {
                        if let Some((_, account_id)) =
                            self.staged_restore_credential.take_if(|(id, _)| *id == job_clone.id)
                        {
                            self.store.update(cx, |handle, cx| {
                                handle.delete_credential_async(account_id, cx);
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(id) = new {
            self.followed.insert(id);
            self.asked = None;
            // A standalone panel has only the restore form to show again.
            self.form = self.standalone.then_some(Form::Restore);
            self.failures_mark = None;
        }
    }

    /// The job to show: the running one, else the last one followed here
    /// and not closed.
    fn shown<'a>(&self, store: &'a Store) -> Option<&'a BackupJob> {
        selectors::running_backup_job(store).or_else(|| {
            selectors::latest_backup_job(store)
                .filter(|j| self.followed.contains(&j.id) && !self.dismissed.contains(&j.id))
        })
    }

    fn account(&self, cx: &App) -> Option<AccountId> {
        let handle = self.store.read(cx);
        let store = handle.store();
        handle.active_account().filter(|id| store.account(id).is_some()).cloned().or_else(|| {
            store.accounts().find(|a| a.lock_state == LockState::Unlocked).map(|a| a.id.clone())
        })
    }

    /// The newest failed backup request since the form was submitted.
    fn refused(&self, cx: &App) -> Option<EffectFailure> {
        let mark = self.failures_mark?;
        self.store
            .read(cx)
            .store()
            .failures_since(mark)
            .iter()
            .rev()
            .find(|f| BACKUP_METHODS.contains(&f.method.as_str()))
            .cloned()
    }

    /// Opens `form` (closing the other), cleared.
    pub fn open(&mut self, form: Form, window: &mut Window, cx: &mut Context<Self>) {
        self.form = Some(form);
        self.failures_mark = None;
        self.allow_missing = None;
        for input in self.typed_inputs() {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    /// Clears the typed passphrases (leaving the section, locking the account
    /// or switching accounts); the open form stays as it is.
    pub fn clear_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in self.typed_inputs() {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    /// Closes the open form; nothing is submitted. A standalone panel
    /// keeps its restore form (there is nothing else to show).
    pub fn close_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form = self.standalone.then_some(Form::Restore);
        self.failures_mark = None;
        self.allow_missing = None;
        for input in self.typed_inputs() {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    /// Sets where the backup goes. A file already there is noted: the
    /// daemon never replaces one, so the form asks for another name.
    pub fn set_location(&mut self, path: String, cx: &mut Context<Self>) {
        self.location_exists = std::path::Path::new(&path).exists();
        self.location = Some(path);
        cx.notify();
    }

    /// Whether a file is already at the chosen location.
    pub fn location_exists(&self) -> bool {
        self.location_exists
    }

    /// Sets the backup file to restore.
    pub fn set_file(&mut self, path: String, cx: &mut Context<Self>) {
        self.file = Some(path);
        cx.notify();
    }

    fn take(input: &Entity<InputState>, window: &mut Window, cx: &mut App) -> SecretInput {
        let secret = SecretInput::new(input.read(cx).value().to_string());
        input.update(cx, |input, cx| input.set_value("", window, cx));
        secret
    }

    /// Whether the backup form can start: a location, a long enough
    /// passphrase typed twice the same.
    fn backup_ready(&self, cx: &App) -> bool {
        let typed = self.passphrase.read(cx).value();
        self.location.is_some()
            && !self.location_exists
            && text::Strength::of(&typed) > text::Strength::TooShort
            && self.repeat.read(cx).value() == typed
    }

    /// Starts the backup (the passphrase leaves the inputs now).
    pub fn start_backup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(account_id), Some(path)) = (self.account(cx), self.location.clone()) else {
            return;
        };
        if !self.backup_ready(cx) {
            return;
        }
        let secret = Self::take(&self.passphrase, window, cx);
        self.repeat.update(cx, |input, cx| input.set_value("", window, cx));
        let allow_missing_attachments = self.allow_missing.take().is_some();
        let kind = IntentKind::CreateBackup { account_id, path, secret, allow_missing_attachments };
        self.submit(kind, window, cx);
    }

    /// How many unavailable files the open backup form records as missing,
    /// when the user allowed it.
    pub fn allowed_missing(&self) -> Option<u64> {
        self.allow_missing
    }

    /// Closes a backup that failed on files that could not be fetched and
    /// opens the backup form again, to the same file, recording those
    /// `files` as missing (the user asked for it explicitly).
    pub fn allow_missing(
        &mut self,
        job: &BackupJob,
        files: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismissed.insert(job.id.clone());
        self.set_location(job.path.clone(), cx);
        self.open(Form::Backup, window, cx);
        self.allow_missing = Some(files);
    }

    /// Starts checking the backup file (the passphrase leaves the input now).
    pub fn start_restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.file.clone() else { return };
        let secret = Self::take(&self.restore_secret, window, cx);
        if secret.is_empty() {
            return;
        }
        self.submit(IntentKind::VerifyRestore { path, secret }, window, cx);
    }

    fn submit(&mut self, kind: IntentKind, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.read(cx).store();
        self.failures_mark = Some(store.failures_total());
        if matches!(kind, IntentKind::CreateBackup { .. } | IntentKind::VerifyRestore { .. }) {
            self.asked = Some(store.backup_jobs().map(|job| job.id.clone()).collect());
        }
        let root = self.root.clone();
        root.update(cx, |root, cx| root.submit(Intent::human(kind), window, cx));
        cx.notify();
    }

    /// Whether the panel holds an installed restore (see `installed`).
    pub fn holds_install(&self) -> bool {
        self.installed.is_some()
    }

    /// Whether the outcome of `job`'s install is unknown (its request was
    /// sent and no answer came, here or in another session or run), so the
    /// request is never sent again. An install still waiting for its answer
    /// in this session is pending, not unknown.
    pub fn install_outcome_unknown(&self, job: &BackupJobId, cx: &App) -> bool {
        let store = self.store.read(cx).store();
        store.install_marks().is_marked(job) && !store.install_in_flight(job)
    }

    /// Whether an install of `job` was sent and its outcome is not known
    /// (pending or lost): no second request.
    fn install_marked(&self, job: &BackupJobId, cx: &App) -> bool {
        self.store.read(cx).store().install_marks().is_marked(job)
    }

    /// Whether the set of restores of unknown outcome is full, so policy
    /// refuses the install of any other job.
    pub fn install_cap_reached(&self, cx: &App) -> bool {
        self.store.read(cx).store().install_marks().is_full()
    }

    /// Whether the daemon refused the last install for want of the new
    /// local code (the job stays checked: the same job installs once the
    /// code is given).
    pub fn code_requested(&self, cx: &App) -> bool {
        self.refused(cx).is_some_and(|failure| {
            // Real core answers with the error code alone (no reason), which
            // the translator maps to this key.
            failure.method == methods::RESTORE_INSTALL
                && failure.message == "backend.backup.restore_setup_required"
        })
    }

    /// Whether the install needs a fresh local account code (auto-generated
    /// and stored in the OS Keychain): the backup adds an account (a merge
    /// into one already here takes none), or the daemon asked for one.
    pub fn needs_code(&self, preview: &RestorePreview, cx: &App) -> bool {
        !preview.merge || self.code_requested(cx)
    }

    /// Installs a checked backup the user reviewed. When `with_code` is true
    /// (adding a new account), Desktop automatically generates a strong
    /// 6-digit local code, saves it in the OS credential store, and supplies
    /// it to `account.restore.install` without prompting the user.
    pub fn install(
        &mut self,
        job_id: BackupJobId,
        with_code: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.install_marked(&job_id, cx) {
            // The first request is pending or its outcome unknown: never a
            // second (the session marked the job before sending it).
            return;
        }
        let code = if with_code {
            let Ok(generated) = generate_account_code() else {
                return;
            };
            if let Some(account_id) = self
                .displayed(cx)
                .filter(|job| job.id == job_id)
                .and_then(|job| job.preview.map(|p| p.account_id.to_string()))
            {
                let copy = SecretInput::new(generated.expose().to_owned());
                self.staged_restore_credential = Some((job_id.clone(), account_id.clone()));
                self.store.update(cx, |handle, cx| {
                    handle.store_credential_async(account_id, copy, cx);
                });
            }
            generated
        } else {
            SecretInput::new("")
        };
        self.installed = Some(Installed { id: job_id.clone(), seen_unlisted: false });
        self.submit(IntentKind::InstallRestore { job_id, code }, window, cx);
    }

    /// Cancels a job (a checked restore's staged copy is discarded). Every
    /// secret typed in the panel goes with it, and any staged auto-generated
    /// credential for this job is removed.
    pub fn cancel(&mut self, job_id: BackupJobId, window: &mut Window, cx: &mut Context<Self>) {
        if self.installed.as_ref().is_some_and(|i| i.id == job_id) {
            // Discarding ends the hold on a restore of unknown outcome.
            self.installed = None;
        }
        if let Some((_, account_id)) =
            self.staged_restore_credential.take_if(|(id, _)| *id == job_id)
        {
            self.store.update(cx, |handle, cx| {
                handle.delete_credential_async(account_id, cx);
            });
        }
        self.clear_inputs(window, cx);
        self.submit(IntentKind::CancelBackupJob { job_id }, window, cx);
    }

    /// Closes a finished job's result.
    pub fn dismiss(&mut self, job_id: BackupJobId, cx: &mut Context<Self>) {
        self.confirming_recovery = false;
        if self.installed.as_ref().is_some_and(|i| i.id == job_id) {
            self.installed = None;
        }
        self.dismissed.insert(job_id);
        if self.standalone {
            self.form = Some(Form::Restore);
        }
        cx.notify();
    }

    /// The job to render: the one shown, else the installed restore's last
    /// seen result while the page waits for the jobs listing.
    pub(super) fn displayed(&self, cx: &App) -> Option<BackupJob> {
        self.shown_job(cx).or_else(|| self.held_job(cx))
    }

    /// The job shown (running, or ended and not closed yet), if any.
    pub fn shown_job(&self, cx: &App) -> Option<BackupJob> {
        self.shown(self.store.read(cx).store()).cloned()
    }

    /// The job shown that this panel follows (it started it, or saw it
    /// running here), if any: not a job another frontend runs.
    pub fn followed_job(&self, cx: &App) -> Option<BackupJob> {
        self.shown_job(cx).filter(|job| self.followed.contains(&job.id))
    }

    /// Whether a restore result is to stay in view: the followed job is in
    /// the store, or the installed one is awaited (see
    /// [`Self::awaits_listing`]). A job the user closed does not count.
    pub fn holds_result(&self, cx: &App) -> bool {
        self.followed_job(cx).is_some() || self.awaits_listing(cx)
    }

    /// Whether the restore this panel installed is held in view only
    /// until the session that took over from the daemon's lists the jobs:
    /// that session starts empty, so its store neither has the job row nor
    /// a daemon connection to show. Only the one installed job is held, and
    /// the hold ends with the first listing, when the user closes the
    /// result, or when the daemon is gone (then the page falls back to the
    /// daemon step, which says so).
    pub fn awaits_listing(&self, cx: &App) -> bool {
        let handle = self.store.read(cx);
        self.installed.as_ref().is_some_and(|inst| !self.dismissed.contains(&inst.id))
            && handle.is_live()
            && !handle.store().is_listed(Listing::BackupJobs)
            && !handle.daemon_unreachable()
    }

    /// The daemon vanished before the installed restore's first session listing.
    pub(crate) fn installed_session_lost(&self, cx: &App) -> bool {
        let handle = self.store.read(cx);
        self.installed.as_ref().is_some_and(|inst| !self.dismissed.contains(&inst.id))
            && !handle.store().is_listed(Listing::BackupJobs)
            && handle.daemon_unreachable()
    }

    /// Whether the job held for the session that takes over still runs.
    pub fn held_running(&self, cx: &App) -> bool {
        self.held_job(cx).is_some_and(|job| running(job.phase))
    }

    /// The installed restore's result as last seen, for the interval in
    /// which [`Self::awaits_listing`] holds the page.
    pub fn held_job(&self, cx: &App) -> Option<BackupJob> {
        let inst = self.installed.as_ref()?;
        if !self.awaits_listing(cx) {
            return None;
        }
        // The daemon's own session keeps following the job while the
        // account session is shown; the last job this panel saw is the
        // fallback.
        let known = self.store.read(cx).daemon_store().and_then(|s| s.backup_job(&inst.id));
        known.cloned().or_else(|| self.last_followed.clone()).filter(|job| job.id == inst.id)
    }

    /// Closes a failed job's result and opens its form again, with the
    /// same file.
    pub fn retry(&mut self, job: &BackupJob, window: &mut Window, cx: &mut Context<Self>) {
        self.dismissed.insert(job.id.clone());
        let form = match job.kind {
            BackupJobKind::Backup => {
                self.set_location(job.path.clone(), cx);
                Form::Backup
            }
            BackupJobKind::Restore => {
                self.file = Some(job.path.clone());
                Form::Restore
            }
        };
        self.open(form, window, cx);
    }

    fn render_part(
        &mut self,
        part: Part,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match part {
            Part::Backup => self.render_backup(window, cx),
            Part::Restore => self.render_restore(window, cx),
            Part::Job => self.render_job(window, cx),
        }
    }
}

impl gpui_kit::Render for BackupPanel {
    /// The standalone panel (the entry page): the job it follows, else the
    /// restore form.
    fn render(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl gpui_kit::IntoElement {
        use gpui_kit::component::{StyledExt as _, v_flex};
        use gpui_kit::prelude::*;
        let job = self.displayed(cx);
        let job = job.as_ref().map(text::heading);
        match job {
            Some(heading) => v_flex()
                .id("backup-standalone")
                .gap(space(2.))
                .child(gpui_kit::div().text_size(text_secondary()).font_semibold().child(heading))
                .child(self.render_job(window, cx)),
            None => v_flex().id("backup-standalone").child(self.render_restore(window, cx)),
        }
    }
}

fn item(panel: &Entity<BackupPanel>, part: Part) -> SettingItem {
    let panel = panel.clone();
    SettingItem::render(move |_, window, cx: &mut App| {
        panel.update(cx, |panel, cx| panel.render_part(part, window, cx))
    })
}

/// The backup section.
pub fn page(panel: &Entity<BackupPanel>, cx: &App) -> SettingPage {
    let state = panel.read(cx);
    let store = state.store.read(cx).store();
    let page = SettingPage::new(tr("settings.section.backup"));
    if state.account(cx).is_none() {
        return page.group(SettingGroup::new().item(SettingItem::render(|_, _, cx: &mut App| {
            super::note("settings.account.none", cx)
        })));
    }
    match state.shown(store) {
        Some(job) => {
            page.group(SettingGroup::new().title(text::heading(job)).item(item(panel, Part::Job)))
        }
        None => page
            .group(
                SettingGroup::new()
                    .title(tr("settings.backup.create_title"))
                    .item(item(panel, Part::Backup)),
            )
            .group(
                SettingGroup::new()
                    .title(tr("settings.backup.restore_title"))
                    .item(item(panel, Part::Restore)),
            ),
    }
}

/// Whether `phase` shows progress.
const fn running(phase: BackupPhase) -> bool {
    matches!(
        phase,
        BackupPhase::Preparing
            | BackupPhase::Writing
            | BackupPhase::Verifying
            | BackupPhase::Installing
    )
}
