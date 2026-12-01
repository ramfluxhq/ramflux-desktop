// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Span Brain

//! Full backup and restore jobs.
//!
//! A job update is the whole job with a rising version. It is validated in
//! full (rising version, same kind and file, a phase the kind starts in or
//! may move to) before anything changes.

use super::Store;
use super::changes::{ApplyError, Changes};
use crate::model::{BackupJob, BackupPhase};

impl Store {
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
        }
        self.backup_jobs.insert(job.id.clone(), job.clone());
        Ok(())
    }
}
