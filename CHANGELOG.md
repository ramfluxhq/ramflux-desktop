# Changelog

All notable changes to this project will be documented in this file.

The format is based on Keep a Changelog, and this project adheres to Semantic
Versioning.

## [Unreleased]

- Remove MLS group daily posting, commit, and first-day quota bars from the group conversation composer (`chrome.rs`) and Group Info panel (`info.rs`), prune the unused `group.quota.*` and `group.send.rate_limited.first_day.*` localization keys across all locale catalogues, update transient `group.error.rate_limited` / `group.send.rate_limited*` wording to neutral temporary-busy text across all shipped beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), keep `group.list` / `group.info` decoding resilient when `quota` is omitted, `null`, empty, or legacy-populated, and add SDK and GPUI regression tests.

- Bundle and codesign `ramflux-agent-host` alongside `rf` in `scripts/package-macos.sh` (`--agent-host PATH` / `AGENT_HOST_BIN`, with automatic sibling detection next to `--rf`, inside-out signing, and `codesign --verify --deep --strict`), and prepend the spawned daemon binary's parent directory to the child process `PATH` in `DaemonProcess` (`local/daemon_process.rs`) so bundled `rf` finds sibling `ramflux-agent-host` under minimal macOS LaunchServices environments.

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `85704d3f318eb1bc1ff3c1a61286833bc588e29a` (audience-aware own-device sync filtering, stale sibling key-package filtering with self-group recovery rate-limit cooldown, immediate replay before inline group approval commits, and faster actor shutdown drain).

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `c90730c1e0c5a4785391bde438051b7233c30eb0` (orphaned self-group recovery, terminal agent plan settlement, approved group join commit handling, reserved agent name validation in the custody plan state machine, and plan `issued_at` preservation with bounded clock-skew deadline checks).

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `e0abb0c35b7585bbd8410624840d0b7c8f5d0936` (same-account cross-device reach-grant short-circuit, reserved agent name validation, pairing actor recovery after default-node setup, pairing-in-progress account-list status, Born-PQ username cap alignment, and DM/reconnect latency improvements).

- Fix background macOS launch redraw freeze, ownerless startup agent requests, MLS `visible` post state translation, external PRX symlink checks, cross-drawer agent feedback isolation, and parallel pairing test stability:
  - Flush a coalesced native `CALayer` display commit (`platform_repaint::request_occluded_window_repaint`) when store, launcher, or page state updates while a macOS window is occluded (e.g. background launches where `CVDisplayLink` is paused), without activating the app, stealing focus, or spinning while idle; also show the connecting state on the daemon step when `RAMFLUX_DESKTOP_AUTO_START=0` and an external daemon socket is already present, with a bounded probe fallback to the offline offer if the socket is stale or unresponsive.
  - Guard `AgentsPanel::follow`, `AgentsPanel::on_open`, `AgentsPanel::read`, `StoreHandle::agent_tick`, `Workspace::navigate(WorkspaceRoute::Agents)`, `bridge::effects::perform`, and `bridge::scope::spawn_reads` so owner-scoped agent requests (`agent.catalog`, `agent.list`, `agent.watch`, `agent.operation.get`, etc.) are never dispatched on `Scope::Daemon` while no human account is unlocked, while preserving `plan::agents::agent_effect` defense-in-depth validation.
  - Map Core's `"visible"` `group.history` post state to `PostState::Sent` in `translate::mls_group::post_state`.
  - Compare canonicalized directory paths (`std::fs::canonicalize` with lexical fallback) in `prx_host::is_external_state_dir` and `select_managed_mutating_dir_in` (plus guards in `stop_managed` and `run`) so symlinks targeting `~/.openprx` are recognized as external and blocked from mutating Stop/Restart/Install/Uninstall actions.
  - Track `agent_pending_group` in `MlsAdminAuxPanel` so in-flight `agent.group.{join,leave}` spinners and `group_id: None` failure outcomes render only in the group drawer that initiated the action and never bleed across group switches.
  - Isolate per-test desktop state directories and synchronize global locale-sweep assertions against concurrent UI click tests in `tests/pair_autounlock_ui.rs`, and add unit and GPUI + FakeBus regression tests (`tests/background_launch_ui.rs`, `tests/mls_agents_ui.rs`, `prx_host.rs`, `translate/mls_group.rs`).

- Harden Desktop MLS Group Agents, PRX runtime safety, agent creation bounds, and Settings › Agents edit flows:
  - Parse `account_anchor` and `custodian_account_id` from `account.list` `account_details` into `Account`, resolve hosted agents to their local `account_id` via `Store::hosted_agent_account_id` (refreshing daemon state on drawer open if needed, never sending `agent_anchor`), and disable Add when no local hosted agent account exists.
  - Record all `AgentGroupResult` outcomes (including `Failed` and typed Core refusal codes `agent_retired`, `agent_unknown`, `account_unavailable`, `access_policy_invalid`) in `Store` and render in-flight spinner plus info/error banners in the Group Agents drawer.
  - Auto-fetch `group.invite.list` and `group.members` when opening the Group Agents drawer and select only non-revoked, non-expired invites (`!revoked && expires_at > now`), showing a notice when no active invite exists.
  - Route non-owner group admin removal of AI agents through `group.member.remove` (`ConfirmRemove`) while keeping `agent.group.leave` (with local `account_id`) strictly for hosted-agent owners.
  - Block all mutating PRX runtime actions (`Stop`, `Restart`, `Install`, `Uninstall`) against standalone external `~/.openprx` runtimes both in `prx_host` (`external_runtime` refusal) and in Settings › Agents UI/handlers, preserving read-only `Status` adoption.
  - Enforce Core `limits_ok` bounds (`max_concurrent_turns` `1..=1024`, `max_cost_per_day_cents` `1..=1_000_000_000`) across the agent wizard, `AgentDraft::validate`, and `policy::agents`.
  - Recognize AI group members via `m.ai_flag || store.mls_is_ai(group_id, &m.anchor)` consistently in both the Group Agents drawer and Composer `@agent /new` reset gating.
  - Scope the Settings › Agents `revision_conflict` banner strictly to fresh `agent.update` failures for the currently edited agent, and preserve persona/access edit form inputs across confirmation cancellation or daemon failure until save succeeds.
  - Sync all 6 beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), 15 locale catalogues, and `docs/i18n-coverage.md`, and add unit and GPUI + FakeBus integration tests.

- Auto-detect and adopt an already-running local PRX runtime (`~/.local/share/ramflux/prx`, falling back to standalone `~/.openprx`) on daemon auto-start and runtime status checks, detect existing `config.toml`-configured runtimes as stopped so they can be restarted without re-entering provider keys, hide Uninstall for standalone `~/.openprx` runtimes, and limit automatic account-removal PRX shutdown to the Ramflux-managed runtime.

- Add Hardened Runtime camera and microphone entitlements (`packaging/macos/entitlements.plist`) and pass `--entitlements` when signing `Ramflux Desktop.app` with `--options runtime` in `scripts/package-macos.sh`, so 1:1 voice and video calls keep microphone and camera access under Developer ID / Apple Development signatures.

- Update `scripts/check-bus-align-tests.py` to require the active Desktop L1 backup and onboarding contract tests in `backup_ui` and `ceremony_ui` instead of the removed primary-only restore and account-creation ceremony tests.

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `d8cdd3926de4422d2043133c15a8f5457c8ee9b7` (gateway delete close-frame delivery, deleted-anchor directory/tombstone convergence, idempotent recovery delete, and `account.session.changed` ordering ahead of terminal `stream.lagged`).

- Add non-blocking Privacy Policy and Terms of Use links to the Desktop onboarding device-linking view and add a persistent Settings › About section with version info and clickable Privacy Policy, Terms of Use, and Support links across all 6 shipped beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`).

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `198aa612325fee9e8c1032c3246aa2e99f946b0c` (account deletion, self-unlink, `account.session.changed`, and multi-device DM delivery).

- Switch direct text messages and new DM starts from single-device `message.submit` to `conversation.send` (`plan/message.rs`, `plan/conversation.rs`, `bus/deadline.rs`, `bridge/effects.rs`, `bridge/sends.rs`) so Mac-sent direct messages fan out to all recipient devices, self-sync across sibling devices, and preserve federated routing.

- Update macOS packaging (`scripts/package-macos.sh`) to include `NSCameraUsageDescription`, mention voice and video calls in `NSMicrophoneUsageDescription`, and pass `--options runtime` when signing with a non-ad-hoc signing identity.

- Align Desktop with the secondary-device account lifecycle and add self-unlink and local data removal flows:
  - Default onboarding to `AccountPath::Link` and hide primary-only Create Account, Restore, `RecoveryPanel`, non-primary device linking, and 24-word recovery-phrase username claims on Desktop, guiding users to manage those actions on their primary mobile device.
  - Add `IntentKind::UnlinkSelfDevice` (`device.unlink_self`) and allow `IntentKind::RemoveLocalAccount` (`account.remove_local`) from Settings › Account for active accounts, backed by single-tap confirmation strips (Cancel first, no hold/countdown) and offline `home_node_unreachable` retry / force-local fallback, with no Delete Account entry on Desktop.
  - Subscribe to and forward `account.session.changed` (`deleted`, `remote_deleted`, `unlinked`, `removed`), evict removed accounts from `account.list`, clear stored credentials and local media, stop the local PRX runtime and clear its state directory on session teardown or removal, and surface a clear onboarding notice.

- Harden contact verification, MLS agent controls, history erase routing, quit shutdown, and beta localization:
  - Guard `contact.verification.status` requests with canonical 32-byte base64url commitment validation so raw principal IDs or usernames are never submitted.
  - Allow non-admin hosted agent owners to manage and reset their own hosted agent, intercept `@agent /new` in the group composer with admin/owner gating and single-tap confirmation, and filter already-joined agents out of the Add hosted agent picker.
  - Resolve both DM `conversation_id` and MLS `mls:<group_id>` keys in `prx.history.erase.changed`.
  - Clear `owned-daemon.json` only after daemon stop/kill completes in `stop_on_quit()` and raise quit wait bounds to avoid orphaned daemons.
  - Complete 100% of translations across all 6 beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), prune unused keys across all 15 locale catalogues, enforce full 6-locale completeness in `tests/locales.rs`, and update `docs/i18n-coverage.md`.

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `8db42d97012d74c245cad5935fee56afd2f71fa9` (Born-PQ composite hybrid custody, wire surface budgets, and group pending-join bounds).

- Support compact v4 exported contact cards and 64 KiB offline v3 card paste/import:
  - Raised `MAX_CONTACT_CARD_LEN` in `ramflux-desktop-core` (`intent/contact.rs`) from `16 KiB` to `64 KiB` so pasted or file-imported ~35 KiB offline post-quantum v3 contact cards are accepted without `ContactCardProblem::TooLong`.
  - Updated `exported_card` in `ramflux-desktop-sdk` (`plan/contact_card.rs`) to prefer non-empty `qr_card` (`ramflux-card:v4:...`) for `ContactCard.text` (display and copy, as well as QR fallback when `link` is absent) while preserving `link` and falling back to `card` when `qr_card` is absent or blank.
  - Added core, SDK, and GPUI integration tests covering compact v4 `qr_card` selection, fallback behavior, 40 KiB offline v3 card acceptance, and > 64 KiB rejection.

- Harden Instant-QR pairing open resilience against transient `device.pair.join_qr` timeouts:
  - Normalized `ResumeRequired` (including JSON-RPC/local-bus `reason_code`, `pairing ResumeRequired`, generic wrapper details, and `TimedOut` I/O causes) to `"Offline"` in `plan::pairing::bus_error_code`, mapped transient network/timeout codes cleanly to `backend.failure.network` in `refusal_message_key`, and added `is_transient_pairing_network_code`, `is_retryable_join_qr_error`, `is_retryable_join_qr_result`, and `JOIN_QR_RETRY_BACKOFF` (`500 ms`).
  - Added a single generation-guarded automatic retry (reusing the same joiner `account_id` after `500 ms`) in `PairingJoinPanel::start_qr_rendezvous` for transient network/timeout open failures while immediately surfacing permanent errors and cancelling cleanly on close, back navigation, node switch, or manual-mode switch.
  - Added SDK unit tests and GPUI + FakeBus regression tests in `tests/pair_autounlock_ui.rs` covering transparent recovery without flashing `QrError`, bounded failure after two transient errors, zero retry on permanent refusals, and cancellation during retry backoff.

- Remove the redundant left vertical accent bar (`style::active_bar`) from selected sidebar rows and navigation rail buttons (Settings sections, Contacts categories, Agents roster, DM conversations, MLS groups, and the left rail tabs and Settings button) so rounded pill highlights no longer overlap leading labels or avatars across Light and Dark themes.

- Fix Desktop QR pairing self-cancellation, filter incomplete/failed setup staging accounts, and eliminate mandatory default account locking via OS-keychain credential management:
  - Filtered `setup_failed`, `setup_failed_before_authority`, and locked `setup_incomplete` staging rows out of `account.list` in `translate::daemon::account_list`, and mapped `CustodySetupFailed` (`"did not finish setup"` / `"reservation is latched"`) cleanly in `BusError::message` and `i18n::known_code` across all 6 shipped beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`).
  - Held `Page::Entry(EntryStep::Account)` in `Shell::sync_page`, `EntryPage::step`, and `AccountStep` whenever `PairingJoinPanel` is open so background `refresh_daemon()` snapshots never snap to `Page::Lock` or invoke `cancel_for_close()` on an active QR rendezvous.
  - Added `CredentialStore` (`local::credentials`) backed by macOS Data Protection Keychain (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`, `synchronizable = false`, automatic Login Keychain fallback on `errSecMissingEntitlement`), Linux Freedesktop Secret Service (`keyring`), and an isolated in-memory store for headless tests; keys are domain-separated SHA-256 digests of `(socket_scope, account_id)` and plaintext codes are never persisted to JSON or settings files.
  - Removed mandatory 6-digit account code prompts from Instant-QR pairing (`delivered` now auto-generates a non-trivial CSPRNG 6-digit code, stores it in `CredentialStore`, and submits `device.pair.join_qr.accept` straight to the 7-symbol SAS screen), manual link-code pairing, born-v3 account creation, and fresh backup restore.
  - Added automatic startup unlock (`app::auto_unlock`) when App Lock is off and a stored credential exists (holding a clean loading state instead of flashing `Page::Lock`, respecting App Lock enabled/engaged and explicit "Lock now", saving verified codes on manual unlock while App Lock is off, clearing stale credentials on `Wrong` without looping, deleting stored credentials on local account removal, and prompting for a custom 6-digit App Lock code with automatic rotation when enabling App Lock in Settings › Account).
  - Synced all 15 locale catalogues and `docs/i18n-coverage.md`, updated ceremony/backup/page tests, and added end-to-end GPUI + FakeBus coverage in `tests/pair_autounlock_ui.rs`.

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `fd43e0b357a05fa686bc06b024d16379ace8ed33` (Wave C federated calls, hangup race cleanup, and mid-call voice-to-video).

- Support mid-call Voice → Video upgrades for 1:1 calls:
  - Added `Call::video_declined` (`video_offered && !video_negotiated`) and `Call::allows_video_toggle` (`Active && !video_declined`) in `ramflux-desktop-core`, updating `policy::calls` so `call.media.set_video` is permitted on active voice-initiated calls (`video_offered == false`) while still refusing explicitly video-declined calls (`video_offered == true && !video_negotiated`) and non-active states.
  - Unlocked `call-video-toggle` in both the expanded `CallStageOverlay` dock and minimized `CallBar` strip plus the `V` keyboard shortcut during active voice-initiated calls while keeping incoming/outgoing ringing screens strictly keyed to `video_offered`, ensuring voice calls display `"Incoming voice call"` and never auto-enable the camera.
  - Verified remote video staging and local-bus video transport attachment (`call.transport.video_status` / `video_take`) trigger cleanly whenever `video_negotiated && peer_video_enabled` regardless of `video_offered`, without activating the local camera, and expanded core, SDK translator, fake daemon, and GPUI `calls_ui` test coverage.

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `d543cbb243ec37119f499ebb1cdcffa4938a4ba7` (linked-device home-node persistence & pairing sync backoff fixes).

- Overhaul Desktop 1:1 Voice & Video Call UI/UX (`RF-Call-Dark`):
  - Replaced the light in-pane active call strip with an expanded always-dark ambient cinema `CallStageOverlay` (`workspace/call.rs`, `workspace/call_tokens.rs`) featuring state-aware multi-stop gradients (ringing indigo, connecting teal, active emerald, reconnecting amber, ended charcoal), subtle breathing ambient glow, top bar with minimize action (`ChevronDown`), E2EE indicator pill, and compact 4-bar signal badge, `120 px` circular hero avatar with `AnimationExt::with_animation` concentric pulse rings (automatically respecting `reduce_motion`), `tabular-nums` live call duration, collapsible headset guidance popover, keyboard shortcuts (`Escape` minimize, `M` mute, `V` video), and a 4-button frosted circular dock (`Audio`, `Video`, `Mute`, `#E53935` `End`).
  - Added full-bleed dark 1:1 video call staging (`call-video-stage`) with remote camera-off avatar fallback (`Camera is off`), tap-to-toggle + `3.5 s` auto-hiding top/bottom frosted HUD (`call-video-capsule`), draggable 4-corner-snapping `180×116 px` local camera PiP (`call-local-preview`, LTR/RTL aware), and `VideoFrameSlot` frame presentation via `window.paint_image` with explicit `cx.drop_image` GPU sprite-atlas cleanup.
  - Added a persistent minimized solid-emerald `#16794F` `CallBar` return strip (`call-bar`) when navigating back to chats, workspaces, or tools, keeping quick `Expand` (`call-expand` / click-bar), `Mute`, `Video`, and `End` controls accessible while collapsing verbose inline warning clutter.
  - Upgraded `IncomingCall` into a compact `360 px` dark-ambient non-focus-stealing alert card with pulsing `88 px` peer avatar, Voice/Video badge, background-account tag, audio-only answer pill on video offers, and circular Decline/Accept actions.
  - Added a `1.2 s` charcoal terminal summary hold (`Call ended · <duration>`, `Busy`, `Declined`, `No answer`, `Cancelled`) with immediate `0 ms` dismissal on `AnsweredElsewhere`, preserved `call-failed` alerts/status, synced all new strings across the 6 beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), 15 locale catalogues, and `docs/i18n-coverage.md`, and expanded `tests/calls_ui.rs` coverage.

- Automatically start the bundled/configured local `rf daemon` on Ramflux Desktop launch in live (`Rfd`) mode when no daemon is already answering on the watched socket:
  - Added `LaunchOptions::auto_start` (enabled by default in `LaunchOptions::application()`, opt-out via `RAMFLUX_DESKTOP_AUTO_START=0`, disabled in `LaunchOptions::in_memory()` / `Default` and demo mode) and one-shot launch probing (`AUTO_START_DELAY = 250 ms` plus non-blocking Unix socket listener check) in `DaemonLauncher` so already-running daemons are attached to cleanly without spawning duplicates.
  - Guarded automatic startup with one-shot `auto_started` and `user_stopped` flags so explicit "Stop" in Settings › Diagnostics never triggers automatic restart, startup failures transition cleanly to `LaunchState::Failed` with manual retry, and `on_app_quit` graceful stop and bounded crash auto-restart continue working cleanly.
  - Updated the onboarding daemon step (`entry/daemon_step.rs`) and Settings › Diagnostics status (`settings/local_setup.rs`) to display a smooth starting state while auto-start is in progress rather than flashing an offline prompt.

