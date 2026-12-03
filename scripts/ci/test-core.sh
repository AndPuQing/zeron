#!/usr/bin/env bash
# The Linux Rust tests that used to run as separate `cargo test` invocations in
# session-sync-regressions, cursor-compatibility and preview-tests, as ONE
# build and ONE nextest run (separate invocations recompiled the same
# dependency graph with different feature sets).
#
# Same coverage as the old invocations:
#   zeron-harness  every test binary (cursor-compatibility ran `-p zeron-harness`
#                  plus `--test pi_rpc` with native-fixture; native-fixture only
#                  adds the pi_rpc fixture binaries, so it is on for the whole build)
#   zeron-preview  every test binary (preview-tests)
#   zeron-doc      lib + persistence and memory regressions + attachments_roundtrip
#   zeron-sync, zeron-update   lib only (session-sync-regressions)
#   zeron-term-link   terminal transport library
#   zeron-visual, zeron-visual-gpu   script sandbox and renderer libraries
#   zeron-cli, zeron-launch, zeron-notify   `zerun`'s command line, the engine
#                  helper's start-up and the zerun-dev:// links, shared by the apps
#   zeron-engine   lib + the integration tests named below. Engine has many other
#                  integration binaries (live agents etc.) that no workflow ran, so
#                  they are listed instead of globbed to avoid compiling them.
#   voice (moved from voice-tests.yml offline-linux, which ran them as 14 separate
#   `cargo test` builds): zeron-voice-media, zeron-voice-session and zeron-orb
#                  lib, zeron-proto lib `voice` and run request tests, zeron-mcp lib, zeron-rpc
#                  device_room, engine voice_runtime and device_routing. They need no
#                  audio stack, and harness already depends on all of them.
#   zeron-voice    desktop dictation, including download and capture lifecycle
# nextest does not run doctests; these crates have none (their doc comments
# contain no Rust code blocks).
# Extra arguments are passed to nextest (the nightly job adds `--release`).
# NEXTEST_PROFILE=ci (pull requests and dev) leaves out the slow and soak tests
# that scripts/ci/nextest.toml lists; the nightly runs use the default profile.
set -euo pipefail
cd "$(dirname "$0")/../.."

# Test binaries that run nothing on Linux are left out: they would still be
# compiled and linked. Windows-only files (#![cfg(windows)]), and files whose
# every test is #[ignore]d because it needs a live service or a real CLI.
skip=" codex_availability windows_native managed_install muse_account_live pi_live real_acp_lifecycle real_quiet_survey coordinator "
tests=()
for f in crates/harness/tests/*.rs crates/preview/tests/*.rs crates/doc/tests/*.rs; do
  name="$(basename "$f" .rs)"
  [[ "$skip" == *" $name "* ]] || tests+=(--test "$name")
done
# `misc` (harness, engine and preview): the small suites, one binary each.
# The orb geometry tests live in zeron-orb's `geometry`.
for t in misc geometry session_publication restart_resume runtime_survival side_chats message_queue voice_runtime device_routing device_room big_remote_chats e2e transcript_search usage_insights plugin_services restart_hook delete_ends_run terminal_query_order registry_writes_live \
  agent_commands agent_lifecycle agents_die_with_engine launch_agents warm_start local_first cloud_rpc; do
  tests+=(--test "$t")
done

exec cargo nextest run --config-file scripts/ci/nextest.toml --locked --no-fail-fast \
  -p zeron-harness -p zeron-engine -p zeron-sync -p zeron-update -p zeron-doc -p zeron-preview \
  -p zeron-visual -p zeron-visual-gpu -p zeron-term-link \
  -p zeron-mcp -p zeron-proto -p zeron-rpc -p zeron-orb -p zeron-voice-session -p zeron-voice-media -p zeron-voice \
  -p zeron-cli -p zeron-launch -p zeron-notify \
  --features zeron-harness/native-fixture \
  --lib --bins "${tests[@]}" \
  -E '(not ((package(zeron-proto) & not (test(voice) | test(run_request_))) | (package(zeron-rpc) & kind(lib)))) & (not binary_id(zeron-engine::e2e) | test(=publish_visual_lands_in_the_live_turn) | test(=recover_stale_journal_settles_chips_in_completed_local_entries))' "$@"
