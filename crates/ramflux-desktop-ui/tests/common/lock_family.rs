// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (c) 2026 Sylvode LLC

//! The lock family's error elements, shared by the real-daemon test and the
//! shot programs: a page that is not in an error state shows none of them
//! (nor the generic failure sentence). Add a new error element of the family
//! here, in the same change that adds it to a page.

pub const ERROR_ELEMENTS: [&str; 8] = [
    "lock-refused",
    "lock-wrong-code",
    "lock-recovery-wrong-code",
    "lock-code-wait",
    "lock-phrase-accepted",
    "lock-remove-failed",
    "recovery-ended-text",
    "entry-session-failed",
];