- Fix Desktop Instant-QR pairing default-node selection, failure text mapping, and post-pairing account readiness:
  - Updated `PairingJoinPanel::submit_qr_accept` (`entry/pairing_join.rs`) to match the QR rendezvous `node_origin` canonically against known nodes and submit `IntentKind::SetDefaultNode` before `device.pair.join_qr.accept` when the target node is not yet default, refreshed `node.list` in `Command::RefreshDaemon` (`ScopeCommand::RefreshDaemonWithNodes`) and on `handle_rendezvous_ready`, and armed a post-pairing default-node fallback when the node is newly discovered by `device.pair.join_qr`.
  - Mapped `NoNodeSelected` and `NetworkingPending` (`born-v3 network registration is pending`) in `BusError::message` (`NO_NODE_SELECTED_KEY`, `NETWORKING_PENDING_KEY`) and `i18n::known_code` to concise localized messages across all 6 shipped beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), and synced all 15 catalogues and `docs/i18n-coverage.md`.
  - Added bounded `account.status` readiness probing before firing post-pairing `RefreshDaemon` in `pairing_join.rs` to avoid premature `AccountNotOpen` snapshot bursts while a newly paired account finishes opening, and added bounded wedged-session recovery plus daemon-store `SetDefaultNode` fallback in `app/live.rs`.

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `d56126cc59e8fa400406761d3bb17209510b1f81` (Joiner-Initiated QR Rendezvous).

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `f1fe062e4ad930cca9a34ab238c032c072131db1` (`fix/w4-send-quic-01`), bringing SDK/transport/gateway/router fixes for send-pending hangs, manifest storms, and same-NAT QUIC retries.

- Desktop Instant-QR Pairing (Joiner-Initiated QR Rendezvous, `device.pair.join_qr*`):
  - Added frozen `ramflux.pairing.JoinQr.v2`, `JoinQrStatus.v2`, `JoinQrAccept.v2`, and `JoinQrCancel.v2` wire request builders (`join_qr_request`, `join_qr_status_request`, `join_qr_accept_request`, `join_qr_cancel_request`), typed `RendezvousReady.v2` / `RendezvousStatus.v2` outcome parsers (`tag: "rendezvous"` and `tag: "rendezvous_status"`), `normalize_node_origin`, `"NodeMismatch"` / `"UnsupportedMethod"` error mapping, and `bus::deadline` budgets (`device.pair.join_qr.accept` on `Weight::PairingJoin`, `device.pair.join_qr` / `cancel` on `Weight::Network`).
  - Upgraded the Desktop **Link this device** onboarding (`entry-path-2`) and Add Account (`entry-add-link`) flows to open directly into the Instant-QR Rendezvous screen (`QrLoading` -> `QrWaiting` -> `QrExpired` / `QrError`), displaying a crisp high-contrast QR code (`crate::qr::render`), target node origin, live countdown, 2 s `device.pair.join_qr.status` polling, **Refresh QR**, graceful fallback when the daemon lacks `device.pair.join_qr`, and seamless switching to/from the manual `ramflux-pair-v2:` link-code flow.
  - Transitioned `state == "delivered"` directly into `QrDeliveredSetup` (editable device name + masked `secret_field::no_copy` 6-digit account code setup) submitting `device.pair.join_qr.accept` over the existing attended `CodeGate::arm_join_setup` path into the shared 7-symbol SAS verification, peer approval, and `RefreshDaemon` completion flow, with best-effort `device.pair.join_qr.cancel` / `device.pair.cancel` and secret clearing on every teardown path.
  - Translated all 12 new strings across all 6 shipped beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), synced all 15 catalogues and `docs/i18n-coverage.md`, and added SDK wire/parser, state-machine, and GPUI integration tests.

- Phone-to-Desktop Device Pairing (Joiner) onboarding flow (`device.pair.join`):
  - Aligned `plan::pairing` (`begin_request`, `join_request`, `status_request`, `confirm_request`, `approve_request`, `cancel_request`, `PairingLocalResult::parse`, and `should_hide_cancel`) with Core's strict `ramflux.pairing.*.v2` local DTOs and tagged `LocalResult.v2` outcomes, accepting `ramflux-pair-v2:` link codes, raw invitation JSON, and `ramflux://pair` URIs while keeping tokens in zeroized secret buffers.
  - Wired `SdkHub::pairing_join_call` / `StoreHandle::call_pairing_join` (via `Command::PairingCall` with a dedicated one-shot `CodeGate::arm_join_setup` attended credential provider) and `Command::RefreshDaemon` (`StoreHandle::refresh_daemon`) so completed pairings automatically refresh and enter the linked account workspace.
  - Added the **Link this device** onboarding path (`AccountPath::Link` on first launch and `entry-add-link` on Add another account) and `PairingJoinPanel` (`entry/pairing_join.rs`) covering masked link-code entry with clipboard paste and live validation, 6-digit local account code setup, default-node binding, replay-guarded 7-symbol SAS verification, peer approval wait, finalizing state (Cancel hidden), refusal mapping, and clean teardown on back/cancel/lock/window close.
  - Synced all new joiner pairing strings across all 6 shipped beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), 15 catalogues, and `docs/i18n-coverage.md`, and added SDK DTO/gate, joiner state-machine, and GPUI onboarding integration tests.

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `c08189f7fadae8964aecbb0fc86ee91c2787dbfe`, bringing local-bus `network.changed` fast-redial support, event-driven journal wake, exponential admission retry, pairing history inbox retry servicing, and 1:1 call signaling and authority fixes.
- Wire local-bus `network.changed` (`{"kind": "changed"}`) on host wake (`Bridge` `SystemWoke` on `Scope::Daemon`) as a best-effort non-blocking RPC to `rf daemon` alongside reconnect backoff reset, so the daemon immediately aborts stale half-open sockets and redials via `ConnectionRace::Raced`.

- Desktop IM reliability, call responsiveness, daemon lifecycle, and rendering performance hardening:
  - **macOS background persistence**: closing the main window on macOS now hides the app into the Dock (`on_window_should_close` -> `cx.hide()`, `on_reopen` -> `cx.activate(true)` + `activate_window()`, and notification click activation) so the local daemon, event streams, incoming calls, and notifications stay live; explicit Quit still performs full shutdown.
  - **Incoming call delivery & multi-account surfacing**: exempted `NoticeKind::Call` from `Ledger` `RATE_CAP` (8/60 s), `COOL_DOWN` (15 s), and `MAX_LIVE` eviction; exempted background-account `NoticeKind::Call` from active-window suppression in `notify::gate`; surfaced background unlocked account ringing calls in `IncomingCall` (`StoreHandle::incoming_ringing_call`) with account labels and automatic account switching on Answer/Decline; added macOS `InterruptionLevel::TimeSensitive` + default sound for critical notifications and moved `MacNotifier::withdraw` onto a background worker thread.
  - **Bridge I/O isolation & reconnect hardening**: serialized `settings_file::update` with a process-wide `parking_lot::Mutex`; switched the non-paused SDK bridge runtime to a bounded 2-worker Tokio multi-thread runtime and offloaded periodic stream cursor saves via `spawn_blocking` so disk `fsync` and avatar cache writes never stall 10 ms PCM / 16 ms H.264 call pumps; wired `on_system_wake` through `SdkHub::system_woke` to reset reconnect backoffs and probe live links immediately; replaced fixed 2 s reconnect/stream retries with capped exponential backoff (`1 s -> 30 s` reconnect, `60 s` unsupported) with bounded jitter; eliminated the `stream_opened` double-snapshot race on reconnect while preserving post-subscribe head recovery.
  - **Daemon supervision & audio thread isolation**: replaced `DaemonLauncher`'s healthy-state 250 ms UI poll with an event-driven `DaemonProcess::exit_wake` waiter thread, added bounded auto-restart (up to 3 crashes in 60 s with `1 s / 2 s / 4 s` backoff), moved `on_app_quit` daemon shutdown onto a bounded background thread (`stop_on_quit`), and moved `DeviceAudio::start` and `Ringer::start` off the GPUI UI thread.
  - **Conversation rendering & memory bounds**: moved downloaded sticker header sniffing off the UI thread into a bounded `STICKER_VERIFY_CACHE`; narrowed `ChangeSet::touches_row_refs` and `touches_context` to references actually belonging to the open context so unrelated participant, object, or call updates never rebuild rows or clear selection; cached inline message thumbnails as `Arc<gpui_kit::Image>`; wrapped `ViewState` maps in `Rc` with copy-on-write mutation and deferred `ContextStack` new-chat contact collection until menu open; replaced `format!("{kind:?}")` in `Translator::digest` with zero-allocation structural `Hash`; added bounded inactive DM sliding-window eviction (`Store::evict_inactive_dm_moments`, `MAX_INACTIVE_DM_MOMENTS = 1_000`) and updated `Translator::request_bodies` to reload evicted older-page bodies from their original `MessagesBefore` cursor without clobbering pagination state.

- Cross-client Emoji Picker and Open-Source Sticker Packs (`STICKER-MEDIA-SPEC-01`):
  - Bundled 48 curated static RGBA WebP stickers (`fluent3d` from Microsoft Fluent Emoji under MIT, `blobs` from Blobmoji under Apache-2.0) and their `192×192` transparent WebP inline thumbnails (`<= 16 KiB`) statically at compile time via `ramflux-desktop-ui/build.rs`, with localized pack/sticker labels across all 6 beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), local MRU recents (`RecentList`, max 16), and third-party license notices (`THIRD_PARTY_NOTICES.txt`, `licenses/Stickers-Notices.txt`, `NOTICE`).
  - Added a composer Expression Popover (`composer/expression.rs`, triggered by the `FaceSlightlySmiling` button beside Attach and dismissed via Escape or click-outside) with a **Stickers** tab (Recents + pack selector strip + 5-column transparent WebP preview grid; single click sends immediately, bypassing the attachment staging bar) and an **Emoji** tab (~260 common Unicode emojis across 6 categories + Recents inserting directly at the composer cursor).
  - Added quick reaction emojis (`👍 ❤️ 😂 😮 😢 🙏`) in the MLS group message context menu submenu (`moments/message_bubble.rs`) and clickable reaction chip toggling (`moments/message.rs`).
  - Added a direct pre-baked sticker staging path (`UiEventKind::SendSticker` -> `IntentKind::SendSticker` -> `plan::media::plan_sticker` -> `importer::prepare_sticker`) that bypasses `still::reencode` and preserves `rf-sticker-<pack>-<id>.webp`, `image/webp`, `256×256` (`animated: false`), and `192×192` `image/webp` inline thumbnail verbatim across both 1:1 DM (`conversation.send`) and MLS Group (`group.send`) chats without adding new bridge `.call(` sites.
  - Added the strict `STICKER-MEDIA-SPEC-01` §3 anti-spoofing guard (`is_sticker_filename`, `is_sticker_attachment`, `is_sticker_message`, plus downloaded header sniffing) and chromeless transparent `160×160` (`ObjectFit::Contain`) sticker rendering (`chromeless_message_shell`, `sticker_section`) that omits opaque bubble fills and `file_row` when ready or inline-previewed, shows subtle timestamp/receipt pills underneath, respects untrusted-sender `MediaPolicy`, and auto-pulls trusted inbound stickers `<= 512 KiB`.
  - Synced all new UI strings across the 6 beta locales, 15 catalogues, and `docs/i18n-coverage.md`, and added unit, SDK staging, and GPUI integration tests (`tests/stickers_ui.rs`).

- Fix 1:1 voice and video call state machine, media transport resilience, notifications, and UI gating:
  - Allowed direct `OutgoingRinging -> Active` and `IncomingRinging -> Active` call transitions in `CallState::can_transition` to match live daemon signaling without an intermediate `Connecting` row.
  - Hardened the local-bus voice PCM pump (`call_transport::Pump`) to pause and poll `call.transport.status` with bounded 50–200 ms backoff on transient readiness and gateway-hold errors (`not_ready`, `Unavailable`, `InboundPending`, `call is not active`, `gateway_hold`, `media_held`, timeouts) without calling `call.transport.close`, and drained up to 4 inbound PCM frames per tick (`MAX_TAKE_PER_TICK`) to avoid receive queue buildup.
  - Hardened the local-bus video transport pump (`call_video_transport::Pump`) to retry `HandleClosed` (`37`) with bounded backoff (up to 10 s) before the first admitted status to survive consecutive video call handle-creation races, and updated cadence documentation to reflect Core's 25–80 ms H.264 cadence.
  - Synthesized rising call versions for ended `call.list` summary rows that omit `seq` when transitioning from a previously tracked non-ended call, preventing active calls from getting stuck on reload/reconciliation.
  - Wired `NoticeKind::Call` through `notify::incoming`, `notify::gate`, and `Ledger::reconcile_calls` so background/minimized windows emit critical OS notifications for `IncomingRinging` calls and withdraw them once the call leaves `IncomingRinging`; scanned all unlocked sessions in `drive_calls()` so unlocked background accounts ring as well.
  - Parsed and stored `video_offered`, `local_receive_enabled`, `peer_receive_enabled`, `local_revision`, `peer_revision`, and `max_rung` on `Call`, gating `SetCallVideo(true)` and the in-call video toggle on `call.video_offered` so audio-only answers to video-offered calls can upgrade to video.
  - Moved `DeviceCall` capture/playback thread joins off the GPUI UI thread on drop, and gated the conversation header's video call button on `store.offers_call_video_transport()`.

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `cas-pin/472e90de5b0e` (`472e90de5b0eca39f8a75ee0c01927479113a6b4`, Rust `1.100.1`), bringing paced MLS scope ticks, replay courier wake skipping, in-flight command protection across preempts and bounded stop-exchange Welcome flushes, slow-uplink send resilience, post-pairing self-group history sync improvements, call ICE restart hardening, router index leak fix, and PRX `reply.surface` to `rf-card` 1.0 mapping.

- Repin Core SDK (`Cargo.toml`, `Cargo.lock`, `card-fixtures/MANIFEST.json`, `product_pin.rs`, `card_gallery/fixtures.rs`) to `cas-pin/8b96ca6888a4` (`8b96ca6888a461808e6b27d86169cd903f78ea66`, Rust `1.100.1`), bringing 1.55× faster account creation (`RFCORE-172`), device-lease expiry message hold (`RFCORE-170`), per-sender typing isolation on held messages (`RFCORE-177`), and `STOP-WELCOME-FLUSH-01`.

- Structured MLS Group Inspector sections, `ProfileDock` MLS group summary, viewport-adaptive lists, and inspector polish:
  - Refactored `MlsInfo` (`workspace/mls_group/info.rs`) from a flat wrapped button list into structured Grok Titanium inspector cards (`Hero` with inline group photo controls, `Details`, `Moderation and admin`, and `Danger zone`) while preserving all accessibility and test selectors.
  - Added `ContextKind::MlsGroup` support to `ProfileDock` (`workspace/docks/profile.rs`), displaying the group avatar, name, member/agent counts, approval mode, Technical details disclosure, and quick-open actions for Group Info and Members instead of an empty placeholder, and aligned `ContextStack` group rows to `AvatarKind::Group`.
  - Added `InspectorDrawer::fill_body()` and replaced hardcoded `360 px` virtual list heights in `MlsMembers` and `MlsRequests` with flex/viewport-adaptive scroll areas; added `Spinner` indicators to loading and saving states in `MlsRequests` and `MlsSettings`; added a `Cancel` button to the `MlsSettings` footer; and polished `MlsAdminAuxPanel` (`bans.rs`) with live store subscriptions, window-activation dismissal, carded rows with avatars, uniform small controls, and an empty state for group agents.
  - Synced new locale strings across all 6 beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), 15 catalogues, and `docs/i18n-coverage.md`, and added GPUI tests covering structured Group Info sections, `ProfileDock` MLS support, and `MlsSettings` Cancel navigation.

- Non-stacking MLS Group Inspector drawer and group avatar display/upload safety:
  - Replaced stacked centered MLS modals (`Info`, `Members`, `Requests`, `Settings`, `Invites`, `Bans` / `Agents`, and `HostNotice`) with a single right-side `InspectorDrawer` (`#mls-inspector-drawer`) featuring an internal back-navigation stack (`#mls-inspector-back`), zero dimmed scrim stacking, and step-by-step `Escape` handling, while keeping true modal flows (`Create`, `Join`, and destructive `Confirm`) as centered overlays above the drawer.
  - Added MLS group avatar display (`AvatarKind::Group`) across the group conversation header (`#mls-header-avatar`), Group Info hero (`#mls-info-avatar`), and MLS group list rows (`MlsGroupsSection`), plus explicit busy spinner (`#mls-info-avatar-busy`), visible error banner (`#mls-info-avatar-error`), and window-activation guard during native file selection.
  - Replaced the predictable PID-based temp avatar path with unique UUID v4 filenames created exclusively (`0600`) inside a private (`0700`) staging directory (`write_temp_square_avatar_png`) with immediate cleanup on outcome/error/drop, synced all 6 beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), 15 catalogues, and `docs/i18n-coverage.md`, and added GPUI and SDK unit tests.

- Grok Titanium & Smoked-Glass cross-client theme (`RAMFLUX-GROK-TITANIUM-THEME-01`):
  - Replaced Vermilion red across navigation, primary CTAs, active highlights, focus rings, and unread badges with the unified 54-token Grok Titanium & Smoked-Glass palette — Light (`#F7F8FA` alabaster canvas, `#EFF1F5` nav/rail, `#E7EAF0` surface, `#DFE4EC` smoked-fog active selection, `#0F1115` titanium ink primary/accent/focus, `#1F2430` graphite unread badge, `#161920` outgoing bubble) and Dark (`#0A0B0E` pitch obsidian canvas, `#111318` nav/rail, `#181B22` surface, `#262B36` smoked titanium active selection, `#F5F7FA` platinum white primary/accent/focus, `#E6EAF2` platinum unread badge, `#252A36` outgoing bubble), reserving red strictly for `danger`/error semantics.
  - Synchronized all 54 tokens across `design/pencil/variables.json`, `design/tokens/rf-tokens.json`, `rf_tokens.rs`, `light.json`/`dark.json`, `style.rs`, `ceremony/render.rs`, and both SHA-256 design manifests (`check-rf-design.py`), and updated `theme.rs` unit tests to enforce `>= 4.5:1`, `on_primary/primary >= 18:1`, `primary/selected >= 13:1`, and `on_badge/badge >= 15:1` contrast in both light and dark modes.

- Official `ramflux.org` Editorial Paper + Ink + Vermilion theme and Desktop Wave 2 polish:
  - Adopted the unified `ramflux.org` Paper + Ink + Vermilion Light (`#FAF8F3` canvas, `#F2EEE4` nav/rail, `#ECE6D8` surface, `#0F0E0C` ink, `#B43A2F` Vermilion primary/accent/badge/focus, `#F4E1DC` active selection, `#1C1916` outgoing bubble) and Dark (`#0E0D0C` canvas, `#151311` nav, `#1C1916` surface, `#F4EFE6` ink, `#E0675A` Vermilion primary/accent/badge/focus, `#2E1E1B` active selection, `#2D2622` outgoing bubble) palette across `design/pencil/variables.json`, `design/tokens/rf-tokens.json`, `rf_tokens.rs`, `light.json`/`dark.json`, and `style.rs` / `row.rs`, verifying `>= 4.5:1` WCAG AA+ contrast in both modes and recomputing all design manifests (`check-rf-design.py`).
  - Upgraded control and bubble corner radii (`radius_button = 8`, `radius_input = 8`, `radius_chip = 8`, `radius_card = 10`, `radius_bubble = 14`, `radius_bubble_joined = 4`).
  - Added live Vermilion unread count badge pills (`nav-messages-badge`, `nav-groups-badge`, capped at `99+`, with accessible unread labels) to the left navigation rail (`workspace/navigation.rs`) and colored unread timestamps in Vermilion accent (`row.rs`).
  - Wired real MLS group avatars (`store.mls_avatar_path`) with deterministic monogram fallback onto every row in `MlsGroupsSection` (`workspace/mls_group/section.rs`).
  - Wired direction-aware joined bubble corner radii (`DirectionalExt::rounded_{top,bottom}_{start,end}`, `BubbleJoin`, `message_shell_grouped`) and tighter intra-turn vertical rhythm (`4 px` joined vs `12 px` new turn) across consecutive same-speaker messages, with unit and GPUI integration tests.

