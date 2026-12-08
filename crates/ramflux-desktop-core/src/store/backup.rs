// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! Full backup and restore jobs.
//!
//! A job update is the whole job with a rising version. It is validated in
//! full (rising version, same kind and file, a phase the kind starts in or
//! may move to) before anything changes.
//!
//! It also keeps the rule-7 marks of the installs this store's session
//! sends: marked before the request leaves (see [`Store::before_send`]),
//! ended only on positive evidence (see `install_marks`).

use super::Store;
use super::changes::{ApplyError, Changes};
use crate::ids::{AccountId, BackupJobId};
use crate::intent::{Effect, methods};
use crate::model::{BackupJob, BackupJobKind, BackupPhase, EffectFailure, FailureCode};

impl Store {
    /// Called by the session right before it hands `effect` to its source.
    /// An install of a restore marks the job first, in the shared and
    /// persisted set: the daemon is another process that outlives this
    /// window, so a mark taken only once the reply is lost would be missed
    /// by a session switch, a closed window or a quit. A mark whose request
    /// never reached the daemon ends with its window.
    pub fn before_send(&mut self, effect: &Effect) {
        if effect.method() != Some(methods::RESTORE_INSTALL) {
            return;
        }
        let Some(job) = effect
            .body()
            .and_then(|body| body["job_id"].as_str())
            .filter(|id| !id.is_empty())
            .map(BackupJobId::new)
        else {
            return;
        };
        self.install_marks.mark(&job);
        // Requests whose mark has ended no longer need an answer here; this
        // also bounds the list by the size of the set.
        let marks = &self.install_marks;
        self.installs_in_flight.retain(|id| marks.is_marked(id));
        self.installs_in_flight.push(job);
    }

    /// Whether this store's session sent the install of `job` and is still
    /// waiting for its answer (the outcome is pending, not yet lost).
    pub fn install_in_flight(&self, job: &BackupJobId) -> bool {
        self.installs_in_flight.contains(job)
    }

    /// An install request this session sent failed. A refusal from the
    /// daemon (or before the send) is positive evidence that nothing
    /// started and ends the mark; a lost reply or a timeout leaves it (the
    /// outcome is unknown). The answer names no job, so a refusal ends a
    /// mark only when a single request was in flight; with several (real
    /// core runs one job at a time) every mark stays. Either way no request
    /// is counted as pending any more: what is still marked reads unknown.
    pub(super) fn install_failed(&mut self, failure: &EffectFailure) {
        if failure.method != methods::RESTORE_INSTALL {
            return;
        }
        let in_flight = std::mem::take(&mut self.installs_in_flight);
        let refused = !matches!(failure.code, FailureCode::Transport | FailureCode::Timeout);
        if let [job] = in_flight.as_slice()
            && refused
        {
            self.install_marks.clear(job);
        }
    }

    /// An install request this session sent was answered. The job row the
    /// answer carries ends the mark (see [`Store::upsert_backup_job`]);
    /// here only the request stops waiting.
    pub(super) fn install_answered(&mut self, method: &str) {
        if method == methods::RESTORE_INSTALL && self.installs_in_flight.len() == 1 {
            self.installs_in_flight.clear();
        }
    }

    /// `account` is on the device: a restore that would add it (not merge)
    /// has committed, which ends its mark.
    pub(super) fn restored_account_seen(&mut self, account: &AccountId) {
        for job in self.backup_jobs.values() {
            if Self::adds_account(job, account) {
                self.install_marks.clear(&job.id);
            }
        }
    }

    /// Whether `job` is a restore that adds `account` to the device.
    fn adds_account(job: &BackupJob, account: &AccountId) -> bool {
        job.kind == BackupJobKind::Restore
            && job.preview.as_ref().is_some_and(|p| !p.merge && &p.account_id == account)
    }

    pub(super) fn upsert_backup_job(
        &mut self,
        job: &BackupJob,
        changes: &mut Changes,
    ) -> Result<(), ApplyError> {
        match self.backup_jobs.get(&job.id) {
            Some(current) => {
                if job.version <= current.version {
                    return Err(ApplyError::StaleBackupVersion {
                        job: job.id.clone(),
                        current: current.version,
                        found: job.version,
                    });
                }
                if job.kind != current.kind || job.path != current.path {
                    return Err(ApplyError::BackupJobChanged(job.id.clone()));
                }
                if job.phase != current.phase
                    && !BackupPhase::can_transition(job.kind, current.phase, job.phase)
                {
                    return Err(ApplyError::IllegalBackupTransition {
                        job: job.id.clone(),
                        kind: job.kind,
                        from: current.phase,
                        to: job.phase,
                    });
                }
            }
            None if !BackupPhase::is_start(job.kind, job.phase) => {
                return Err(ApplyError::IllegalBackupTransition {
                    job: job.id.clone(),
                    kind: job.kind,
                    from: job.phase,
                    to: job.phase,
                });
            }
            None => {}
        }
        changes.backup_jobs.insert(job.id.clone());
        if !self.backup_order.contains_key(&job.id) {
            let next = self.backup_order.values().max().map_or(1, |last| last + 1);
            self.backup_order.insert(job.id.clone(), next);
        }
        if matches!(
            job.phase,
            BackupPhase::Installing
                | BackupPhase::Done
                | BackupPhase::Failed
                | BackupPhase::Cancelled
        ) {
            // The job moved past checked (or was discarded): the outcome is
            // known. Reading it as checked again, or not at all, ends nothing.
            self.install_marks.clear(&job.id);
            self.installs_in_flight.retain(|id| *id != job.id);
        } else if self.accounts.keys().any(|account| Self::adds_account(job, account)) {
            // The account this restore adds is already here: it committed.
            self.install_marks.clear(&job.id);
        }
        self.backup_jobs.insert(job.id.clone(), job.clone());
        Ok(())
    }
}