- Desktop active-selection highlights, hover polish, and account-creation progress feedback:
  - Upgraded the left navigation rail (`nav-messages`, `nav-groups`, `nav-agents`, `nav-contacts`, `nav-settings`) with unmistakable brand-accent active pills, start-edge indicator bars, tinted active icons and semibold labels, and responsive hover/press surfaces on inactive buttons across both light and dark themes.
  - Upgraded DM conversation rows (`ContextStack`), MLS group rows (`MlsGroupsSection`), agent roster rows (`AgentRoster`), contacts directory categories (`ContactsDirectory`), stranger request cards (`request_card`), message filter chips (`All` / `Unread`), and Settings sidebar navigation items with brand-tinted active containers, crisp borders, leading vertical accent bars, semibold selected/unread titles, responsive hover/press states, and high-contrast pill unread badges.
  - Added immediate inline progress feedback (`#ceremony-creating-status` with spinner and localized status text, plus button spinner/copy) during `account.create.confirm` (Argon2id key derivation) and `account.create` startup, upgraded the onboarding Create/Restore segmented tabs to distinct primary/secondary styling, synced all 6 beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), 15 catalogues, and `docs/i18n-coverage.md`, and added GPUI regression tests.

- Removed the dead standalone Tasks navigation rail entry and workspace section (`WorkspaceRoute::Tasks`, `sections::tasks::TasksArea`, and unreachable `ListFilter::Tasks` filtering), keeping all in-chat task/approval cards, SDK/core task handling, and backup categories intact, and synced all 15 locale catalogues and `docs/i18n-coverage.md`.

- Release `0.2.7` hotfix: bumped Desktop version (`0.2.6` -> `0.2.7`, including AUR `PKGBUILD`/`.SRCINFO` and Linux AppStream metainfo) and pinned Core to `f63c577c56cd36dd152c29a6b0c08d021807cd1d` (from `eec09917e04eefa5825396d885565e29b3667229`; `cas-pin/f63c577c56cd`), fixing offline 1:1 DM loss when the sender re-signs their device record more than 300 s after sending (such as during new device pairing or ~12h automatic re-signing) before the recipient comes online.
  - Note: Messages already lost on earlier versions cannot be recovered and must be resent by the sender.
  - Note: Upgrade all devices on the same account before pairing new devices or syncing history, as older devices syncing history will permanently skip affected messages.

- Toolchain upgrade: bumped pinned Rust toolchain (`rust-toolchain.toml`), workspace `rust-version`, `clippy.toml` MSRV, and `README.md` from `1.99.0` to `1.100.1`, and removed the unused `unicode-width` workspace dependency entry flagged by Cargo 1.100.1.

- CI (`.github/workflows/ci.yml`): split `cargo test --locked --workspace --no-run` into a dedicated `Build workspace test binaries` step before `Test` and raised the Linux test job timeout to 75 minutes so cold-cache `repeat 2` runs do not exhaust the 35-minute test-execution step budget.

- Live Public Beta endpoints (`crates/ramflux-desktop-sdk/data/{builtin-nodes.json,username-center.json}`): switched the built-in onboarding preset node to `https://node.ramflux.org` (`"Ramflux official node"`, operator pin `x_AtpDTRzkXMiGpcy7qdUQzFf_A1hDdSaatA4HTBwlc`) and updated the bundled username-directory trust pin to `https://central.ramflux.org:59484` (`central.ramflux.org`, public key `sEP574F1CJ8KhfWo15eXFah7tOPxP3wU9Bx5mWzq4RI`, generation `1`), along with their SDK unit test assertions.

- Brand & app icons: replaced the desktop brand mark (`packaging/brand/ramflux-mark.svg`, `ramflux-mark-symbolic.svg`) with the new vermilion-dot, flux-wave, and open-ring vector logo and regenerated macOS `AppIcon.icns`, Windows `ramflux.ico`, and all Linux `hicolor` PNG/SVG/symbolic icons.

- Resolved desktop CI lint and SDK test failures:
  - Factored `PairingModalAction` type alias in `ramflux-desktop-ui` (`settings::device_pairing`), grouped notice fields into `NoticeSpec` for `settings::presentation::dismissible_notice`, and replaced `ticks % 2 != 0` with `!ticks.is_multiple_of(2)` in `settings::mod` so workspace and no-default-features `clippy -D warnings` pass cleanly.
  - Updated `ramflux-desktop-sdk` `tests/requests.rs` (`the_reads_of_a_scope_run_concurrently_on_one_connection`) to account for `account.backup.jobs` routing over the dedicated attended `JobLink` connection.
  - Fixed a polling race in `ramflux-desktop-sdk` `bridge::media_tests::World::until` so predicates observing external fake-daemon or filesystem state wake within bounded intervals instead of blocking on `inbox.internal.recv()` after the last media note (eliminating intermittent timeouts in `restart_without_body_never_replays`).

- Refreshed yanked registry crates in `Cargo.lock` (`ecdsa` `0.17.0` -> `0.17.1`, `pin-project-lite` `0.2.17` -> `0.2.19`, `serde` / `serde_core` / `serde_derive` `1.0.229` -> `1.0.230`), updated the `product_pin` lock baseline, and allowed Core's pinned `ramfluxhq/openmls` git source in `deny.toml` so `cargo deny check` passes cleanly.

- Core pinned to `eec09917e04eefa5825396d885565e29b3667229` (from `7a81b28f6f9c6c3ec485e047f140dc8b67bb3d80`; `cas-pin/eec09917e04e`, includes single-commit local SQLite write batching for `conversation.send` with `landing_failed` terminal error code, 64-entry write-connection prepared statement caching, and Core's `ecdsa 0.17.1` security update).

- Core pinned to `7a81b28f6f9c6c3ec485e047f140dc8b67bb3d80` (from `a1d86bc3acff730197756f3359d660e21a6b6c05`; `cas-pin/7a81b28f6f9c`, includes async `conversation.send` durable intent acceptance and post-seal sibling submission off the account actor, per-conversation send ordering and expiry, single-transaction outbox journaling, and restored one-second account writer slice).

- Dual-compatible `SDK-LAT-SEND-02` async/sync `conversation.send` support:
  - Subscribed to `conversation.send.changed` on the account event stream (`translate::stream::SEND_CHANGED_TOPIC`) and routed incoming `conversation.send.changed` frames in `bridge::live` to update `Store::pending_sends` and settle matching in-flight media sends and delete-for-everyone flows.
  - Updated `bridge::media` and `Translator::media_sent` so `delivery_state: "pending"` (`reason: "submitting"`, `message_id: null`) and intermediate parked `pending` events (`reason: "awaiting_device_add"`) keep media sends cleanly in-flight instead of failing with `upload_rejected`, settling on `conversation.send.changed` (`submitted` or `failed` with top-level `error_code` / per-target `deliveries[].error_code`), handling out-of-order event-before-response races, and reconciling in-flight async sends via `conversation.send.status` (`phase: "completed"` / `"failed"`) on reconnect/unlock while preserving full backward compatibility with synchronous `delivery_state: "submitted"` responses.
  - Updated `bridge::media_delete::replay` to resolve `delivery_state: "pending"` replays with null `message_id` through bounded, gate-cancellable `conversation.send.status` polling until `completed` or `failed`, while preserving the synchronous `message_id` path.
  - Kept own read-model rows with `delivery_state: "pending"` / `"submitting"` in progress (`Receipt::Sending`, `Lifecycle::InProgress`) and added unit and integration tests covering exact captured `SEND-02` frames, sync compatibility, races, reconnect reconciliation, `media_delete` replay polling, and `PendingSend` reducer phases.

- Core pinned to `a1d86bc3acff730197756f3359d660e21a6b6c05` (from `4728d3b38a1b1494e2d49b13825954c0047f0402`; `cas-pin/a1d86bc3acff`, includes TURN over TLS (`turns:`) with shared TLS provider and bounded connect retry, per-account in-process video handle keying, and persistent TCP-TLS gateway request connections with Nagle disabled).

- Core pinned to `4728d3b38a1b1494e2d49b13825954c0047f0402` (from `7c316713af447908a2d0353d4fb2392bc0620777`; `cas-pin/4728d3b38a1b`, includes opt-in `rf daemon start --in-process-media` for 1:1 local-bus video, selected candidate pair types in `call.transport.status`, newly paired device DM/contact delivery, graceful-stop MLS Welcome flush, and kept peer manifest/connection pool latency fixes), and updated Desktop's managed local daemon launch (`DaemonCommand::args`) to pass `--in-process-media`.

- Updated security contact email to `soc@sylvode.org`.

- Updated copyright headers, legal notices, security/conduct contacts, license header checks, and packaging metadata to Sylvode LLC (`sylvode.org`).

- Core pinned to `7c316713af447908a2d0353d4fb2392bc0620777` (from `4aafc295a5e2a4259a8c99ef05b7c5d27e20f170`; `cas-pin/7c316713af44`, includes hybrid post-quantum TLS `X25519MLKEM768`, hybrid ML-KEM-768 + X25519 device pairing, hybrid post-quantum MLS ciphersuite `0x0011`, call-summary HLC ordering by shared call start time, and macOS PRX host UTC process start time).

- Redesign failed outgoing message bubble UI and wire one-click in-place retry:
  - Kept the outgoing message bubble clean on send failure by removing the red outer wrapper border and redundant inner `#row-state` header inside `message_bubble`.
  - Placed a crisp clickable red circular `!` button (`#message-retry` / `#mls-retry`) immediately to the leading edge (left in LTR) of failed outgoing DM, media, and MLS group bubbles, paired with a subtle right-aligned, unboxed clickable retry hint (`moment.message.retry_hint`, e.g. `"Failed to send · Tap to retry"` / `"发送失败 · 点击重发"`) directly beneath the bubble, and added `"Retry"` to failed DM message context menus.
  - Enabled manual in-place retry across failed outgoing DM sends (marking non-terminal daemon send errors and failed journal rows as retryable while preserving zero automatic retry on `Timeout`/`Transport` and unresolved group routes), binding each manual retry's fresh `message_id` and `operation_id` onto the existing moment (`Translator::begin_retry` + `superseded_ids`) and permitting `Failed -> InProgress` / `Failed -> Done` message transitions in `Store::update_moment` so retried messages transition cleanly in place without duplicate bubbles.
  - Localized `moment.message.retry_hint` across all 6 beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), synced all 15 catalogues and `docs/i18n-coverage.md`, and added SDK and GPUI regression tests.

- Core pinned to `4aafc295a5e2a4259a8c99ef05b7c5d27e20f170` (from `2eb8946c3efa9359648033c0a3cb746db8f6417d`; `cas-pin/4aafc295a5e2`, includes relay TCP-TLS fallback with QUIC race, stored group-host discovery origin routing, hosted-agent custodian open-account admission, verified DM send manifest reuse, and `serde_json` 1.0.157).

- Fix stuck DM unread badge after incoming call summaries (missed/declined/completed calls):
  - Updated `ramflux-desktop-sdk` (`translate::messages`) to advance the per-conversation peer read mark (`newest_peer`) on incoming `kind == "call"` content rows (deriving millisecond display order from `content.call.summary` when Core's shared call-summary identity carries `hlc_ms = 0`) without spawning duplicate message moments.
  - Added a refused-read fallback in `Translator::read_failed` and `bridge::scope` when Core refuses `message.receipt.read` on an `hlc = 0` incoming call summary (`authorization_rejected` / `permission_denied`), advancing the local read cursor to the earliest subsequent non-deleted own `kind == "message"` row and refreshing the conversation list unread counts without looping.
  - Added unit tests in `ramflux-desktop-sdk` (`translate::messages`) covering incoming call-summary read-mark advancement and refused call-summary own-message fallback.

- Desktop live E2E P0/P1 fixes across Backup, Device Pairing, Agent Wizard, Roster Loading, Account Username, Runtime Error Mapping, and Settings Error Banner:
  - Routed `Fetch::BackupJobs` (`account.backup.jobs`) over the attended `JobLink` connection (`attended_frontend: true`) instead of the non-attended request client, resolving the `CapabilityDenied` bootstrap deadlock that permanently disabled Backup & Restore on primary human accounts while still stopping re-polls and closing `job_link` when a secondary/non-human scope receives `CapabilityDenied`.
  - Wired `Settings › Devices` `"Link a new device"` (`settings-link-device`) to open and drive the native `device_pairing` inviter modal (`device.pair.begin` / `status` / `confirm` / `approve` / `cancel` via `SdkHub::pairing_call`), and removed the contradictory `"Linking a new device is not available yet."` (`settings.devices.link_unavailable`) copy across all 15 locale catalogues.
  - Bounded the Create Agent Wizard Step 2 model picker (`max_h(320px)` with vertical scrolling, plus Settings model picker) and added an inline model search filter (`agents.catalog.search_placeholder` / `agents.catalog.no_matches`) so 200+ PRX models never push wizard navigation buttons off-screen.
  - Triggered `Fetch::AgentList` on `NetworkingPending -> Live` transitions, on `agent.catalog` non-disconnect failures, and when navigating to the rail `Agents` section while `AgentRosterState::Loading`, preventing the Agents roster from stalling in loading state.
  - Fixed Create Agent Wizard Step 5 confirmation & error isolation: kept the Review view active until confirmation is actually accepted (no premature `"Sending the request…"` spinner), gave `IntentKind::AgentCreate` a clear confirmation prompt (`confirm.agent_create` / `confirm.agent_create_unnamed`) with provider/model detail and non-destructive styling, and isolated `agent.create` failures strictly inside the wizard alert (preventing 3x duplication across Settings top banner / roster panel and preventing leakage into the workspace `StatusStrip`).
  - Hid the `"Claim a username"` form in `Settings › Account` whenever the active node reports `UsernameStatus::Unavailable`.
  - Expanded `i18n::known_code` to map `"transport error: …"`, `"local bus error: voice call: account busy"` (`backend.call.account_busy`), `"send_cost_required"` / `"send_cost_rejected"`, `"reach_closed"`, and `"recipient_blocked"` to localized messages without logging unmapped warnings.
  - Suppressed the transient `"PRX is not installed"` / install-panel flash in `Settings › Agents` while the initial `agent.catalog` probe is still in flight, and added a close (`×`) button to the Settings top error banner (`settings-last-error-dismiss`).
  - Synced all new and removed locale keys across all 6 beta locales (`en`, `zh-CN`, `zh-TW`, `ja`, `ko`, `es`), all 15 catalogues, and `docs/i18n-coverage.md`.

- Security dependency update: bumped `serde_json` from `1.0.154` to `1.0.157` in `Cargo.lock` to address `RUSTSEC-2026-0649` and `RUSTSEC-2026-0650`.

- Desktop `call.list` ended-summary & nested `video` wire alignment: parsed Core's ended summary rows in `call.list` when `seq` and `peer_id` are omitted (falling back to `0` and `caller_principal_id` / `callee_principal_id`), and parsed Core's nested `video` object (`offered`, `negotiated`, `local_enabled`, `peer_enabled`) alongside flat keys while preserving the active-only camera rule.

- Desktop startup RPC hygiene (`contact.verification.status`, `account.backup.jobs`, `account.reach.get`): sent `contact_identity_commitment` (matching Core's `LocalBusContactSafetyRequest`) in `contact.verification.status` and parsed Core's `verification_state` (`verified`, `unverified`, `changed`, `verification_stale`, `blocked_by_policy`) alongside `identity_state`; stopped re-polling `account.backup.jobs` on subsequent snapshots/resyncs or job-stream opens once a scope receives `CapabilityDenied` (e.g. secondary devices); and added regression coverage verifying `UsernameDirectoryRefused` on `account.reach.get` settles quietly without failure banners or retry loops.

- Desktop Settings › Agents polish and `account_command_backpressure` resilience: added bounded exponential backoff retries (350 ms / 700 ms / 1400 ms) on `agent.catalog` when `rfd` reports transient `AccountCommandBackpressure` and serialized `agent.catalog` -> `agent.list` fetches to avoid bursting `AccountActor`; prevented transient `agent.catalog` failures from surfacing as an opaque red "Request was refused" banner above the loaded agent roster; probed local PRX status alongside `agent.catalog` when opening Settings › Agents on live sessions so the runtime line never stalls on "Checking the runtime…"; and removed the developer "Not available yet" limitation wall (`Part::Unavailable`, `agent-runtime-update`, and wizard unavailable footnotes) from Settings › Agents.

- Desktop Agent DM chat UX, failed-send reconciliation, error banner, and built-in `vd2` username-directory pin: removed the `[Regular message]` / `[Task request]` mode toggle and `"Recipient …"` bar from direct Agent DM composers so chatting with an agent uses the standard message composer directly; fixed the empty/disabled composer send button to render a high-contrast `ArrowUp` icon instead of a low-contrast gray oval; hid Voice and Video Call buttons on AI agent DMs and agent contact profiles; reconciled failed `message.submit` local journal rows onto the existing failed local moment (preventing duplicate failed + `✓` bubbles and never marking a failed send as `✓`); made the top `StatusStrip` error banner dismissible with a close button, auto-cleared stale send-message failures on the next successful send, and mapped `send_cost_required` / `send_cost_rejected` / `reach_closed` / `recipient_blocked` on `message.submit` to their clear localized messages; and bundled the official public `vd2` username-directory pin (`crates/ramflux-desktop-sdk/data/username-center.json`, compiled-in fallback + `package-macos.sh` bundle) so managed `rfd` receives all four `RAMFLUX_USERNAME_*` environment variables out of the box.

- Desktop Agents runtime detection, roster loading, and Create Agent wizard UX fixes: relaxed `prx_host::trusted_entry` on Unix/macOS directories to allow `root`/`wheel` (gid 0) and macOS `admin` (gid 80, used by Homebrew's `0775` `/opt/homebrew/bin`) while still rejecting world-writable paths, untrusted groups, relative `PATH` entries, and group/world-writable binaries; augmented default `PATH` resolution with standard macOS/Unix install locations (`/opt/homebrew/bin`, `/usr/local/bin`, `~/.cargo/bin`, `~/.local/bin`) for Finder/LaunchServices `.app` launches; treated a live `rfd` `agent.catalog` response as a running PRX runtime in Settings › Agents so external `rfd`-connected PRX instances are not blocked by local binary lookup failures; wired `Settings › Agents` open and `agent.catalog` refresh to fetch `agent.list` and `agent.approval.list` and handled `agent.list` errors so the agent roster never stays stuck on "Loading your agents…"; subscribed all wizard, runtime install, and persona edit inputs to live change notifications; fixed the Step 5 Review summary (`agent-review-name` showing the agent name plus labeled localized rows), sorted credential-ready models first, added catalog failure alerts with Refresh actions, and synced `agents.catalog.refresh` across all 6 beta locales and 15 catalogues.

- Core pinned to `2eb8946c3efa9359648033c0a3cb746db8f6417d` (from `2e1c6752396547e4e1e6d568619fbaeebb601edf`; `cas-pin/2eb8946c3efa`) with card library release `1:4` fixtures synced, `chart_3`..`chart_6` theme tokens added across `design/tokens/rf-tokens.json`, `design/pencil/variables.json`, and `RFTheme`, and full native rendering for all `rf-card-v1` (1:4) additions: GPUI vector `pie` and `donut` charts with donut center total/unit, 6-tone slice percentage legend, and interactive hover/click readout strip; up to 6 series / 32 points with optional `series[].tone` (`1..=6`) on `line` and `bar` charts; `Table` explicit `columns[].align` (`start` / `center` / `end`) and 6-column horizontal scroll; `Button` `danger` variant (`ButtonKind::Danger`); `CheckBox` `toggle` variant using native `Switch`; `ChoicePicker` option `description` subtitles and `variant` (`default` / `primary` / `danger`) styling; and `Task` muted `steps[].detail` secondary lines; synced all 15 locale catalogues with translations across all 6 beta locales.

- Card, chart, table, form, and chat Markdown parity upgrades: wrapped `MomentKind::AgentSurface` in `CARD-RENDER-SPEC-01 §3.2` card chrome (`surface_white` background, 1px `line` border, `radius_card` 8px, 16px padding, `max_w(640px)`) with `opacity(0.6)` busy fade on `PendingSubmit` and theme status pill/chip badges (`status_chip`/`tip_bar`) in `chrome::status`; upgraded `Chart` to render real GPUI vector `line` (solid/dashed series with point markers) and grouped rounded `bar` charts using `chart_1`/`chart_2` theme tokens, fixed the `value / scale` divisor math, added nice Y-axis bounds with `K`/`M` ticks and dashed horizontal gridlines, thinned X-axis labels, interactive hover/click readout strip with `unit`, and a header Chart/Table toggle; upgraded `Table` with header/row rules (`line`/`line_soft`), right-aligned tabular monospace numbers, boolean check/dash rendering, empty state, row-count footer, client-side column sorting, local search filter for >3 rows, and RFC-4180 "Copy CSV" with brief `"Copied"` feedback; wired `TextField.placeholder`, `variant == "longText"` (`Textarea`), `variant == "number"`, required markers, and `ChoicePicker.filterable` inline filtering; added a pure-Rust Markdown block and inline renderer for chat messages (headings, lists, blockquotes, horizontal rules, horizontally scrollable GFM tables, and fenced code blocks with language header and one-click Copy) plus simple inline Markdown and bullet lists in card `Text` nodes while preserving `TextSpan` and native plain-text selection compatibility; synced all 15 locale catalogues with translations across all 6 beta locales.
- Desktop Wave 3 convenience, visual craft, and icon polish: registered all 8 missing Lucide icons (`Video`, `VideoOff`, `AtSign`, `Link`, `LockKeyhole`, `Shield`, `Trash`, `UserX`) in `ExtraIcons` with a unit test verifying every UI `IconName` loads from `AppAssets`; replaced the misleading offline copy on an empty MLS Groups list with a dedicated `group.list.empty_help` string and added a local `directory::Search` filter (`Cmd+F` / `Ctrl+F`) to `MlsGroupsSection`; improved dark-mode contrast by separating `selected` (`#2C2C2B`) from `surface` (`#212121`), distinguishing `accent` (`#D8D8D8`) from `primary` (`#EBEBEB`), brightening `selection.background` (`#FFFFFF38`), giving `Danger` / `DangerQuiet` buttons distinct hover tones, and fixing active segment contrast on the Appearance mode control; added one-click `@username` copy in Settings › Account (with brief "Copied" feedback) and `identity_popover`, bound `Cmd+N` / `Ctrl+N` (`secondary-n`) to open the Command Palette, added direct Command Palette jumps to Settings sections (Account, Appearance, Notifications, Devices, Backup, Nodes), removed the disabled `nav-edit` rail stub, added a Video Call button beside voice Call on `ContactProfile`, added per-row Copy buttons to all active MLS invite rows, and disabled `settings-username-claim` while either field is empty; bumped `< 28px` icon buttons (`message-menu`, `contact-actions`, `stack-new`) to `>= 28px`, added tooltips to message/contact action menus and Modal/Palette/Dock Close buttons, updated `palette.placeholder` from `"objects"` to `"files"`, harmonized zh-CN copy (`agent.turn.stop_tooltip`, `stack.new`), and synced all 6 beta locales across all 15 catalogues.
- Desktop Wave 2 UX polish: reordered the Settings sidebar so everyday user preferences (`Account`, `Appearance`, `Notifications`, `Devices`, `Backup`) appear above power-user/developer sections (`Nodes`, `Integrations`, `Diagnostics`) while preserving all IDs and keyboard navigation; styled expected non-error call outcomes (`Busy`, `Declined`, `Timeout`, `Cancelled`) with neutral muted styling and `Status` role instead of red `danger` alert styling (reserved for real call failures); and added the macOS `Privacy_Camera` System Settings deep-link (`x-apple.systempreferences:com.apple.preference.security?Privacy_Camera`) with camera permission denial guidance alongside `Privacy_Microphone` for 1:1 video calls across all 6 beta locales and 15 catalogues.
- Desktop UX polish across Settings, Contacts, MLS Join, Onboarding, Composer, and Calls: replaced the stale privacy-unavailable placeholder in Settings > Account > Privacy with the live open-account messaging toggle (`account.reach.set`) alongside Always relay calls; kept the Contacts open-account message dialog open in a pending state until `conversation.start.open` succeeds (surfacing inline errors on failure), bound Enter to send, and added dedicated empty-message / sending / failure copy across all 6 beta locales; removed window-blur auto-close on the MLS Join Group modal so users can switch apps to copy an invite link; validated both username and recovery phrase non-emptiness before consuming the phrase on username claim and rendered claim failures with danger Alert styling; removed the permanently disabled Reply button from contact request cards; preserved onboarding `node_url` on lookup failure and cleared it only once confirmed; preserved and restored unsent composer drafts across message edit start, cancel, and submit; aligned the app lock code sheet buttons to `[Cancel, Confirm]` with Enter-to-submit; hid the unavailable desktop biometric lock row; and displayed the video icon on failed video call retry actions.
- Core pinned to `2e1c6752396547e4e1e6d568619fbaeebb601edf` (from `92225a7759c4a564a47c23d4e8699d3d541f2b4e`; `cas-pin/2e1c67523965`, includes mid-call network-switch recovery and client idle DB CPU fix).
- Core pinned to `92225a7759c4a564a47c23d4e8699d3d541f2b4e` (from `808d8eb1880b5253be16986946b20f8bd8617e56`) and call relay privacy setting (`call.settings.get`, `call.settings.set`): wired `always_relay` into core store, events, human-only policy, SDK snapshot fetch, planner/translator, `LocalRead`/`LocalMutation` deadlines, and bridge inventory; added the "Always relay calls" toggle in Settings > Account > Privacy (default OFF, applies to the next call); updated `relay_unavailable` call failure copy and synced translations across all 6 beta locales and 15 catalogues.
- Open-account messaging UI (`account.reach.get`, `account.reach.set`, `conversation.start`, `contact.requests.reply`): added `AccountReachMode` / `AccountReachState` to core store, events, intents, and SDK planners/translators with `reach_revision_conflict` state sync and typed refusal copy (`reach_closed`, `recipient_blocked`, `recipient_policy_unavailable`, `send_cost_required`/`send_cost_rejected`, `reach_revision_conflict`), added the "Allow messages from anyone with my username" toggle in Contacts, surfaced inline unsolicited "Send message" composer on open `@username` lookup results, and synced localized strings across all 6 beta locales and 15 catalogues.
- Core pinned to `808d8eb1880b5253be16986946b20f8bd8617e56` (from `2751c90b8e4c18b12c772db0b2ac16c06b42c360`).
- Core pinned to `2751c90b8e4c18b12c772db0b2ac16c06b42c360` (from `291f94afc5d171bf2bf2f5e6605d95902aca8ce3`).
- Core pinned to `291f94afc5d171bf2bf2f5e6605d95902aca8ce3` (from `6fdc02f426843335d248c2842d6bbbdb2ca6fb22`).
- Core pinned to `6fdc02f426843335d248c2842d6bbbdb2ca6fb22` (from `d19c68ed2637dcddc39ee50e27832ddd5382d85b`) and updated the built-in onboarding preset node (`crates/ramflux-desktop-sdk/data/builtin-nodes.json`) to `https://vd2-rf.sylvode.org:8443` with operator pin `MyS7G13m4mteXpSg4ch0F4Cf7vxTv2UgXOSL8NBdMHY`.
- Core pinned to `d19c68ed2637dcddc39ee50e27832ddd5382d85b` (from `a690777a446dd4c83f568985d62608e5af3e17bc`) and 1:1 video local-bus transport wire alignment: aligned `call.transport.video_submit` (`{ call_id, frame: { version: 1, frame_id, pts_us, track_revision, config_revision, rotation, flags, reserved: 0 }, au_base64 }` with decimal string `frame_id`/`pts_us`), `call.transport.video_take` (`{ call_id, capacity: 48000 }`, nested `frame` + `au_base64` + `written` check), `call.transport.video_status`, and `call.media.set_video` byte-for-byte with Core, handled all finalized `response.body.code` values (`0` admitted, `9` / `not_ready`, `32` dropped -> IDR, `33` keyframeNeeded -> IDR, `34` tooFast, `35` invalidFrame, `36` notEnabled, `37` handleClosed -> stop pump, `38` busy, `39` bandwidthLimited -> IDR) without tearing down voice transport, added `au_base64` log redaction in `Effect::Debug` and `app_log::redact`, and added unit tests covering `0`, `9`, `not_ready`, and `32..=39`.
- Core pinned to `a690777a446dd4c83f568985d62608e5af3e17bc` (from `bd16a383d76330455151b15062796e9039d300e7`), MLS group readiness, retryable refusals, and `mutation_refused` handling: parsed optional `readiness` (`ready`, `reasons`) and `roster_ready` (preserving nullable `owner`) on `group.list`, `group.info`, and `group.refresh`, displayed a calm "Joining / Syncing…" status in the group list, conversation header/banners, and info panel when a group is not yet ready, parsed `error.details.retryable` and `error.details.retry_after_s` (never relying on `retry_after_ms`) on `not_ready`, `policy_not_ready`, and `catch_up_running` refusals without treating them as hard errors, handled `group.event` `mutation_refused` by clearing pending edit/reaction state and showing a dismissible non-fatal notice, accepted `state == "queued"` from `group.message.edit` and `group.message.react`, kept `group.owner.transfer` strictly owner-device-initiated, and synced localized copy across all 6 beta locales and 15 catalogues.
- 1:1 video calls UI, signaling, and local-bus video transport client: extended `Call` state with `video_negotiated`, `local_video_enabled`, and `peer_video_enabled` (defaulting to `false` when absent), added `video` opt-in on `StartCall`/`AnswerCall` and human-only `SetCallVideo` policy enforcing that local camera is activated only by explicit local user action while active and video-negotiated (peer video signaling never enables local camera), wired `call.transport.video_submit`, `call.transport.video_take`, `call.transport.video_status`, and `call.transport.set_video` gated cleanly on `daemon.status.call_video_transport` with 48,000-byte AVCC AU cap, `0..=3` rotation bounds, 25 ms minimum PTS spacing (no 80 ms upper bound), `keyframe_request_revision` tracking, non-blocking error isolation, and `au_b64`/`video_au_b64` log redaction, added DM header Video call action, incoming video Accept with video / Accept audio only / Decline actions, active call remote video surface with avatar fallback, local preview PiP, Camera On/Off toggle, and synced localized copy across all 6 beta locales and 15 catalogues.
- Notifications, device pairing, agent turn stop, pending-send reconciliation, and local settings hardening: added defense-in-depth `ramflux://group/join?l=` link redaction in `notify::compose`, hardened `desktop-settings.json` persistence with `0700` directory / `0600` exclusive temp-file / `sync_all` atomic rename and symlink refusal, wired `agent.turn.stop` with an inline Stop button in both DM and MLS group headers when an AI agent is actively replying, wired `conversation.send.pending` and `conversation.send.status` into account snapshot outbox reconciliation on reconnect/unlock, added native device-pairing SDK request builders, link-code parser, confirmation QR encoder, 1-based 1–64 SAS symbol strip, `setup` attended credential arming, silent `Busy` retry-once and proposal-hash verification helpers, removed the `DevicePairingApproval` gap on `Area::Devices` (keeping web-device approval gapped on `WebDeviceFacts`), and synced localized copy across all 6 beta locales and 15 catalogues.
- 1:1 voice calls over `rf daemon` local bus: replaced legacy media session plumbing with live PCM transport (`call.transport.push_pcm`, `call.transport.take_pcm`, `call.transport.status`, `call.transport.close`) carrying 48 kHz mono 20 ms signed native-endian `i16` frames encoded as unpadded base64url, enabled `call.invite` and `call.answer` whenever the daemon exposes the call API, wired cpal capture/playback with zero-fill mute and clean teardown on call end or account lock/detach, mapped daemon `failure_reason` values to localized messages, and redacted `pcm_b64`, `bytes_base64`, `frame_b64`, and ICE/SDP fields in `Effect::Debug` and `app_log::redact`.
- Own and contact avatars: wired strict `profile.avatar.{get,set,remove}` (canonical standard base64 PNG encoded via the reusable `64..=512 px` / `<= 40,960 B` EXIF-stripped encoder, non-null `expected_revision` defaulting to `{"writer_epoch":"0","seq":"0"}`, fresh frame `operation_id`, and `profile.avatar.changed` stream updates) and `contact.avatar.get`, added an account-scoped private SHA-256-keyed avatar cache evicted on updates/removal/contact block or removal/account lock, displayed own avatar with file-picker upload, confirmed removal, and conflict reload in Settings > Account and the navigation rail, displayed contact avatars with initials fallback in conversation rows, DM headers, contact profiles, and call views, and added localized copy across all 6 beta locales synced to all 15 catalogues.
- MLS groups (desktop G3): completed owner/admin lifecycle UI (2-step owner transfer, name-typed group dissolve, owner leave choice dialog, dissolved read-only banner with unverified-closer zero-attribution guard, banned members panel with unban confirmation, pending join cancellation, and fail-closed admin/owner invite gates on both UI and policy layers), added DM invite Join card with raw invite-link redaction in chat list and notification previews, added reusable static square PNG avatar encoder (`64..=512 px`, `<= 40,960 B`, EXIF stripped) with group avatar set/clear controls, wired group message edit, reactions, admin delete, group attachment upload (`kind: "group"` -> `group.send`), hosted-agent group membership and confirmed `/new` reset, and added the six localized account-restore group status strings across all shipped locale catalogues.
- MLS groups (desktop G2): wired all 34 MLS group and hosted-agent group methods plus the two identity verification methods (`conversation.security`, `contact.trust.accept_change` with `pending_anchor` / `{accepted: true}`) against core `bd16a383d`, replaced `group.push.set` with `group.settings.set {group_id, push}`, enforced the 30 s deadline cap and frame `operation_id` on all 7 op/deadline methods (`group.join`, `group.join.cancel`, `group.requests.decline`, `group.role.set`, `group.owner.transfer`, `group.dissolve`, `agent.group.join`), enforced admin/owner-only `group.invite.create`, updated parsers and store reducers for dissolved groups, avatars (`group.avatar.{get,set,clear}`), banned lists (`group.bans.list`), message edits and reactions (`group.message.{edit,react}`, `post_edited`/`reaction`/`dissolved` events), routed live `group.event` stream frames into the MLS store, and merged MLS groups into the main conversation list sorted by `last_activity_at` with snippet preview, unread/mention badges, mute state, and dissolved status.
- MLS groups (desktop G1): synced `next` (core pinned to `bd16a383d`), deleted the legacy sender-key group module (directory, new-group dialog, members dock, inline rename, governance/rename moments, legacy group policies, plans, sync translator, `s05_group_*` scenarios, and orphaned locale keys), removed the `shows_mls_groups` and `is_mls_group` visibility/live gates, and routed the Groups section and New group actions directly to the MLS group views.
- Core pinned to bd16a383d76330455151b15062796e9039d300e7 (from 0ae75fd48fa0520f2f7c42b0255e29a1cb1fd5dc), including the vendored `rtc-rtp` and `rtc-media` crates. Interface changes followed:
  - Groups move to the MLS group interface. The old group calls are gone: `group.member.add`, `group.member.kick`, `group.name.set`, `group.invitation.accept`/`decline` and `group.invitations.list`, plus the old `group.member.remove`, `group.role.set` and `group.send` bodies and the `group.changed`, `group.invitation` and `group.message.received` events. The group list now comes from `group.list`, history from `group.history` (older pages by `before_log_seq`), live updates from `group.event`, sends from `group.send {group_id, text}` and the read mark from `group.mark_read`. Leaving uses `group.leave {group_id}`; a leave the group's pacing holds back (`rate_limited`) shows "Leaving…" instead of an error. A group post is sent as a plain call and appears with the next history read (no local echo yet). Creating (New group… in the conversation list and the Groups section), renaming, adding, removing or changing the role of members, answering invitations, and in group conversations attachments, reply, edit, delete, mute and the disappearing timer are visibly disabled and refused until the new group screens land (GROUP-MLS-UI).
  - Calls: `call.media.session` and the key exchange call actions are gone. Starting and answering a call are shown as not available in this build until the new call transport lands (CALL-TRANSPORT); a media session request is refused locally. Incoming calls still ring and can be declined.
  - PRX history erase: the daemon's `prx.history.erase.changed` events show in the conversation as "Erasing… you will be notified", "Erased" (with a local notification) or a failure with Retry, which sends the delete for everyone that started the erase again under the same retry key.
  - A refused credential prompt (`credential_input_refused`) reads "Input was cancelled or refused; try again."
  - PRX `field_invalid` on agent profile text reads the daemon's forwarded `details` (`field` and `message`) and names the field (name, description, avatar or prompt) that was not accepted; any other field gets "PRX rejected one of the values." The raw message or key is never shown.
  - Built-in nodes come from one checked-in data file (`crates/ramflux-desktop-sdk/data/builtin-nodes.json`, the same shape on every client). The node step lists the Ramflux test node first, as an onboarding preset (not as the SDK's `builtin_nodes`, which take full node profiles): picking it looks the address up like a typed one and fills its operator pin, so Trust is offered only when the node's key matches the pin and the daemon refuses any other key.
- Core pinned to 0ae75fd48fa0520f2f7c42b0255e29a1cb1fd5dc (from 76efcd46438b852b63054db4435188ce7cc0b0c1). No bus method or event changed (header and method table identical), so no desktop code changes; this core sends the terminal `app_locked` stream close that live updates follow.
- App lock lifecycle: the daemon starts the auto-lock countdown only from the client's lifecycle report, and the report now follows whether the window is shown, not whether it has the focus. A hidden window (minimized, the app hidden, fully covered, on another desktop, or behind the lock screen or a sleeping display) reports `background` to every open account and a shown one `foreground`; a window that only lost the focus reports nothing. The system going to sleep reports `device_locked` at once (no settle wait), and the wake reads the window's state again. `background` and `device_locked` start the same countdown, so one is never reported over the other.
- Event stream: a subscription the daemon drops without a lag notice (the stream connection closes after it was open, as when an unread backlog grows too large) is no longer counted as a lost connection. It reopens from the head (at once, then with a backoff that doubles up to 30 s while drops repeat with nothing delivered) and everything is read again; it never locks the account and is not taken for the app lock's terminal close. A `stream.lagged` notice with reason `backlog_overflow` is handled the same way (`bus::stream::RESUBSCRIBE_REASONS`); any other lag notice still resumes from the last applied entry.
### Added

- Live updates follow the daemon's terminal stream close. A `stream.lagged` frame with `terminal: true` and `reason: "app_locked"` (the account really locked, or a permission check failed) ends the account stream as `StreamEnd::Terminated` instead of a lag: the lock screen takes over for the account it names (or the session's own), no backoff retry runs while it stays locked, and a fresh subscription (from the head, with a reload; no cursor resumed) opens only once the account's lock reads open again after the account code. A close that names another account leaves this account's stream open, and every other `stream.lagged` keeps its handling: a `backlog_overflow` notice or a dropped connection still reopens from the head with its bounded backoff, but that backoff (and a late drop) never reopens a terminally closed stream. The daemon-scoped job stream tries again after its backoff. Configuring the app lock while unlocked reopens nothing.
- Settings > Backup, restore review: when the daemon asks for a new account code on what was a merge, the page no longer says the backup merges with the existing account; a restore whose install got no answer is shown in its own state (with shots in English and Simplified Chinese), and when 16 such restores are held a short message says no other restore can start until one ends. The marks file and the owned-daemon record are read only as small regular files (no symlink is followed), written through an exclusively created temporary file in a private (0700) state directory, and a mark stamped in the future counts as made now.
- Settings > Backup and the entry page, restore of a new account: the done page offers "Recover networking" (it asks first, since recovery may sign out the account's other devices) next to "Unlock with new code", with the primary action last; "Content restored" and Done appear only after the restore reports done, and a restored account's pending-networking text no longer says it updates by itself. The new account code is checked under its own field (never "can be used" beside a mismatch), and the account code, backup passphrase and recovery phrase wording follows the shared glossary in English, Simplified Chinese, Japanese, Korean, Traditional Chinese and Spanish.
- Desktop copy for the beta languages: Traditional Chinese (Taiwan usage), Japanese, Korean and Spanish now have the full interface catalogue, and Turkish, Hindi and Arabic have the copy they had before the new strings. Strings added since the last catalogue are translated in those four beta languages; Turkish, Hindi and Arabic show English for them until their translations land.
- Settings > Agents, PRX runtime panel: the runtime now shows when it is starting and when it is installed but not answering. While it starts, only "Check status" is offered, and a restart that gets no answer within 30 seconds stops waiting, reads the status once and shows the runtime as not responding. A runtime that is not responding shows one warning that says what to do, and offers "Check status", "Restart runtime" and "Uninstall" (not "Stop"). Stopping and uninstalling the runtime now ask for confirmation in words that say what will happen to your agents. While a confirmation to install, stop or uninstall the runtime is open, the other runtime buttons are disabled until it is confirmed or cancelled. "Create agent…" is no longer the strongest button while the runtime is starting, stopped or not responding. The new texts are in English and Simplified Chinese.
- Settings > Agents: a runtime restart that finishes after the 30-second wait, or after "Check status" was pressed while it ran, still makes the local service pick up the restarted runtime, so agents keep working, also after switching accounts, for up to five minutes after the restart was pressed; stopping or uninstalling the runtime, or a newer restart, cancels that (a stop or uninstall cancels it also when its confirmation is closed by switching or locking the account rather than by pressing Cancel), and locking or signing out of the account it was pressed on drops it. Switching accounts stops showing that restart as starting instead of carrying it over to the other account. Each agent in the list shows its avatar (its initial) and the "AI" marker after its name, "Remove" is shown as a quiet red action, and "No agent yet" appears only once the list has loaded. "Create agent…" is not the strongest button while no runtime is installed, and its reason now reads "You can create an agent once the runtime is running." (not shown while the runtime is starting). The uninstall confirmation says that installing again asks for the provider key, a runtime that could not be started says what to try next, and "Signed runtime updates are not available yet." is shown once. Simplified Chinese uses 运行环境 throughout and 已启用 for an active agent.
- System notifications for incoming messages on macOS and Linux. A message the daemon announces as received from the network, in a direct or group conversation the app already knows, raises one notification while the window is not the active one; a message that only changes (someone edits it, reacts to it or reads it) never does, so history, restarts, reconnects and reloads stay silent whatever time a message carries, and messages that arrived while the computer slept give one notification per conversation (the newest). Muted conversations, Spaces, your own messages, deleted messages and messages from blocked contacts stay silent, also when the mute, block or deletion comes while a notification is held back, and so do calls (on hold). Nothing at all is shown for an account whose app lock is engaged or not known yet, while the window waits for the daemon after coming back, or while no daemon is running: every notification is checked against these at the moment it appears, including one held back by the per-conversation or overall limit, and its text is composed then, at the preview level in force. An app lock that engages while the computer sleeps counts as engaged from its deadline: the time left is measured on a clock that keeps running during sleep, and what the account shows is removed when the computer wakes. After the daemon has been away, nothing is shown for an account until its app lock has been read again. When any of these becomes the case, everything that account shows or holds back is removed from the screen and the notification list; an account's notifications also go when it signs out or is removed, a conversation's when it is opened here or when the app sees it go from unread to read, and all of them when the preview level is lowered or the app quits (the quit waits at most 150 ms for the system). Three preview levels in Settings › Notifications: "No sender or message" (the default, as on the phones: only "New message"), "Sender only" and "Sender and message" (up to 160 characters of text); at the two levels that name the sender, an agent carries "(AI)" and a group message names the group (on macOS as the subtitle). Names and text are cleaned of control and text-direction characters. One notification per conversation, replaced in place; at most one new one per conversation every 15 seconds and eight per minute overall. Clicking a notification brings the app forward and opens its conversation; for a locked account the lock page comes first, and the conversation usually opens after the unlock, or switches to an open background account first. On macOS notifications come only from the app bundle, after the system's permission prompt (asked once, at the first message); a `cargo run` binary shows none, and Settings says when notifications are refused (with a button to the system's notification settings) or unavailable. On Linux, clicks and closes are accepted only from the notification server that currently owns its bus name, so another program cannot make the app forget or open a notification, and Settings says when no notification service is running. Message text is never logged.
- Settings › Notifications and Settings › Appearance: the choice lists are radio groups for assistive technology (radio role, checked state, help line as description), take one Tab stop and move with the arrow keys; the "Default" chip sits next to its name. Neutral status chips carry a thin border so they stay visible in the dark theme.

### Fixed

- Linux desktop builds: promoted `parking_lot` in `ramflux-desktop-ui` from macOS-only target dependencies to cross-platform `[dependencies]` so `app::call_audio` and call rehearsal tests compile on Linux.
- MLS groups security hardening: redacted `invite` secrets in `Effect::Debug` and `plan::plan` for `agent.group.join`, stripped `ramflux://group/join?...` invite URIs in `app_log::redact`, gated `MlsInvites` create/revoke controls and the `AdmissionNeedsOnline` invite hint on `mls_is_admin`, cleared existing composer mentions before sending `/new` in `ConfirmResetAgent`, removed blind DM auto-targeting on invite links, and failed closed on `ConfirmDissolve` when group metadata is missing.
- A media send the local service holds back for an identity change that is not accepted is never sent again by itself: the block is written into the send's outbox entry before it shows, the composer names the contact as for a text send, and no automatic path (the open pass after an unlock, the node connection coming back, the authority retry, a transfer resume, a late stop decision, a restart) issues the message send again. Only the person's own Retry does.
- Restore of a new account: the done page now offers "Unlock with new code" while the restored account is still closed (the daemon opens it only with the new account code), and it opens that account's lock page. "Recover networking" and Done stay, with the unlock action last. A merge restore, and an account the daemon already reopened, never show "Unlock with new code".
- Restore install with no answer (lost reply, timeout or broken connection after the request was sent): the app never sends the install again for that job, not from the review and not with another code. It says it does not know yet whether the restore started and offers only "Discard and check again"; discarding ends the hold on the job. The hold is the session's, not one panel's: the entry page and Settings both refuse a second install for that job, and policy refuses it from any caller. The job is marked (job id and time only, private file in the state directory) by the session before the install request is sent, not by a panel once the reply is lost, so switching accounts, closing the window or quitting while the local service installs keeps the mark, and the next session or start refuses a second install of that job. The mark is kept for 35 minutes (the 30-minute staging window plus 5 minutes), so a restart inside that window does not offer Install again; a job list showing installing, done, failed or cancelled, a refusal of the install by the local service, or the restored account appearing on the device ends it, a missing or failed list read, a lost reply or a timeout does not. The message is in English, Simplified Chinese, Traditional Chinese, Japanese, Korean and Spanish.
- Restoring a backup on a fresh install: the review now asks for a new six-digit account code for this device, typed twice, and sends it with the install (never the backup passphrase, never logged, cleared from the inputs at once). A restore into an account already on the device asks for none. If the local service still asks for the code (`restore_setup_required`), the same checked backup stays in place and the code is asked for again. After the install the page says "Content restored. Networking pending." and the account is unlocked with the new code from its row. The new texts are in English, Simplified Chinese, Traditional Chinese, Japanese, Korean and Spanish.
- MLS groups M3 round 3 (desktop, UI review and spot check): Show on the unreadable-messages banner loads as many older pages as needed, reading "Finding…" meanwhile, then scrolls to and highlights the placeholder row, or says "The messages could not be shown." when it is not in the timeline (it scrolled before the page arrived and the page then reset the scroll); every M3 confirmation opens with the keyboard focus on Cancel, Return and Space press only the focused button and only after a fresh key-down inside the dialog, so the key that opened it confirms nothing; a closed or switched-away create dialog no longer opens a group and its invite panel when a late result arrives, and no panel takes the focus from an open confirmation; closed requests and member panels drop the rows of the last group and the settings form its typed name; the invite presets show the chosen one filled with a check, like the notification picker; the refusal notices of the Members panel and the requests screen use the warning tone with its icon, like the undo refusal; the "Undone" mark can be found by the UI tests, and the scenario mock serves every row it sent as an event in later history pages (a reload no longer turned the undo row back into a plain message).
- MLS groups M3 round 2 (desktop, UI review and spot check): a lock, an account removal or an account switch closes every MLS panel, dialog and confirmation with its state, and a panel whose group details are unknown shows a neutral loading line (the requests screen no longer claims "Approval is off", the invite note is left out until the approval setting is known); the panel opened last is in front (the invite and Members panels opened from Group info were behind it); the not-admin refusal shows at the top of the Members panel and the not-head refusal of an undo shows under the banners, both with Close and kept until the next action; the request-not-found notice is neutral, has Close and goes with the next answer; the notification picker shows the current mode selected (filled, with a check) instead of disabled; an agent's post in a group carries the AI marker and a sender with no name reads "Member"; "You were removed" / "You were banned" for the local account, and the template space next to a Chinese or Japanese name is dropped in group lines and confirmation titles; a paced settings save shows the paced line with the time and Save is off, a paced refusal without a time reads "Please wait a moment and try again."; the requests entry stays in Group info when the first page failed to load, so Try again is reachable; a name over the limit is said at once and keeps Save off; Remove and Ban read destructive in the member actions; the busy text is not shown for the member whose own change is running; the members empty state sits in the list area. zh-CN: the group screens say 智能体 for agent, and the approval-off confirm button reads 关闭审批. The scenario mock's group read lists the warnings its timed events left active.
- MLS groups M3 amendments (desktop): the invite panel note follows the approval setting (new `group.invite.secret_note_open`); the host notice is dismissed with Close; the requests entry in group info is hidden when there are no requests; the local account reads "you" mid-sentence in system lines; the group Members panel has a collapsed "Technical details" disclosure (host node, size tier, latest position); the catch-up banner no longer counts toward the two-banner limit, `rejoin_needed` counts as one of them and stays critical, and rejoining after a skip uses the warning tint; a commit that arrives as a `post` event resolves the pending admin action and asks for the info re-read like the dedicated event; a stale "paced" refusal no longer shows the raw "%{time}" text.
- MLS groups catch-up banner (MLS GUI batch M3): a `rejoin_needed` warning now always wins over a running catch-up. The banner shows the rejoining text with no Skip, and the policy refuses a catch-up skip while the warning is present (typed refusal `MlsRejoining`).

### Changed

- MLS groups store (MLS GUI batch M3): a settings or membership row that comes in a history page no longer renames the group, switches approval or touches the requests list; only a live event does (an old row is old news). A commit row from either source still counts for the event-before-reply check.
- MLS groups admin and edge-state fixtures on the scenario mock (`s12_mls_groups`, MLS GUI batch M3, fixtures F3-1 to F3-13): the demo handler `mock_mls_admin` answers the new methods with the ids of the call (join requests with Ana, Ben, Chen, Dana, Eve, Scout and a nameless one, Fay by event, a queue of 230 over two pages whose second page fails once; approve, decline, paced and request-not-found answers; role changes with the event before the reply; removal and ban; settings with their events and the admission warning; the per-device mode; the catch-up skip and its late variant; void and the stale head) and brings timed events with the first refresh of a group (the warnings of F3-8 in turn, the catch-up progress of F3-7); the F2-7 news of Design and Book club now come with the second refresh. Five fillers became the M3 groups (Queue, Open house, Late catch-up, Catch-up zero, Stale head), so the list keeps its 120 rows; the M2 groups get real quotas and privacy delays; Design gains the commit rows at 240 and 250 and its roster is Ana and Chen as admins with Ben, Scout, Dana and Eve as members; Book club has 6 members.
- MLS groups catch-up, void, warnings, quota and privacy-delay states (MLS GUI batch M3), on the scenario mock only: a banner above the timeline shows the catch-up (the numbers, or the plain text when the total is 0) with Skip, which opens a dialog with the fixed sentence "Messages in the skipped range can never be read on this device." (Skip is destructive, "Keep catching up" is the default and sends nothing; the dialog is the only path to `skip: true`), "Skipping…" while the call runs, and the rejoining text that follows the reason; warning banners show in severity order, two at most plus a "+N" control that opens the rest in the group info, with Hide only for `undecryptable`, `host_unusual` and `admission_needs_online`, Show (it asks the older page and scrolls to the placeholder row of the messages this device could not read) and "Undo the change" for the rejected head commit; the head commit row of a group offers "Undo this change" to an owner or admin (a confirmation, then "Undoing…"), a row that was undone shows "Undone", and a void row names who undid the change. The composer area shows the post quota (first day, or a fifth or less left; the reset time when nothing is left) and the privacy-delay ETA; the values change only after the next group read, which follows every own send and admin reply (at most once a second). A wake that only redraws re-enables the admin entries when a paced commit may be tried again. The requester of a group that admits only while somebody is online sees the online note in the join sheet and the pending row.
- MLS groups join requests, member actions and group settings (MLS GUI batch M3), on the scenario mock only: the group info panel gains the join requests entry (with the count of the rows loaded, "more than N" while pages remain) and the settings entry for an owner or admin, the per-device notification picker in place of the read-only row (every member of a group that takes posts; "Saving…" on the chosen mode, the old mode kept when it fails), the commit quota line (on the first day, or when a fifth or less is left), the privacy-delay row, every warning row with its banner text and the admission hint (Get invite link, Open agents). The requests screen is a virtualized list, oldest first, that loads the first page once and the next within 20 rows of the end (one call per cursor, a failed page waits for Try again), with Approve and Decline each behind a confirmation that names the person (never an id; the AI marker and its note when the SDK flagged it); a row reads Approving, Adding to the group or Declining from the store and leaves only after the committed reply and the joined row (Decline after its reply); a request past its expiry reads Expired with its buttons off. The member list gains a per-row menu (owner: make admin or member, remove, ban; admin: remove and ban plain members; none on the owner row, the own row or in a read-only group) with confirmations, "Updating…" on the row, and the busy and paced texts. The settings form sends one field per call (the name after a local check, or the approval switch; turning approval off asks first, with the hint). Return does not activate any confirmation; Escape cancels.
- MLS groups admin wire plans and translators (MLS GUI batch M3), refused on a live source until the pin batch: `plan/mls_group.rs` builds the requests of `group.requests.list`, `group.requests.approve`, `group.requests.decline`, `group.role.set`, `group.member.remove`, `group.member.ban`, `group.settings.set` (one field per call), `group.push.set`, `group.catch_up` (always `skip: true`) and `group.void`; the epoch, action id, page generation, event counter and catch-up sequence never go on the wire. `translate/mls_group.rs` reads their replies and error frames into typed outcomes that echo the ids of the call (`not_admin{required: owner}` is `not_owner`; `paced{retry_at}`, `void_not_head{head_log_seq}`, `request_not_found`; an unknown code is generic with one code-only log line) and the `pending_join`, `catch_up`, `warning` and `void` frames of `group.event` (a void that arrives as its own kind or as a post makes the same row). The new methods are classified as network calls (the request read as a read) and are keyed. The bridge refuses every new `mls_group.*` method on a live daemon with the typed unavailable outcome.
- MLS groups admin owner (MLS GUI batch M3), core state: the account store gains an admin slot per group (one commit-producing admin action in flight: approve, role change, remove, ban, settings, void), pending commits that resolve on the event at the committed position (an event that came before its reply resolves at once; the last 64 commit positions are kept per group), join requests (paged, deduplicated by request id, `pending_join` events), the per-device push mode, the catch-up record and the warning set. Every M3 call carries the account epoch (it survives the clearing that a lock or a removal does and moves with it) and an action id; an outcome whose epoch, group, slot or action differs is dropped. A `group.info` read carries the group's event counter from when it was issued, so a late read never brings back a cleared warning or undoes a newer catch-up state; a skip result applies only while the catch-up state it started from is unchanged; a requests page asked before the last reset is dropped. The policy gates every M3 call by role, read-only state, the admin slot, commit pacing and in-flight marks. The head commit is derived from the loaded timeline. Join request and member ids print as `<id>`. Nothing is sent from the store: the follow-ups are reads.
- MLS invite panel (MLS GUI batch M3): the "30 days" duration preset is gone because the group host refuses an invite older than 7 days; the presets are 1 day and 7 days (the default).
- MLS groups screens (MLS GUI batch M2, r4), on the scenario mock only (`--source mock`, scenario `s12_mls_groups`, fixtures F2-1 to F2-10): while the app runs on the mock, the Groups route shows the new MLS groups list (virtualized, paged by cursor, with unread counts and the last post) in place of the old directory; on a live daemon nothing changes. New group (name 1 to 64 characters, approval on by default), the invite panel (any member may create invites; presets of 1, 7 and 30 days and 1, 10 and 100 uses; "Copy link" copies on the tap only, and the desktop has no clipboard expiry, so the entry stays until something else is copied), the join sheet (the link is checked locally and passed verbatim; one call per tap, an attempt number, the outcome of an older attempt is recorded but not shown; pending requests are read from `group.join.pending`), the group chat (history in pages of 50 with the floor line, send states sending, queued, delayed and not sent with Retry as the only way to send again, delete for everyone with a confirmation, a read-only banner after leaving, removal or a ban, a refresh action, mentions from the loaded members), the info panel and the member list (role headers, AI marker from the SDK flag, "Member" for a missing name, search that loads the remaining pages). A used-up daily limit takes the composer away until it resets, with a timer that only redraws. The developer panel shows "mock calls" per method. Join links never print: they travel as a secret field of the request and `Debug` of an effect redacts them.
- MLS groups wire plans and translators (MLS GUI batch M2, r4): `plan/mls_group.rs` builds the requests of `group.list`, `group.info`, `group.create`, `group.invite.create`, `group.invite.list`, `group.invite.revoke`, `group.join` (the link only; the attempt number never goes on the wire), `group.join.pending`, `group.members`, `group.history`, `group.send`, `group.refresh`, `group.mark_read`, `group.message.delete` and `group.leave`; `translate/mls_group.rs` reads their replies, error frames and `group.event` frames (`post`, `post_state`, `post_deleted`, `membership`, `settings`, `join_result`, `read`; other kinds are skipped without logging their payload). The bridge refuses every `mls_group.*` method on a live source with the typed unavailable outcome until the pin batch, and `group.event` is not subscribed yet, because five of the wire names exist at the current pin with the old shapes.
- MLS groups on the MLS surface (MLS GUI batch M2, method table r4), model and store: the account keeps the group list, member pages, the invites it created, the join owner (one call per explicit tap, an attempt number, pending requests held in memory only) and bounded timelines (600 posts, the three most recent groups) in memory, projected into an `mls:<group_id>` conversation context. Own posts carry the states sending, queued, delayed, and not sent; a not-sent post is sent again only by the Retry tap, which makes a new send with a new local id. Invite links never print. The AI marker is merged in the data layer and never dropped once the SDK said it. The old `group.*` module is unchanged; nothing calls the new methods on a live daemon (the pin does not change). A post that is queued or delayed and has a post id survives the eviction of its timeline, so a later `failed` still shows the Not sent bubble; a lock through an account update clears the MLS state; the picked mentions live in the account's state (not in the view), are spent only by an accepted send and go with a lock or removal; a post state that arrives before the send reply is applied by the reply; mark-read is sent once per position.
- Direct-chat identity on the MLS surface (MLS GUI batch M1): a contact's identity is `Verified`, `Tofu` (first seen on this device, no badge) or `Changed`, read with `contact.verification.status` and announced by `contact.identity_changed`; a direct conversation's encryption is read with `conversation.security` (and again on `conversation.devices_changed`). A changed identity shows a header banner with Review (no dismiss), a warning glyph on the conversation row, a service line in the timeline and, in the contact profile, an Encryption section. Review opens the identity change sheet, the only place a change is accepted (`contact.trust.accept_change`): one click, on the anchor the sheet displayed; a newer anchor re-renders the sheet and needs a new click; the pending change is cleared on success only if it is still the accepted one. A send refused with `identity_change_pending` stays a failed message and the composer asks to review the change; nothing is sent again by itself. A call to a contact with a waiting change opens the sheet. The new methods and events are driven on the scenario mock (`--source mock`, scenario `s04_safety`, fixtures F1-1 to F1-10); the wire plans and translators are first run against a real daemon when the core pin moves (the pin does not change here).
- Core pinned to 76efcd46438b852b63054db4435188ce7cc0b0c1 (from 761017e7ed7e8f4eb6a54cf30cf1bd73e6885436): send status and pending queue, transfer lifecycle, avatars, K4 backup and restore, and the subscription open fix arrive in the core. No desktop code changes: the new bus methods are not wired yet, and no method the desktop calls was removed or changed shape.
- Core pinned to 761017e7ed7e8f4eb6a54cf30cf1bd73e6885436 (from e2fea7923b18d639fc3400a22113b6d82cf82994); `curve25519-dalek` moves to 5.1.0 with it, which clears RUSTSEC-2026-0620. No desktop code changes: the new bus fields are ignored for now, and global restore calls already carry no account header, as the core's app lock recovery fence expects.
- CI: both desktop test jobs build every test binary the bus alignment checker runs before the checker, so its per-command limit covers running a test only. The macOS job gets a 150 minute job limit, 75 and 45 minute limits on the test build and the workspace test step (a cold build ran past the old 30 minute limit), and saves its cargo cache even when a run fails, so the next run starts warm.
- Core pinned to e2fea7923b18d639fc3400a22113b6d82cf82994 (from 089f116572ace02f23b904eb868172d562d91a89). The call fixtures fill the new optional video fields and the new video track call action maps to no call signal (video calls are not offered on the desktop).
- App lock, from the pinned core: which closed account the lock page is bound to now follows the daemon's `engaged` flag (closed after an unlock in this daemon run) instead of reading the `cold_start` reason; an unknown flag (a refusal, an unreadable lock) still counts as engaged. A wrong account code reads "That account code is not right. 3 attempts left." (zh-CN "账户码不正确。还可尝试 3 次。") with the attempts left before exhaustion (`code_attempts_before_exhausted`), taken from the wrong-code refusal itself, which carries the counters in its body, so the count shows at once; the lock state is read again only when the attempt started a wait or exhausted the code (or the refusal carried no count). A count read before a wrong code is never shown after it. An account the app lock holds closed is named on the lock page and the account rows: its display name is read with an `account.list` that names the account, once per account whose name is not known.
- App lock: a lock state answer that would open an account the window holds locked is taken only when its `generation` is not older than the one that locked it (a refusal requires a newer one), so a late "unlocked" answer can no longer open an account after it was locked.
- Restore from a backup refused because another account on this device is locked now says so under the restore form: "Unlock your other accounts first, then restore from backup." (zh-CN "请先解锁其他账户，再从备份恢复。"). Before, "Check backup" did nothing, and in an open account's settings the refusal marked that account as locked; a refusal now locks only the account its request named.
- Settings › Devices shows each device's private name (else "This device" / "Other device"), its platform and, for another device, the day it was last active, from the pinned core's `device.list`. Rename opens a name field under the device with Cancel and Save; Save sends a name of 1 to 64 bytes with `device.rename` and lists the devices again, and otherwise says why under the field ("Enter a name.", "This name is too long."). The "Device details are not available yet." line is no longer shown for a device that declared its platform; the unused "Last seen" string is removed. A device name is shown in its own direction, isolated from the text around it, and without directional controls or line separators, in the list and in the name field.
- Short account ids and fingerprints are set in JetBrains Mono, now bundled with the app (SIL Open Font License 1.1, see `NOTICE`), so their characters line up. In the dark theme the field outline is lighter (`#828282`) so it stays visible against the field's own fill. The page that ends a recovery shows the heading "Recover this account", the recovered-account result no longer sits under the setup steps, the wrong-code line goes away when a new code is typed, the remove dialog shows the account's avatar, and a screen reader reads the current time of the unlock wait when it moves to the line (the wait is still announced once).
- Lock pages, recovery and confirmations follow one rule shared with the other clients. A refusal on a lock page (wrong code, wait, phrase accepted, the wrong code after a recovery) is one line in the error colour with a leading alert icon, announced once (a countdown when it starts, not on each tick); on the exhausted page the line after a recovery sits directly above "Recover with recovery phrase" and its body is in the secondary colour. An account the daemon reported no name for shows the person glyph (not the initial of "Account") on the picker, the lock page and every recovery step; the short id is monospaced in the picker row and the remove dialog. Recovery step 1 is neutral: the instruction (it needs the recovery phrase and the current account code) and the caution are two plain paragraphs, no banner, and the page is titled "Recover this account" (zh-CN "恢复此账户"); the heading no longer draws a focus ring. "Add another account" is titled as such, marks the node chosen for the new account, disables "Create account" with "Add a node first." when no node is listed, and aligns "Back to accounts" with the content; the failed-session page shows the account's short id and no setup stepper. The word check says "This word is not in the recovery word list." and zh-CN says 词 throughout the ceremony and recovery; zh-CN "Lock now" reads 现在锁定. Input borders are #858585 (light) and #707070 (dark), 3:1 against the page. Screenshot programs: `desk_settings_shots` adds the unnamed picker, the acknowledged remove dialog, the recovery mismatch, the accepted phrase, the wrong code after a recovery (with tries left and on the exhausted page), the minimum window size, real-shaped account ids and a check that a page that is not in an error state shows no error element (`rfd_live` too); `ceremony_shots` and `backup_shots` take `RAMFLUX_SHOTS_WINDOW`.
- UX-FIX-01 (desktop), closing round (lead decision 10.18): recovery asks for no fingerprint ceremony. The typed fingerprint field, its match and mismatch lines and its check before "Recover account" are gone; the form asks only for the 24 words and the account code, and the confirm still carries the fingerprint the daemon named for the running recovery (the request policy refuses any other). The fingerprint is shown only under a collapsed "Technical details" on the form. Every recovery step (start, form, checking, result, end) starts with the account row: initial, name ("Account" when unknown) and the short id line. The titles are neutral: "Recover with your recovery phrase" and "Enter your recovery phrase" (zh-CN "使用恢复短语恢复账户", "输入恢复短语"); four fingerprint strings are removed from every catalogue. `recovery_ui`, `recovery_zh_ui`, `ceremony_sdk`, `ceremony_shots` and the board capture recipe follow; `desk_settings_shots` adds the recovery steps (lock-17b to lock-17g); `rfd_live` adds the four multi-account lock checks of audit round 4 (ignored; they need a two-account template and `RAMFLUX_LIVE_APP_LOCK_CODE`).
- Screenshot coverage for UX-FIX-01 round 4: `desk_settings_shots` renders every distinct screen of lead decision 10.17 (cover with wrong code, wait and exhausted page, cover over another open account, picker, single closed account, switcher with a locked row and its lock page, add another account and its restore form, recover start); `backup_shots` (restore-hold) renders the session-failed page with one and with two accounts and the pages it leads to, and drives the fake daemon's lifecycle so the account list is read again. Shot clicks fail when the target is not on screen. Skipped live tests write a `LIVE-TEST-SKIPPED <test>: <reason>` line past the output capture.
- UX-FIX-01 (desktop), round 4: one rule for which account the window shows, covers and binds to with several accounts (lead decision 10.17, `route::accounts`). The window-wide lock page (the cover) follows only the presented account while its app lock holds it (an engagement, or any closed account with app lock on whose reason is not `cold_start`), also after core's hard app lock closed its session; an account that is merely closed, or held but not presented, never covers an open account (R3-M1). The workspace's account switcher lists every closed person account as "Locked" with its own lock page (with "Back") and offers "Add another account"; a single closed account's lock page offers "Add another account"; the page of an account that did not load offers "Back to accounts" or "Add another account" next to "Try again", with the reason under collapsed technical details. AI participants never cover or bind (R3-F3). The lock page and its exhausted page show the short id line (decision 13); the Unlock button has no checkmark. "Add another account" shows one choice (Restore from backup, Create account) without the stepper. The session-lock tripwire scans the UI and core sources for the bare variant name. Skipped live tests write a `LIVE-TEST-SKIPPED` line past the output capture.
- Simplified Chinese: every agent string says 智能体 without stray spaces ("新建智能体", "发起多智能体聊天", "请智能体处理", "此聊天中没有智能体"), and 会话 in agent strings is 聊天 per the glossary.
- UX-FIX-01 (desktop), round 4 (UI review): the Contacts page is the one list of requests and contacts. A request card reads Block (quiet), Decline, Reply (disabled, as on iOS) and Accept (primary, rightmost); a contact row shows the name, a short id line in the account picker's `xxxx xxxx` format (never the raw id, no copy), a short "Similar name" mark where a name could pass for another's, then Message, View profile and a "…" menu with Block and Remove contact. The right column keeps Add a contact, Your contact card, group invitations and blocked participants; its Requests and Contacts blocks, the safety numbers and the "Not verified" word are gone from this page. The Strangers row is hidden while nobody waits ("1 non-contact" plural fixed). Approval cards and interventions drop the risk line, the risk fact and the spoken risk (D-7), and order Deny left, the granting action right, also in the Approvals panel, where Allow is the primary button. Allowing an agent's tool reads "Allow Orbit to: <the agent's preview> (the agent's words)"; the tool id stays in the panel. English says "local service" instead of "daemon" on every user screen (developer diagnostics keep their wording); the first-run page no longer names a Start button that is not there, the failed-start box says one thing, and the status bar reads "Local service · Waiting for unlock". A secret field's context menu lists Cut and Copy disabled and Paste enabled, masked or shown. Screenshot coverage: `design_align_shots` adds the agents roster while it loads (with and without a listed agent) and once loaded, two contacts with look-alike names on the Contacts page, and a contact row's "…" menu.
- UX-FIX-01 (desktop): the lock page names the bound account (initial, display name, "Locked") and a locked account without an app lock is met on that page, never on the entry stepper; one status line for the lock states; the remove dialog and its confirmation name the account with a short id; node trust is one page (name, one address, neutral status, collapsed "Technical details", Cancel and "Trust this node") whose press confirms a first-use pin and sends the shown key as the expected key, plain http addresses are refused; the conversation header rail is labelled and offers Files, Profile (direct chats), Members (groups) and Approvals (when applicable), with no rail or composer while no chat is selected; the Profile panel is about the peer only and the account-wide contact tools stay in the Contacts section; confirmations carry no risk badge and use the design button roles; raw daemon, transport and error-code text is never shown (generic sentence, original logged); devices read "This device" / "Other device" with ids in a disclosure; Change account code asks for the code twice; deleted messages read "You deleted this message" / "This message was deleted"; zh-CN uses 账户, 账户码 and 智能体 throughout.
- UX-FIX-01 (desktop), node trust and confirmations: a node whose key changed shows "This node's key has changed" and the only way on is the operator key ("Trust new key" asks for it, matches it exactly and pins as `operator`; Cancel leaves the pinned node alone); "Enter operator key" sits under "Technical details" for a first connection and pins as `operator` when it matches the discovered key; a node found over plain http is pinned only with its operator's key ("Use an https address." otherwise, at the trust step); a node already pinned with the same key reads "You already trust this node."; every confirmation that grants authority (approvals, agent surface actions, member and role changes, a program install, node trust) opens with the focus on Cancel; account creation says "You have one try. If a word does not match, this setup ends and you have to start again."; the Contacts section carries the account's contact tools beside the people table and shows its confirmations; tests follow the lock page, the new routes and the removed risk wording.
- UX-FIX-01 (desktop), round 2 (security audit and UI review): the three recovery words are masked with a per-field Show toggle and nothing under them repeats a word (no "Reads as", no suggestions); no secret field (account code, recovery phrase or word, backup passphrase, provider key) copies or cuts to the clipboard, masked or shown (Copy and Cut are dropped by the field's container; Paste works); the lock page, the remove dialog and the removal notice name an account by its `display_name` from `account.list`, and an account with no name reads "Account", never its id; Settings has one lock concept, "Lock now" in the App lock section (`account.app_lock.lock`, enabled only while the app lock is on), and no "Lock account" button; with several held accounts the lock page starts at the account picker ("Your accounts", one row per account with its short id and "Locked"; a row opens that account's lock page, "Back to accounts" returns, "Add another account" leads to the create and restore paths); an unmapped failure text is logged once per distinct text where the failure enters the store, never while a view renders; allowing an agent's tool request is confirmed first (focus on Cancel), denying stays one click; affirmative confirmations are no longer red; the recovery step no longer asks to compare the fingerprint with a saved one; Cancel sits left of the primary action on the creation and recovery screens; the agents loading line never sits above listed agents; the agent chat header has one profile entry (the rail's Profile) and its status line ends in an ellipsis; Approvals is on the rail only for a conversation with approvals or an agent; the local service failure page says one sentence and keeps paths and the exit status under "Technical details"; an agent's cards carry the agent marker on their sender line and agent rows an "AI" chip; contact rows and the contact page no longer show the raw id; the rail captions use the rail's inset so "Messages" fits; Change account code applies the six-digit rule before sending.
- UX-FIX-01 (desktop), round 3 (security re-audit): one lock concept everywhere. The identity popover no longer offers "Lock current account", and the error of an account that did not load offers "Try again" only (its "Lock %{name}" button is gone); no control sends `account.lock` any more, and the UI event that did (`LockPressed`) is removed. The one manual lock is "Lock now" in Settings › App lock. While an app lock is engaged on an open account, the lock page is bound to that account (with several, the one the window presented last, else the first by id), never to a session-locked account, and neither the picker nor "Back to accounts" is offered; a session-locked account with its app lock on is an account lock, met from the picker with "Add another account". The rail, the identity popover and the palette name accounts by display name, else "Account", never by id; only a label of the core id shape (`account-` and 43 base64url characters) is treated as no name.
- Screenshot programs `contacts_shots`, `peer_kind_shots` and `screenshots` run to completion again: "Message" on a contact opens the conversation itself, a group's members tool is opened by choosing the group (board C02), and the files dock is opened by its command where no conversation header is shown.
- Screenshot coverage for UX-FIX-01 round 3 (mock daemon, English and Simplified Chinese, light and dark): `desk_settings_shots` adds the lock page with and without a display name, the account picker, a row's lock page, "Back to accounts", "Add another account", the app lock holding one account beside a session-locked one, the remove dialog and its notice, and Settings › App lock with "Lock now" enabled and disabled; `design_align_shots` adds an agent's chat row and cards and the confirmation of an agent's tool request (focus on Cancel); `ceremony_shots` adds a recovery word shown with its Show toggle; `first_run_shots` adds the local-service-failed page with "Technical details" collapsed and expanded.
- Kit component alignment (boards 00B, 00D, B19b): the kit report goes from 14 to 25 of 36 components within tolerance. The security notice is its own component (`status::security_notice`: 18 px tone icon, semibold title, body in `rf-text`, 10 px gap) and also draws the key-change notice and the device-approval warning, which now wraps inside its card; the page header (`page_header::page_header`) no longer carries the generated empty slots; avatars show their initial in semibold (`avatar::avatar`); a bubble's time shares the body line's 24 px box, 1 px lower, with a 14 px receipt icon; design buttons are 80 px for a four-character label (the label measures 1 px wide) and outlined ones take their edge out of the inset; the search glyph is 16 px with the label 6 px after it at 14 px; the info and ellipsis glyphs are 18 and 20 px and the ellipsis button is 32 px; the idle segment label is `rf-secondary`. Bubble width rule: a bubble hugs its text up to `rf-bubble-max` (boards 02, B20); the 360 px of board 00B is the component frame, which the kit capture uses.
- Kit alignment, round 2: group avatars have one rendering (`avatar::avatar`): the initial in the person circle for a named group (boards 02, C02; the generated group style painted the initial in its own fill, so it was invisible in the group profile), the users glyph for an unnamed one (board 00D), and the kit measures that code. Settings, Tasks and Contacts headers use `page_header::page_header` (title style parameter; Settings keeps its 24 px title), dropping the 12 px inset of the generated header.
- The add-contact dialog's Cancel button has its own string key, `dock.contacts.add.cancel`, in every catalogue.
- `rustix` updated to 1.1.6 (RUSTSEC-2026-0486, unsound xattr buffers); the desktop reads the process user id, and a clock that keeps running during sleep, through it.
- Agent management on the pinned surface: the new-agent wizard picks the model from PRX's catalog (`agent.catalog`; a model whose provider key is not held is shown disabled with "Add the provider key first", and a reserved name is refused), an agent's model, autonomy and prompt are changed with `agent.update` on the revision `agent.get` shows (read as the form opens), and an agent is paused and resumed with `agent.pause` and `agent.resume`. A change made elsewhere ("Changed elsewhere. Review and try again.") reads the agent again; a change PRX holds for confirmation asks for it and is resent once with `confirm_high_risk`. Agent texts (persona name and responsibility, approval tool and preview, job ids) lose every Unicode format character (`Cf`). The `prx` the runtime panel runs must be named `prx` after symbolic links, and its search path entry and every folder above it must be owned by root or the process user and not group- or other-writable; the process user comes from a safe wrapper, not from the owner of `$HOME`. An install runs only the file its confirmation named (otherwise "The runtime program changed since you confirmed. Review it again."). Agent approvals and job actions are refused unless the owner is the active account. Agent creation requests in flight are kept in the settings file and polled again after a restart.
- Quitting waits for the daemon's bounded stop: up to 5 s for the answer of `daemon.stop` (it now answers after its shutdown ran, with `forced` and `overran`, which are logged) and then up to 5 s for the process to exit, before it is signalled.
- Cards on the new card runtime: refusals are read from the typed reason (`card_session_expired`, `card_session_inactive`, `card_session_limit`, `card_limit_exceeded`, `card_session_refused`, `card_session_stale`, `card_session_busy`), never from the message. A card whose session expired or was dropped (the app lock closed, sign-out, removal) keeps its last tree read-only and is opened again on the next interaction; the lock no longer suspends cards and unlocking resumes none. The two resident cards of the daemon are counted once for the whole process across accounts, 24 held cards per account stay; a call the runtime refuses for a limit frees the least recently used card and tries once more, and a second refusal shows "Too many cards are active. Try again in a moment." Every event and slot reply carries its batch (an empty one replaces the host slots only; one missing is a protocol error), a stale event applies its batch and says "This content changed. Check it and try again.", and the `validation` result is applied like an edit. An approval slot's Allow or Deny runs `grant.approve` or `grant.deny` and then `task.resolve` with the body the runtime built, unchanged (never edited, never logged); a typed refusal of the task decision says "This request changed. Review it again." and reads the task again, with no automatic retry. Image slots are read through the object API (`object.fetch`, `object.get.begin/read/finish`), checked against the slot's object and digest, kept in a private file and decoded as PNG or JPEG only (each side at most 4096, at most 4,194,304 pixels, 32 MiB decoded, one decode at a time), drawn in the box of their variant with `fit`, with the description as tooltip and name, and a click opens the full view (Escape closes); anything else shows "Image unavailable". The "daemon lacks the card runtime" probe and `backend.gap.surfaces` are gone.
- Lock page: an account whose code attempts are used up shows "Too many wrong account codes" with two actions, "Recover with recovery phrase" and "Remove from this device". Recovery keeps the account fixed and read-only; a wrong phrase restarts at the fingerprint, an accepted phrase with the wait still running returns to the lock form with its live countdown, a wrong code returns to the exhausted page, and the page lowers only on the daemon's app lock state or event. Removal asks in a dialog with an "I understand" box, sends the locked account's own id as the confirmation (secret body, never logged), and on success drops the account, its media folder and its card sessions and routes to the account list or first run. The dialog and the recovery close, and their inputs clear, when the window loses focus or the lock page's account changes. Recovery refusals the SDK does not own (`wrong_passphrase`, `unlock_retry_later`, `unlock_attempts_exhausted`) are read from the typed reason.
- Core pinned to `089f11657` (core `next`): the manifest-and-contacts key backup methods `account.backup.export` / `account.backup.import` are gone from the daemon, so the desktop drops their flows completely: the entry restore path offers only the full restore (no "Key backup" choice, file path or passphrase inputs), Settings · Account has no "Export account key backup" section, and the intents, plan builders, method constants, deadline entry, strings in every locale, the scenario step and the contract text for them are deleted. Recovery, removal and unlock fixes in the core (RECOVER-PUBPENDING-01, LEGACY-UNLOCK-01) need no client change; an agent approval closed at its deadline arrives as the existing `expired` state. `card.session.resume` at the limit now answers the typed `card_limit_exceeded`, so the untyped invalid-argument fallback is gone and a resume at the limit shows the same limit state as an open; the lock page countdown reads `code_retry_after_secs` from `account.app_lock.state`.
- Core pinned to `01174ece` (core next): recovery and removal of an app-locked account (RECOVER-LOCKED-01), card runtime batch A (typed codes, session drops, approvals, image slots), bounded daemon stop, MLS foundation (no client behaviour). `rf` is built with `--profile ffi-release` (the card runtime is always linked).
- Screenshot programs `conversation_shots`, `task_shots`, `desk_pin_shots` and `desk_pin3_shots` run to completion again: the fake daemon answers the prepared-media path (`attachment.prepare.*`, `conversation.send`), `screenshots` drops its removed conformance set, and the programs no longer wait for task event lines or the kind mark, which the SDK source stopped projecting.
- Dialogs (B11, C01, F02, E05, G24): create group, add contact, compare safety numbers, task details and approve linking a web device are modal dialogs over the dimmed window, drawn by one shared container (`modal`: scrim, card width, padding, title row with close, button row). Tab stays inside the card, and Escape or a click on the scrim closes it. Opening a dialog no longer replaces the conversation behind it. The approval dialog is drawn for a request the settings page is given; Approve stays disabled until the pairing contract exists.
- Board captures: the D33 to D38 recipe fills each wizard step's required fields before pressing Next, so D34 to D38 show their own steps and D38 captures the result line again.

- App lock: turning the lock off, or choosing a longer timeout, asks for the account code in a sheet. The code goes to the daemon's attended prompt on the shared request connection, only while that configure runs, and is zeroized on every path. The sheet closes, its code is cleared and the prompt is refused when the window loses focus, Settings closes, the lock or cover rises, or the account changes; only a weakening configure can be prompted, and the next configure starts only after the previous answer is handled. "Wrong code" is shown only on the typed `wrong_passphrase` reason; a wait after wrong codes is a live countdown with no sheet; exhausted codes route to the recovery-phrase restore on the lock screen. Code refusals no longer appear as failure text.
- Core pinned to `a897c417` (core `next`, #649). The core brings the typed app-lock code refusals (APP-LOCK-REAUTH-02, `2a8b6899`), the account-code prompt for `account.app_lock.configure` on the local bus (APP-LOCK-REAUTH-03, #649), the agent management rows (`e42182d7`) and the username witness registry (`859b5fd3`). The desktop does not use the agent or witness rows yet.

### Removed

- Safety numbers: the compare dialog and every compare, verify and mark-verified control, the stale-verification acknowledgements (new conversation, new group, add to group, call), `safety.verify` with `contact.safety_number` and `contact.verify`, the safety number of contact requests, and the safety locale keys. Boards B11, I31 and the safety part of F14 are retired by the MLS decision (their capture recipe and deviation files are removed).

### Added

- Screenshot program `mls_m3_shots` for the MLS group admin and edge states (walk list W3), light and dark, `RAMFLUX_SHOTS_LOCALE` en and zh-CN, on the mock source; run explicitly, not part of `cargo test`.
- Media in direct conversations, the desktop side of the clients' shared media rules. Pictures and videos picked together (up to 16) go as one album message with the composer text as its caption, shown as a row of tiles before Send; any other file still goes alone. Still pictures are re-encoded before they leave the device (long edge at most 2,560 px, JPEG quality 82, PNG when the source has alpha, turned upright, no EXIF, GPS or XMP, a generated `IMG_<local time>` name), written owner-only into the send's outbox; animated GIF, WebP and APNG keep their bytes (up to 15 MB); videos keep their bytes as `video/*` (up to 200 MB) with their duration and size read by a bounded MP4 header reader (no transcode, no poster); larger media goes as a file. Each item is finished with its pixels, duration, animation flag and a thumbnail (JPEG within 320 px and 16 KiB, the largest dropped first when a message passes its budget). Files may be up to 2 GiB.
- Transfer states on every file: Preparing with the share staged, Sending with the share uploaded (from the daemon's `attachment.transfer.changed` snapshots, never going back within a generation), Paused, Sent, Not sent with the reason, Cancelled; Downloading, and for received files Not downloaded, No longer available, Removed by sender (the private copy is erased at once) and Not available on this device. A send can be paused and resumed (`attachment.transfer.pause`/`.resume` for each of its files); cancelling a send that is uploading asks "Delete for everyone?" first, and before the upload it only stops the staging. A send that loses the local service waits and continues under the same operation when the stream is back. The message send carries the daemon's own budget for uploads. At most three downloads run at a time; a download whose import lease ran out while the file is still available starts once more. The refusal codes of the attachment API each read as one sentence (recipient needs an update, too many devices, too many items, storage full on the server or this device, waiting for connection, media not available yet, could not verify, couldn't send, download failed).
- Delete for everyone of a media send that has not finished, decided only from what the local service reports after the desktop's own cancel. Cancel stops the upload; a prepare already cancelled is never cancelled again (every cancel reads its state first). Any prepare that ends `fenced` proves the message never reached anyone, so it is removed with no further call; when every prepare ends `cleaning`, the send is asked again under its own operation with the exact body it went with, which can only return the stored answer, and the message is deleted for everyone with the id from that answer (or from the send's own answer), then `attachment.revoke` is sent (and sent again at the next open while a retirement is pending). Anything else shows "Not deleted for everyone. It may have reached the chat." with Retry and Remove from this device (confirmed first; anyone who already received it keeps it); a result that is not known yet shows "Deleting for everyone" and continues by itself. The confirmation reads "Delete for everyone?" with "Keep sending" as the way out, focused, and a red "Delete for everyone". Once a send may have left (a prepare recorded or the message send issued), Cancel is always Delete for everyone; before that it only stops the staging and removes the row. A send shown as not sent is never discarded locally.
- A send the desktop has to stop itself (refused `expired` or `cancelled`) goes again under a new operation only when its own cancel proves the first one never left (a prepare `fenced`); otherwise it stays under its operation as "Sending was aborted. It may have reached the chat.", with Delete for everyone and Remove from this device and no Retry.
- The media engine acts for an account only while it is open: from its stream opening to its lock (now or by timeout), the app lock, its stream ending, the local service going away, its window closing or its removal; every step checks before each call and after each wait, and nothing runs before the first open. When the account opens, one pass applies what was learned while it was closed, resumes uploads paused without the person (a lock or a restart of the local service drains them), continues deletes, sends again what waited and restarts stopped downloads. Only the person's own pause holds a send; a refused automatic resume shows nothing. A send refused because a copy of it still runs (recognised by the error code alone) resumes that copy and asks again for at most five minutes before it shows as not sent. "Waiting for connection" replaces the contact-card hint when the attachment authority is missing; the hint shows only when a retry while connected is refused again. A refusal the desktop does not know reads "Couldn't send." (its code goes to the diagnostic log only). Paused reads "Paused · 60%".
- The send outbox keeps no caption, conversation, thumbnail or picture name on disk (`entry.json`, version 2; an entry of the earlier format is deleted unread); copies are found again by a path rebuilt from the folder, never a link. A send left unfinished when the desktop closed cannot be sent again: once the account opens it is cancelled and, when that proves it never left, erased with a notice that it could not be finished; otherwise its files are listed in Files as stopped (Delete for everyone, Remove from this device) or, when it was being deleted, as not deleted for everyone (Retry, Remove from this device), behind one notice. While an account is closed its outbox is neither read nor written. Removing an account first cancels its downloads and the prepares its outbox holds and keeps its media folder from being written, then erases it.
- Downloads can be paused and resumed once the local service has the download form of the transfer pause (declared unsupported until then).
- A download held back because three already run reads "Waiting" with Cancel, and "Downloading" once it starts; a cancelled wait is never begun.
- Enter on a focused message with one received video that may be opened asks "Open in another app?", as a click on its poster does.
- Inline thumbnails of messages in the v1 format pass the same check as every other received thumbnail: only JPEG or WebP stills of at most 320 px whose header, read under fixed limits, gives the declared size; PNG previews are no longer drawn.
- A media send is recorded before it goes: its prepares are written into its own outbox entry, which must be there and readable, and only once that write completed is the message send issued. When the write fails nothing is sent and the send shows as not sent with Retry under the same operation; the prepares already made are kept, so the retry stages nothing again. An entry that cannot be read is never overwritten, a write never clears a recorded prepare or delete, and a new entry is refused when the outbox is full instead of being dropped later. Delete for everyone is recorded first too: when that write fails nothing is called and the row stays as it was. The commit point, a delete, a stop decision, the settling of an entry left by an earlier run and a removal from this device run one at a time per send, and a delete still running is never stopped and started again beside its own cancel.
- The live media scenario in `rfd_live` runs only with the harness credential vault (`RAMFLUX_LIVE_ITEST_VAULT=1`) and adds delete for everyone of a paused and of an uploading send, a paused send left when the desktop quits, and a delete confirmed just before quitting.
- How received media looks: albums as a grid with a state on each tile and one line with the actions; a single picture or video in a box sized from its declared pixels (clamped 1:2 to 2:1, 4:3 without them) that a state change never resizes; a GIF badge on animated pictures; a play mark and a duration chip (Western digits) on videos. Inline thumbnails show for this account's own messages and a contact's without the local switch, and for anyone else's only with it. A downloaded video opens in the system player after "Open in the system player?" (there is no built-in player). The private media folder of an account is erased before its removal is sent.
- Screenshot set `RAMFLUX_SHOTS_SET=media` in `desk_conversation_shots` (album bubbles of 2, 3, 4 and 7, the album send preview, every send and download state, the refusals, the video and animated bubbles and the open confirmation, in English and Simplified Chinese, light and dark), and the live media scenario in `rfd_live` (album, pause and resume, a daemon restart mid-upload; ignored, it needs a prepared root with a peer).

- `deny.toml` for `cargo deny`: advisories, bans, licences and sources policy modelled on the core, with the workspace AGPL-3.0-or-later licence allowed and the local SQLCipher exceptions of the core. Advisories outside this change are not yet ignored.
- Usernames (G08): Settings > Account shows the claimed `@name` and claims or
  changes it. The account's recovery phrase authorizes the change; it is held
  in a secret for the one call, never serialized, logged or stored, and the
  claim is authorized in process against the computer's username centre
  (bundled configuration file, `RAMFLUX_USERNAME_CENTER_*` as an override).
  Contacts > Add looks a typed `@name` up first and shows what was found
  (display name and bio when published), then "Send contact request" adds the
  contact by username. A directory that cannot be reached, or a computer with
  no username centre, shows a typed state; messaging is unaffected. A claim
  the directory has not settled within the wait shows "Still publishing" with
  a Refresh action (asked for that claim's own operation, ignoring repeats for
  two seconds), and settles when the directory reports it committed or
  aborted. Typed phrases and passphrases are cleared at once when the account
  locks or changes, the section changes, or settings open or close; claim and
  lookup state is kept per account, and answers that arrive after a lock are
  dropped.

### Fixed

- A confirmation is now bound to the account session it was raised on: switching account by any route, the daemon moving to another account, a lock of that account, or its session being replaced closes the confirmation as declined, and a confirmed action is only ever sent on the session it was reviewed on. A confirmed action that is then refused no longer leaves Settings > Agents waiting for an install that never started.
- Card sessions released just before an account's source closes are always disposed. When the first event after the close could not be delivered, the account's scope stopped before reading the disposes the source had sent last, so the daemon kept those sessions; the scope now reads its remaining commands until the bridge detaches it and still sends every dispose among them.
- Linux test suite: the PRX path tests build their folders under a base the trust rule accepts (on Linux `/tmp` is open to everyone, so the rule rightly refused everything below it; the rule itself is unchanged), the demo rehearsal scrolls a control into full view before clicking its centre (on Linux the window's title bar and border pushed the node card's "Trust" button below the window's edge), and the Linux test job builds the UI library tests before the bus alignment checker, whose per-command limit is for running a test, not for a cold build.
- The account list is read in core's shape: `accounts` holds one row
  `{id, display_name, locked}` per account, and an account is open only when
  its row says `locked: false`. The desktop read the rows as plain ids, so it
  saw no open account: every refresh of the list reported each open account
  locked and then unlocked again (a window that drew in between closed and
  reopened that account's session), and the daemon session never read the
  status of an open account. The mock local bus answers in the same shape.

### Security

- Removing an account while a send is being prepared leaves nothing in its media folder: the send importer refuses to create or write into an account's media folder that is sealed or being erased (and removes what it created or wrote when that happens meanwhile), the removal sets the cancel flag of every send running for that account in the process, and the video and animated-picture cleaners stop on that flag.
- Only one Ramflux Desktop process acts for an account's media: the engine holds an exclusive advisory lock on `.media.lock` in the account's media folder while the account is open, and releases it when the account locks, signs out, is removed or its scope ends. A process that cannot take the lock keeps the account's media shut (no media calls to the local service, no start-up cleanup of its outbox) and says once "Media is open in another Ramflux window." (zh-CN "媒体已在另一个 Ramflux 窗口中打开。"). `desk_conversation_shots` renders the notice with `RAMFLUX_SHOTS_SET=media-elsewhere`.
- Removing an account erases its media only from a process that holds the account's media lock (or takes it for the length of the removal): when another process holds it, the removal is refused with "open elsewhere" (`backend.media.open_elsewhere`) before any `attachment.*` call or file deletion, so a second window can no longer cancel a live process's prepares and downloads or delete the folder it is writing to.
- Media metadata never leaves the device unasked. A video (MP4 or QuickTime, up to 200 MB) is sent as a copy whose `udta`, `meta`, `uuid`, `prft` and `emsg` boxes and every box a player does not need are renamed `free` and zeroed, whose `mvhd`, `tkhd` and `mdhd` creation and modification times are zero, and whose timed-metadata, GPS, timecode and text tracks are zeroed with their samples; the rotation matrix, colour and codec data and every sample offset are kept, fragmented files are cleaned too, and the copy is walked again before it is sent. Animated GIF, APNG and WebP go through an allow-list cleaner (frames byte for byte; comments, plain text, XMP and other application extensions, `iCCP`, text, `eXIf`, `tIME`, `EXIF`, `XMP `, `ICCP` and the matching WebP flags are dropped). Both read hostile files with every length checked against its container and the file, bounded nesting and box counts, and fixed memory at any size. Videos and animated pictures go under a generated name (`VID_…`, `IMG_…`).
- A picture or video that cannot be cleaned (over its cap, not decodable, malformed, WebM, Matroska, AVI and the like) is never sent as media and never inside an album: the composer shows "This picture can't be sent as a photo…" or "This video can't be sent as a video…" on that item with "Send as file" (the original, as its own message after the album, marked "Original file, may include location") and "Remove", and keeps it there after Send until the person chooses. An animated picture over 15 MB is cleaned and sent as its own file after the album, and says so. A clean that fails at send time refuses the send.
- Received inline thumbnails are drawn only as JPEG or WebP stills of at most 16,384 bytes whose own header, read under fixed limits, says at most 320 × 320 and exactly the declared size; PNG and animated WebP are refused. A small file claiming a huge picture never reaches the renderer.
- Open is offered only for a received, fully downloaded file whose content checks out as an MP4 or QuickTime video (not by the sender's name or type). It is handed over as a link under a hashed name with the extension its content calls for, in the account's own folder, removed with the private copy and cleared when the account's media folder opens; the play mark shows only then, and a click on the poster opens it through the same confirmation ("Open in another app?", saying that copies outside Ramflux are not removed later).
- The reason under a refused send on the user's own bubble is drawn in the bubble's text colour (the alert glyph stays red) and wraps at the caption line height; "This file is too large to send." replaces "File is too large.".

- G10b audit round 2: a card image read always sends `object.get.finish` after a successful `object.get.begin` (also on an error or a cancelled task), so the daemon's plaintext spool never stays open; removing an account erases its pins, stream cursors, name changes and agent creations from the desktop settings file; the install confirmation is disabled when no `prx` file was found and the host refuses an install that names none; removing a locked account is sent only when the lock page's account is the dialog's. Smaller: job ids are not format-stripped, a failed card image write removes its `.part` file, and a card the runtime would not open is retried three times, then only on interaction.
- Agent cards (G10 review round 2 and security audit): a tap is rebased onto
  the desktop's own replies only when the signed version and the pressed
  node's drawn content (attributes, label, action) are exactly what the user
  saw; otherwise it is refused with the "card changed" notice. Text drafts
  merge only with a draft of the same field at the tail of a card's queue.
  Every host event the desktop drops (behind a refusal, a stale card, a
  resume on a new version, a failed resume) leaves the visible notice; events
  waiting behind a call keep the version they are valid on when the card is
  suspended. An event call frees its card whatever its reply, so an `edited`
  reply without a batch no longer holds the card. An approval draws only the
  facts the SDK verified (requester, action, scope, expiry, risk) inside a
  host frame no card can draw (heavy border, shield heading strip; the
  warning glyph is no longer a card icon); an approval without verified
  facts shows "not waiting for your decision" and no buttons, and cannot be
  answered. A link with any character outside printable ASCII is refused, not
  cleaned for display; the link sheet is dropped on suspend and resume, and
  the host is checked again right before the browser opens. Card trees,
  batches, slots, tokens, mutations and the seen node content print redacted
  in `Debug`, and the parsed secret of an event or slot call is wiped.
  `scripts/package-macos.sh` refuses a release binary whose dependency graph
  holds the card runtime crate or QuickJS, or that carries card gallery or
  QuickJS symbols.
- Agent cards (G10 review round 1): every host event and slot answer carries
  the tree state the user saw and is refused when the held tree has moved on
  (`card_changed`), except that a text draft may be re-sent on the desktop's
  own chain of replies. Tree text is drawn with bidirectional controls
  removed. A link sheet shows the host on its own line and opens only an
  https link the runtime answered `opened` for, and a modal sheet names its
  author with the AI marker.
- Agent management (G19): the PRX provider key field is now masked and kept
  out of the clipboard, and the key is trimmed before use. An agent's
  approval names the agent (from the owner's roster), the tool and the
  preview as plain clipped text marked as the agent's own words, reads its
  RFC 3339 expiry and offers no answer once expired; the answer is refused
  on an account mismatch. Agent mutations no longer carry a frame operation
  id, which the daemon refuses (`CustodySetupInvalid`). Jobs are touched
  only for a live agent of the owner. `prx` is resolved once to an absolute
  path (relative search path entries, and folders or files others can write
  or another user owns, are refused) and the install confirmation shows it.
- Agent cards: a host event that finds its card suspended is kept until the
  card has resumed and is then sent on the resumed tree (a text draft is
  rebased onto it; a tap only when the signed version is unchanged), instead
  of being consumed by the resume.

### Added

- Card sessions: a card's text drafts and taps queue behind the event call in
  flight on the card; a refused open is not asked again until the surface
  changes; a card's sessions are released when its account is removed or
  reloaded; a refused dispose can be asked again. The `card_gallery.*` strings
  are compiled in only with `--features card-gallery`.
- Card gallery and conformance (test builds only, `--features card-gallery`):
  `--card-gallery` lists every host fixture and scenario and draws each through
  the card renderer, live against the standalone card runtime; the conformance
  (checks A to C) runs from the window, and `--card-gallery-exit` runs it once
  and exits. The gallery is never part of the default or the release build.
- Fixture sync: `scripts/sync-card-fixtures.sh` copies the core's card host
  fixtures and the bundled trust package at the pinned revision into
  `card-fixtures/` with a BLAKE3 `MANIFEST.json`; copies that drift are refused.
- Demo sessions draw cards from the fixture trees for the demo surfaces that
  carry one; other demo surfaces keep their fallback text.

- Cards are drawn from the card runtime's native tree (`ramflux.card.tree.v1`,
  all 20 kinds) through the `card.session.*` bus methods. The store holds each
  card's tree and applies its mutation batches atomically (a refused batch
  leaves the tree as it was). Text is plain; images are never fetched and show
  "Image unavailable". Interactions: typed input, buttons (drafts travel with
  the press), tabs, modal sheets, link confirmation (the browser opens only
  after the runtime answers `opened`) and approvals (the desktop shows "Waiting
  for confirmation" after its verdict; it does not decide the task step yet).
  Lifecycle states (generating, submitting, consumed, closed, updated, out of
  sync, stale) follow the runtime. Sessions stay within the runtime's limits
  (two resumed, twenty-four open, least recently used first) and are suspended
  when the window is away for a minute or the app locks.
- Card runtime groundwork: the SDK builds the `card.session.*` bus requests and
  types their replies; event, slot and submit bodies travel as secret fields;
  a daemon without the runtime is reported as `backend.gap.surfaces`.

- App lock (Settings › Account › App lock, off by default): when on, the
  app asks for the account code after the chosen time in the background
  (immediately, 1 minute, 5 minutes, 15 minutes or 1 hour). The lock is the
  core's (`account.app_lock.configure`, `.state` and `.lifecycle`); while it
  holds the account closed, a lock page asks for the account code and shows
  nothing else, and the content stays covered until the lock state is known
  after the window comes back. Notices show no sender and no text. Unlock is by account code only:
  biometric unlock waits for the core.
- Named agents on the desktop (G19, AGENT-IDENTITY-01): Settings › Agents
  lists the agents the account owns, grouped as a main agent with its
  sub-agents (the sub-agent action is disabled with its reason), with
  loading, offline and failed states. The new-agent wizard collects the
  persona (name, avatar preset, what it is for), the provider and model,
  tools and limits, who may reach the agent, and reviews them. Create asks
  the account's phone to approve; the result follows the request (pending
  approval with a countdown, confirming, created, denied, expired, cancelled
  or failed with its reason).
- Agent management: edit the persona, change who may reach an agent (with
  the record's base, so a stale record is refused), remove an agent, and
  pause, resume or remove its PRX scheduled jobs.
- Agent approvals (in a conversation) are listed in the approvals dock, where
  they can be allowed or denied.
- The agents' PRX jobs are read when their panel opens, and the owned daemon
  restarts with the runtime's state directory after an install or a restart,
  so it adopts the runtime.
- The PRX runtime panel: status, install (the provider key is typed into a
  masked field, used once and never shown again), restart, stop and
  uninstall. Features the core or PRX do not offer yet show a typed
  unavailable reason instead of a control that does nothing.
- Message actions in direct and group conversations: Reply (the composer
  quotes the message; the bubble shows the quote), Edit (with the revision
  the core expects; the message is marked edited), Delete for everyone
  (confirmed on the strip) and Copy, from the message's actions button, its
  context menu or the keyboard. They use the core's conversation mutations
  (`conversation.reply`, `.edit`, `.delete`).
- Read receipts: the conversation shown is marked read through its newest
  message (`message.receipt.read`; the core routes the receipt to the
  author's device), and own messages show Read when the peer read them.
- Delete for me in a message's menu: the message leaves this device's
  conversation only (`conversation.delete` with scope `local`), with its own
  confirmation.
- A message that the peer edits or deletes updates on screen without
  reopening the conversation; a reply quote jumps to and highlights the
  message it quotes.
- Conversation names from the core (`peer_display_name` on direct rows).
- Leave group (the conversation's menu, confirmed) and group invitations
  from people who are not contacts: listed in the contacts dock with Join
  and Decline (`group.invitations.list`, `group.invitation.accept` and
  `.decline`, the `group.invitation` event).
- Usernames: Settings › Account shows the username the directory reports
  or why it is unavailable; Add contact accepts `@name`
  (`username.contact.add`).

### Changed

- Core pinned to 7f534b2f (core `next`, PRX pin 3a5a6084). The core adds the
  app-lock re-authentication with the account code, central push routes, and
  FCM parity.
- Task-step decisions on a surface are still answered through the surface's
  own actions (`surface.action`, the core's surface store and `surface.get`
  read model). This is a named interim: the card approval flow (`task.resolve`
  with its decision id and revision) replaces it with G12. Approval verdicts
  from a card stop at "Waiting for confirmation".
- Agents no longer use the AI participant credential export or the
  headless-AI account ceremony; the wizard's unlock-free flow is replaced by
  the desktop-started creation above. The bus methods are the
  AGENT-IDENTITY-01 `agent.*` set, and the daemon owned by the desktop
  adopts the PRX runtime after an install or restart (`--prx-state-dir`).

- Core pinned to 69fca252 (core `next`, PRX pin 6e39b396). The username directory is
  provisioned by `rf daemon start` from its environment (`RAMFLUX_USERNAME_CENTER_*`,
  `RAMFLUX_USERNAME_TRUST_GENERATION`); the desktop passes its environment on.
- A direct conversation's header no longer shows a member count.
- Adding a contact card confirms ("Contact card added.") also when the card
  named a contact that was already known.
- The AI marker follows the core's signed classification
  (`verified_classification`: person, AI agent, unknown); an unproven claim
  no longer draws a party as an agent.

### Fixed

- Card sessions: a resumed card is marked resumed in the pool (it was asked to
  resume again on every tap); a live window dispatches card intents through
  the account session's queue; every dispose an account sends before its
  session goes away reaches the daemon; a lost connection or a daemon restart
  forgets the held cards so they open again; nothing is resumed, re-read,
  submitted or sent while the app lock is closed; a submit whose answer is
  unknown keeps the button consumed and offers "Try again" instead of a
  refusal; a desktop-side refusal never releases a consumed button. The demo
  card trees load again (their batches named the tree schema).
- Card choice and slider inputs send the shapes the runtime accepts: a choice
  is a list of option values for every variant, and a slider value is an
  integer within its range.
- A new group takes no messages until its member adds finish: its composer says
  it is being created (RFGUI-102).
- App lock: a lock the daemon starts while the window is not in front now
  reaches the window (the closed subscription's `app_locked` refusal shows the
  lock page, and the lock state is read again when the daemon's countdown
  ends); the content stays covered until the latest foreground report is
  answered; focus changes are reported once the window settled; an unreadable
  lock state is read again with backoff while the account stays closed; a
  notification asked for during the lock opens its conversation after the
  unlock; the lock page names only a refusal of its own unlock.
- App lock: the read at the daemon's deadline is kept per account and issued by
  the session that heard the deadline (it never fired from the daemon session),
  only for an armed lock with time left; an `app_locked` refusal in an account
  session makes the daemon session list and read the locks again, so the lock
  page shows without any focus change (also for a lock sent by `rf`); the
  cover is given back when no report follows it or the daemon connection is
  lost, only covered accounts are told the window is back, and a burst of focus
  changes settles within one second.
- App lock: a lock sent by another client (`rf account app-lock lock`) now
  shows the lock page on an idle window at once. The window handles the
  daemon's `account.app_lock.changed` event on the account stream and on the
  daemon session's request connection (a locked event closes the account
  before any read; the lock is read again and the daemon session lists the
  accounts again). Another client's unlock re-arms a window in the background,
  an account is told the window is in front also when it was not covered
  (stored background or unknown), the daemon's accounts are listed again when
  an account session opens or finds its account not open, and a stream the lock
  refuses is retried with growing backoff up to 30 seconds.
- Agent approvals (G19): an approval is allowed only when the owner's roster
  holds its agent; an unknown agent can only be denied. An answered approval
  (`decided` with a decision) shows as allowed or denied.
- A PRX runtime action in Settings › Agents ends only with its own result:
  a failed background read no longer cancels an install or the daemon restart
  that adopts the runtime, a failed action reports its typed refusal, and a
  declined install confirmation clears the installing state.
- The agent roster keeps the journal cursor of the first page of a listing
  (later pages no longer move it), the pages after the first are applied, and
  a refused cursor (`journal_cursor_invalid`) is dropped and the roster listed
  again.
- Agents: a daemon restart after a runtime install or restart adopts the
  runtime from the answer to that action only, and every answer is a change,
  so an identical second restart still restarts the daemon once.
- Agents: the creation poll lives in the app, so it keeps following a
  creation while the panel is closed, and one `agent.operation.get` per
  request is in flight at a time. The roster follows the daemon's changes
  (`agent.watch`) after own changes, on reconnect and every 30 seconds, and
  reads every page of `agent.list`.
- Agents: retired agents are greyed out, and PRX refusals have their own
  wording (with a restart hint for an expired runtime credential or an
  unreachable runtime).
- New group stays in its creating state until every member has been added;
  the group conversation was shown (and a first message could be sent) while
  members were still being added, so the message reached only some of them.
- A failure banner ("Last error") no longer stays after the same operation
  succeeded (a node added after a refused attempt).
- A contact's "waiting for … to accept" row no longer stays after the
  request is no longer pending and the contact is accepted.
- The unread count no longer counts this account's own messages in the
  conversation shown (its read mark moves to the newest message).

- Attachments use the core's prepared-media path: the file is streamed into
  the daemon (`attachment.prepare.begin`, `.chunk`, `.finish`) and sent with
  `conversation.send`, in direct and group conversations, with the bytes
  moved shown as they go, Cancel and Retry. Received files are downloaded
  with Download (`attachment.import.*`) into the desktop's private media
  folder; images show inline, other files as file rows, Save copies them.
  A refused send says why; when the contact's home node is not pinned the
  row offers the contacts dock to exchange contact cards.
- Trust is a status (verified, not verified, identity changed); the safety
  number is an advanced detail. Verification reads the compared snapshot
  (`contact.safety_number`) and sends it to `contact.verify`.
- History: after the newest page only the rows changed after the read
  model's cursor are read; scrolling to the oldest shown message reads the
  older page. The conversation list shows the directory's preview while a
  conversation's history is not loaded.

- Core pinned to e39111de (the core's next head). Conversations are read
  from the message read model (`message.read`), group names are shared
  (`group.name.set`), the schema gate opens storage generation 1, and
  account creation and unlock ask for the six-digit account code. Agent
  surfaces show their fallback text until the card runtime is embedded.

### Removed

- The desktop's block renderer for agent surfaces (BlockKind blocks, patches,
  text streams, renderer conformance profiles and renderer error reports) and
  its payload translation. Surfaces are shown as their card (see Added) or
  their fallback text.
- The `RendererProfile` capability negotiation and the `surface.renderer_error`
  report: the card runtime draws every card, so there is nothing to report.
- The conformance fixtures and the scenarios that only exercised the removed
  renderer (`s11_surface_versions`, `s12_surface_limits`).
- The desktop's interim delivery-receipt sender (`message.receipt.delivered`):
  the core sends delivered receipts itself.
- The credential export of AI participants on the desktop (no request reaches
  the daemon for it any more).
- The retired one-shot attachment input (`message.submit` `attachments`), the
  object directory read and `object.get` / `object.transfer.resume`.

- Group invite and ban actions, joining by activation code, device sync
  import, the one-shot passphrase account form, the AI participant custody
  ceremony (agent creation is shown as unavailable), task event lines read
  from message text and the dormant `subscription.open` push path.

### Added

- Localisation: one JSON catalogue per locale (`locales/<tag>.json`) replaces
  the per-area two-locale YAML files; the build compiles them and fails on a
  key used in code but missing. Fifteen launch languages are selectable
  (English and Simplified Chinese complete, thirteen with English fallback
  and their own number and date formats), with BCP 47 matching of the system
  language, a locale → language → English fallback chain and CLDR plural
  rules for every category (Arabic and Russian included).
- Pseudo-locales `en-XA` (long, accented) and `ar-XB` (right to left) in
  developer builds.
- Right-to-left layout: the interface mirrors in Arabic through
  direction-aware rows, edges and chevrons; identifiers stay left to right;
  substituted untrusted text is bidi-isolated; message bubbles follow their
  content's direction. GPUI Kit components that do not mirror are listed in
  `docs/i18n.md`.
- Catalogue checks in `cargo test`: canonical catalogues with the source key
  set, unused keys, placeholder mismatches, a per-locale coverage report
  (`docs/i18n-coverage.md`) and a guard against physical edges in views.
- Design instrument (`crates/ramflux-desktop-design`): board reference
  manifest and verification, headless board captures over the mock source,
  pixel comparison with reviewed per-board deviations, token check by value
  against the design variables (`docs/design-instrument.md`).
- Design instrument wave W0: zh-CN board fixtures, attribution of
  deviations by measurement, kit component captures, the W1 work list.
- The call bar counts a call's duration on the session clock.
- Design scale (wave W1): spacing and type come from
  `ramflux_desktop_navigation::scale` (4 px grid, `rf-size-*` type sizes)
  instead of the Kit's rem-based utilities, which rendered 3.75/7.5/11.25 px
  spacing and 11.25/13.125/16.875 px type at the 15 px rem; seven `/ 16`
  rem divisors are fixed. `rf-design tokens --check` guards it in CI.
- Four screenshot programs skip with a message instead of failing when
  `RAMFLUX_SHOTS_DIR` is not set.
- Design instrument: a third accepted class, `stroke` (a centred design
  stroke against the kit's inside border, same edge colour and width, outer
  geometry within 1 px, measured), and kit regions attributed with the
  board's surroundings.
- Design checkbox and radio (board 00D): 18 px, the `rf-control` edge on
  the input fill, the `rf-primary` fill with its check, and the disabled
  `rf-surface` / `rf-line-strong` state; the checkbox keeps the UI kit's
  base checkbox for role, toggle state, focus and keyboard activation.
- Design text styles in `ramflux_desktop_navigation::scale`: each type size
  with its weight and line height (the interface face's natural line,
  measured on the boards), applied with `DesignText::design_text`; button
  labels use the button style.
- Text styles take the face of the interface language: Noto Sans SC first
  in Chinese, Japanese and Korean (the boards' `rf-font`, whose line metrics
  place CJK text 0.09 em lower than Hanken Grotesk's), Hanken Grotesk first
  otherwise.
- Design status chips and tip bars (boards 00B, 00D): chips in the neutral,
  success, warning and danger tones at 25 px; tip bars at 34 px with the
  tone's icon and one line of text. Settings notices are tip bars; the
  generated catalog `badge` is removed (one source).
- Design list row and rail item: md radius, the list row's title, time and
  preview in the design text styles, rail captions in the caption style
  ending in an ellipsis when long (the tooltip has the name). The rail's
  section items scroll in a short window, so Edit, Settings and the account
  stay reachable at the 640 x 480 minimum.
- Design message bubbles: a hand-written bubble shell (8 px above and
  below, 12 px across, the bubble radius) replaces the generated catalog
  bubble, whose empty quote, attachment and footer slots made every bubble
  12 px taller; message text on its 24 px line, the time in the caption
  style at the end of the last line, the sender in 13 px semibold, 32 px
  avatars, and the date separator at 20 px, 12 px above the day's first
  bubble.

- Linux identity: the window carries the application id
  `org.ramflux.desktop` (Wayland `app_id`, X11 `WM_CLASS`), the same id as
  the new desktop entry, hicolor icons (the macOS placeholder icon) and
  AppStream metainfo in `packaging/linux/`, checked by
  `scripts/validate-linux-metadata.sh` in CI and by a unit test against the
  macOS bundle id.
- One platform-directories module for every path: XDG config, data, state,
  cache and runtime directories on Linux (unset, empty or relative variables
  ignored), the macOS Library folders unchanged, and the conventional
  Windows locations named for later work.
- Linux release build: `scripts/package-linux.sh` produces
  `ramflux-desktop-<version>-linux-<arch>.tar.gz` and `SHA256SUMS`
  (release profile without demo scenarios, stripped with the build id kept,
  remapped build paths, file times from `SOURCE_DATE_EPOCH`); the
  `Linux release build` workflow builds x86_64 and aarch64 on Ubuntu 22.04
  from version tags or on demand, uploads artefacts and adds keyless build
  provenance on tags, and publishes nothing.
- `packaging/aur/ramflux-desktop-bin` (PKGBUILD and `.SRCINFO`) for x86_64
  and aarch64, not submitted.
- Operating-system notifications on Linux through the freedesktop interface
  with the `desktop-entry` hint, `transient` on any card that shows a name or
  text, urgency, one card per conversation and a click that opens the
  conversation; a per-device preview level (sender and text, sender only by
  default, nothing). Triggers and the Settings control come later.
- `docs/linux.md` and `docs/linux-verification.md`.

### Fixed

- Linux: the window has a title ("Ramflux"). It had none, so X11 window
  managers showed "Unnamed Window" and Wayland compositors, docks and task
  switchers an empty title.
- Linux: `scripts/package-linux.sh` finds the release binary in Cargo's
  target directory when `CARGO_TARGET_DIR` (or `build.target-dir`) is set,
  instead of failing on a missing `target/release/ramflux-desktop`.
- The first-run test for a daemon left behind by a crash no longer fails
  intermittently ("missing ElementId launch-socket"): it waits until the
  daemon's listings have routed the window before it opens Settings, so a
  late listing can no longer close Settings while the test scrolls it.
- The SDK calls tests wait on the bridge's completion notification instead of
  sampling every 15 ms, and no longer expect an exact number of `call.list`
  reads, which a recovery epoch on a loaded machine can exceed.
- The SDK calls tests no longer time out waiting for "head recovery calls":
  when the stream opens while the snapshot's `call.list` still waits for the
  schema gate, the head recovery joins that read, so only one `call.list` is
  sent. The tests waited for two. They now wait for a calls read after the
  stream subscription, answered, and a regression test forces the joined read
  through a new fake-bus answer hold.

### Changed

- Clean-up of public documentation: the manuals no longer carry internal task
  identifiers or round labels, `docs/demo.md` is a getting-started guide, and
  the example node address in the local network manual and the tests is a
  generic private one.
- The application icon is the Ramflux mark ("Flux Current") from the project
  website on every packaging path, replacing the placeholder glyph: Linux
  hicolor PNGs from 16 to 512 px plus scalable and symbolic SVGs, the macOS
  `.icns`, and a Windows `.ico`. All are generated from
  `packaging/brand/*.svg` by `scripts/generate-icons.sh`.
- On Linux a started daemon's default data folder is
  `$XDG_DATA_HOME/ramflux-desktop/rfd-data`. Data under the settings folder
  from older builds is not copied (no migrations before the beta).
- On Linux the default daemon socket is `$XDG_RUNTIME_DIR/ramflux/rfd.sock`
  (folder created 0700), unless a daemon already listens on the reference
  CLI's `/tmp/ramflux/rfd.sock`.
- On Linux the window draws no title bar of its own when the compositor
  decorates it or tiles it on every edge.
- Production code may not unwrap, expect, panic or take `std::sync` locks:
  workspace lints (`unsafe_code` forbidden, `dbg!` and `todo!` denied) and a
  deny in each crate root enforce it; a conventions test keeps every crate
  wired. The media rebind tag takes its HMAC key without a fallible call.
- The remaining `std::sync::Mutex` uses in production code (source wake,
  media engine and playback queue, app log, bus trace) are `parking_lot`
  locks.
- The demo scenarios, the mock source and the developer panel are behind the
  `demo` cargo feature (on by default for development and tests).
  `scripts/package-macos.sh` builds without it, so a packaged app carries no
  mock data and always runs on a daemon.
- CI checks the release configuration (no `demo` feature, no
  `ramflux-desktop-test` dependency), the licence header of every source
  file, and the DCO sign-off of the commits a pull request adds (earlier
  history is left as it is).
- README, data contract and demo checklist describe the current crates and
  layers; the demo checklist records where the daemon log and unlock findings
  stand.

## [0.2.6] - 2026-11-23

- Align release metadata with product version 0.2.6.

## [0.2.5] - 2026-11-22

- Version line aligned with product 0.2.5.

## [0.2.4] - 2026-11-21

- Version line aligned with product 0.2.4.

## [0.2.3] - 2026-11-21

- Version line aligned with product 0.2.3.

## [0.2.2] - 2026-11-21

- Version line aligned with product 0.2.2.

## [0.2.1] - 2026-11-17

- Version line aligned with product 0.2.1.

## [0.2.0] - 2026-11-16

First release under the shared Ramflux product version (all repos move together).
Changes since 0.1.0, at a high level:

- Settings, Diagnostics shows "Version 0.2.0 (build <commit>)" in the chosen language; every build now records its commit automatically.
- Refreshed account, device and backup settings.
- Tracks the generation-1 messaging of the product: the new message format, contact safety numbers and edit-conflict detection.

Details:

### Added

- Appearance: a theme picker (Light, Dark, Follow system) and a language
  picker (English, Simplified Chinese, Follow system) in Settings. Both apply
  at once in every window, are saved per device, and "follow system" tracks
  the operating system's appearance and preferred language. Themes are token
  sets: every `design/generated/<id>.json` the design compiler exports is
  registered at build time, with its RF roles from `rf-tokens.json`.
- Locale-aware formatting: plural messages (`one`/`other`), grouped numbers,
  percentages, sizes, date and time patterns, relative times, and label
  separators all come from the locale files. Checks fail on hard-coded
  user-visible strings and on any key-set difference between `en` and `zh-CN`.

- Event-driven desktop networking and send states: waiting messages retry only
  typed pre-acceptance refusals, show the scheduled countdown, and expire after
  ten minutes even when hidden. Manual retry is a new action; ambiguous outcomes
  retain the bus client's same-key recovery. English/Chinese light/dark state
  screenshots are generated and checked in macOS CI.

- Initial public AGPL Ramflux Desktop repository: Cargo workspace, GPUI Kit
  application entrypoint, and CI.
