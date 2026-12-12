use serde_json::{Value, json};
use zeron_harness::saved_sessions::{SavedHistoryPart, SavedMessageRole};
use zeron_harness::{ClaudeHarness, Harness};

const SOURCE: &str = "77777777-1111-2222-3333-444444444444";
const USER: &str = "11111111-1111-2222-3333-444444444444";
const ASSISTANT: &str = "22222222-1111-2222-3333-444444444444";

fn claude_fixture(records: Vec<Value>) -> (tempfile::TempDir, ClaudeHarness, std::path::PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("projects").join("encoded-unicode-project");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{SOURCE}.jsonl"));
    let data = records
        .into_iter()
        .map(|record| format!("{record}\n"))
        .collect::<String>();
    std::fs::write(&path, data).unwrap();
    let harness = ClaudeHarness::new().with_saved_session_home(root.path());
    (root, harness, path)
}

fn user(parent: Option<&str>, id: &str, content: Value) -> Value {
    json!({"type":"user","uuid":id,"parentUuid":parent,"sessionId":SOURCE,"cwd":"/项目/a worktree",
        "timestamp":"2026-10-01T12:00:00Z","message":{"content":content}})
}
fn assistant(parent: &str, id: &str, content: Value, stop: &str) -> Value {
    json!({"type":"assistant","uuid":id,"parentUuid":parent,"sessionId":SOURCE,"cwd":"/项目/a worktree",
        "timestamp":"2026-10-01T12:00:01Z","message":{"model":"claude-sonnet-4-6","content":content,"stop_reason":stop}})
}

#[tokio::test]
async fn claude_import_keeps_citation_urls_without_treating_titles_as_paths() {
    let (_root, harness, path) = claude_fixture(vec![
        user(None, USER, json!("Read the sources")),
        assistant(
            USER,
            ASSISTANT,
            json!([{"type":"text","text":"Answer","citations":[
                {"type":"web_search_result_location","url":"https://example.com/spec","title":"Specification"},
                {"type":"page_location","document_index":0,"document_title":"unmapped.pdf","start_page_number":1}
            ]}]),
            "end_turn",
        ),
    ]);
    let before = std::fs::read(&path).unwrap();
    let source = harness
        .saved_sessions(None)
        .await
        .unwrap()
        .sessions
        .remove(0);
    let history = harness.saved_session_history(&source).await.unwrap();
    assert!(
        matches!(&history.messages[1].parts[0], SavedHistoryPart::Text(text)
        if text.contains("https://example.com/spec") && !text.contains("file://") && !text.contains("unmapped.pdf"))
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[tokio::test]
async fn claude_history_displays_server_tools_without_exposing_encrypted_results() {
    let (_root, harness, _path) = claude_fixture(vec![
        user(None, USER, json!("Use the server tools")),
        assistant(
            USER,
            ASSISTANT,
            json!([
                {"type":"server_tool_use","id":"advisor","name":"advisor","input":{}},
                {"type":"advisor_tool_result","tool_use_id":"advisor","content":{"type":"advisor_redacted_result","encrypted_content":"private-advice"}},
                {"type":"server_tool_use","id":"search","name":"web_search","input":{"query":"example"}},
                {"type":"web_search_tool_result","tool_use_id":"search","content":{"type":"web_search_tool_result_error","error_code":"unavailable"}},
                {"type":"text","text":"Done"}
            ]),
            "end_turn",
        ),
    ]);
    let source = harness
        .saved_sessions(None)
        .await
        .unwrap()
        .sessions
        .remove(0);
    let history = harness.saved_session_history(&source).await.unwrap();
    assert!(
        matches!(&history.messages[1].parts[0], SavedHistoryPart::Tool { call: zeron_proto::ToolCall::Unknown { name, .. }, is_error: false, .. } if name == "Advising")
    );
    assert!(matches!(
        &history.messages[1].parts[1],
        SavedHistoryPart::Tool { is_error: true, .. }
    ));
    assert!(!format!("{history:?}").contains("private-advice"));
    assert!(history.notice.is_none());
}

#[tokio::test]
async fn claude_offline_copy_preserves_context_and_remaps_native_identity_without_writing_source() {
    let progress = "33333333-1111-2222-3333-444444444444";
    let (root, harness, path) = claude_fixture(vec![
        user(None, USER, json!("remember turquoise")),
        json!({"type":"progress","uuid":progress,"parentUuid":USER,"sessionId":SOURCE}),
        assistant(
            progress,
            ASSISTANT,
            json!([{"type":"thinking","thinking":"reasoning"},{"type":"text","text":"remembered"}]),
            "end_turn",
        ),
        json!({"type":"content-replacement","sessionId":SOURCE,"replacements":[{"original":"old","replacement":"new"}]}),
        json!({"type":"atis-latch","sessionId":SOURCE,"atis":"native-state"}),
    ]);
    let original = std::fs::read(&path).unwrap();
    let page = harness.saved_sessions(None).await.unwrap();
    assert_eq!(page.sessions.len(), 1);
    let source = &page.sessions[0];
    assert_eq!(source.cwd, "/项目/a worktree");
    let copy = harness.copy_saved_session(source).await.unwrap();
    assert_ne!(copy.native_id, SOURCE);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        2
    );
    let records = std::fs::read_to_string(copy.locator.as_ref().unwrap())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(!records.iter().any(|r| r["type"] == "progress"));
    assert!(records.iter().all(|r| r["sessionId"] == copy.native_id));
    let u = records.iter().find(|r| r["type"] == "user").unwrap();
    let a = records.iter().find(|r| r["type"] == "assistant").unwrap();
    assert_ne!(u["uuid"], USER);
    assert_ne!(a["uuid"], ASSISTANT);
    assert_eq!(a["parentUuid"], u["uuid"]);
    assert_eq!(a["forkedFrom"]["sessionId"], SOURCE);
    assert!(records.iter().any(|r| r["atis"] == "native-state"));
    assert!(records.iter().any(|r| r["type"] == "content-replacement"));
    let history = harness.saved_session_history(&copy).await.unwrap();
    assert_eq!(history.messages.len(), 2);
    assert!(
        matches!(&history.messages[0].parts[0], SavedHistoryPart::Text(s) if s == "remember turquoise")
    );
    assert!(
        matches!(&history.messages[1].parts[0], SavedHistoryPart::Reasoning(s) if s == "reasoning")
    );
    drop(root);
}

#[tokio::test]
async fn claude_effective_chain_drops_rewound_and_subagent_messages_and_pairs_tools() {
    let abandoned = "33333333-1111-2222-3333-444444444444";
    let result = "44444444-1111-2222-3333-444444444444";
    let final_id = "55555555-1111-2222-3333-444444444444";
    let mut child = assistant(USER, abandoned, json!("subagent"), "end_turn");
    child["isSidechain"] = true.into();
    let (_root, harness, _path) = claude_fixture(vec![
        user(None, USER, json!("request")),
        assistant(USER, abandoned, json!("abandoned answer"), "end_turn"),
        assistant(
            USER,
            ASSISTANT,
            json!([{"type":"tool_use","id":"tool-1","name":"Bash","input":{"command":"pwd"}}]),
            "tool_use",
        ),
        child,
        user(
            Some(ASSISTANT),
            result,
            json!([{"type":"tool_result","tool_use_id":"tool-1","content":"/project"}]),
        ),
        assistant(
            result,
            final_id,
            json!([{"type":"text","text":"done"}]),
            "end_turn",
        ),
    ]);
    let source = harness
        .saved_sessions(None)
        .await
        .unwrap()
        .sessions
        .remove(0);
    let history = harness.saved_session_history(&source).await.unwrap();
    assert_eq!(history.messages.len(), 3);
    assert!(
        matches!(&history.messages[1].parts[0],SavedHistoryPart::Tool {output:Some(text),..} if text == "/project")
    );
    assert!(!format!("{history:?}").contains("abandoned"));
    assert!(!format!("{history:?}").contains("subagent"));
}

#[tokio::test]
async fn claude_compaction_keeps_summary_and_reports_history_boundary() {
    let boundary = "33333333-1111-2222-3333-444444444444";
    let mut summary = user(Some(boundary), USER, json!("compact summary"));
    summary["isCompactSummary"] = true.into();
    let (_root, harness, _path) = claude_fixture(vec![
        json!({"type":"system","subtype":"compact_boundary","uuid":boundary,"parentUuid":null,"sessionId":SOURCE,"cwd":"/项目/a worktree"}),
        summary,
        assistant(
            USER,
            ASSISTANT,
            json!([{"type":"image","source":{"data":"secret-base64"}},{"type":"text","text":"continued"}]),
            "end_turn",
        ),
    ]);
    let source = harness
        .saved_sessions(None)
        .await
        .unwrap()
        .sessions
        .remove(0);
    let history = harness.saved_session_history(&source).await.unwrap();
    assert!(history.notice.as_deref().unwrap().contains("compacted"));
    assert!(history.notice.as_deref().unwrap().contains("attachments"));
    assert!(matches!(history.messages[1].role, SavedMessageRole::System));
    assert!(!format!("{history:?}").contains("secret-base64"));
}

#[tokio::test]
async fn claude_large_transcript_metadata_keeps_complete_tail_records() {
    let (_root, harness, _path) = claude_fixture(vec![
        user(None, USER, json!("initial prompt")),
        json!({"type":"native-extra","data":"z".repeat(400_000)}),
        assistant(USER, ASSISTANT, json!("latest answer"), "end_turn"),
    ]);
    let page = harness.saved_sessions(None).await.unwrap();
    assert_eq!(page.sessions.len(), 1);
    let source = &page.sessions[0];
    assert_eq!(source.model.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(source.updated_at_ms - source.created_at_ms, 1_000);
}

#[tokio::test]
async fn claude_rejects_busy_torn_records_changed_root_and_oversized_sources() {
    let (_root, harness, path) = claude_fixture(vec![user(None, USER, json!("unfinished prompt"))]);
    let source = harness
        .saved_sessions(None)
        .await
        .unwrap()
        .sessions
        .remove(0);
    assert!(source.running);
    assert!(
        harness
            .copy_saved_session(&source)
            .await
            .unwrap_err()
            .to_string()
            .contains("Finish or stop")
    );
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        1
    );
    let mut forged = source.clone();
    forged.store_id = "other-root".into();
    assert!(harness.copy_saved_session(&forged).await.is_err());
    std::fs::write(&path, b"{\"type\":\"user\"").unwrap();
    assert!(
        harness
            .saved_session_history(&source)
            .await
            .unwrap_err()
            .to_string()
            .contains("incomplete")
    );
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(zeron_harness::saved_sessions::MAX_SOURCE_BYTES + 1)
        .unwrap();
    assert!(
        harness
            .saved_session_history(&source)
            .await
            .unwrap_err()
            .to_string()
            .contains("limit")
    );
}

fn local_command(parent: &str, ids: [&str; 3], name: &str, output: &str) -> Vec<Value> {
    let mut caveat = user(
        Some(parent),
        ids[0],
        json!("<local-command-caveat>Caveat: run directly in Claude Code.</local-command-caveat>"),
    );
    caveat["isMeta"] = true.into();
    vec![
        caveat,
        user(
            Some(ids[0]),
            ids[1],
            json!(format!(
                "<command-name>/{name}</command-name>\n<command-message>{name}</command-message>\n<command-args></command-args>"
            )),
        ),
        user(
            Some(ids[1]),
            ids[2],
            json!(format!(
                "<local-command-stdout>{output}</local-command-stdout>"
            )),
        ),
    ]
}

#[tokio::test]
async fn claude_history_distinguishes_native_notifications_from_user_examples() {
    let task = "<task-notification><task-id>opaque</task-id><status>completed</status><summary>Done</summary><result>One &amp; two</result></task-notification>";
    let mut records = vec![user(None, USER, json!(task))];
    records.extend(local_command(
        USER,
        ["meta", "cmd", "out"],
        "model",
        "ok\n~~~\nend",
    ));
    let mut native = user(Some("out"), "task", json!(task));
    native["origin"] = json!({"kind":"task-notification"});
    records.push(native);
    records.push(assistant("task", ASSISTANT, json!("Done"), "end_turn"));
    let (_root, harness, path) = claude_fixture(records);
    let before = std::fs::read(&path).unwrap();
    let source = harness
        .saved_sessions(None)
        .await
        .unwrap()
        .sessions
        .remove(0);
    let history = harness.saved_session_history(&source).await.unwrap();
    let messages = &history.messages;
    assert_eq!(messages.len(), 5);
    assert!(matches!(&messages[0].parts[0], SavedHistoryPart::Text(s) if s == task));
    assert!(matches!(&messages[1].parts[0], SavedHistoryPart::Text(s) if s == "/model"));
    assert!(matches!(messages[2].role, SavedMessageRole::System));
    assert!(
        matches!(&messages[2].parts[0], SavedHistoryPart::Text(s) if s == "~~~~text\nok\n~~~\nend\n~~~~")
    );
    assert!(matches!(messages[3].role, SavedMessageRole::System));
    assert!(matches!(&messages[3].parts[0], SavedHistoryPart::Text(s)
        if s.contains("Task (completed): Done\nOne & two") && !s.contains("opaque")));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

async fn copy_error(records: Vec<Value>) -> Option<String> {
    let (_root, harness, _path) = claude_fixture(records);
    let source = harness
        .saved_sessions(None)
        .await
        .unwrap()
        .sessions
        .remove(0);
    let error = harness
        .copy_saved_session(&source)
        .await
        .err()
        .map(|e| e.to_string());
    // Discovery flags exactly the sessions the import boundary rejects.
    assert_eq!(source.running, error.is_some());
    error
}

#[tokio::test]
async fn claude_oversized_transcript_imports_its_chain_from_the_newest_compaction() {
    let boundary = "33333333-1111-2222-3333-444444444444";
    let after = "55555555-1111-2222-3333-444444444444";
    // Nine ~7.5 MB pre-compaction records push the file past the source limit.
    let filler = "old-history ".repeat(625_000);
    let mut old = Vec::new();
    for i in 0..9 {
        let parent = (i > 0).then(|| format!("old-{}", i - 1));
        old.push(user(parent.as_deref(), &format!("old-{i}"), json!(filler)));
    }
    let mut summary = user(Some(boundary), USER, json!("compact summary"));
    summary["isCompactSummary"] = true.into();
    let compacted = vec![
        json!({"type":"system","subtype":"compact_boundary","uuid":boundary,"parentUuid":null,
            "logicalParentUuid":"old-8","sessionId":SOURCE,"cwd":"/项目/a worktree"}),
        summary,
        assistant(USER, ASSISTANT, json!("after compaction"), "end_turn"),
        json!({"type":"content-replacement","sessionId":SOURCE,"replacements":[]}),
    ];
    let (_root, harness, path) =
        claude_fixture(old.iter().cloned().chain(compacted.clone()).collect());
    assert!(
        std::fs::metadata(&path).unwrap().len() > zeron_harness::saved_sessions::MAX_SOURCE_BYTES
    );
    let source = harness
        .saved_sessions(None)
        .await
        .unwrap()
        .sessions
        .remove(0);
    let copy = harness.copy_saved_session(&source).await.unwrap();
    let copied = std::fs::read_to_string(copy.locator.as_ref().unwrap()).unwrap();
    assert!(!copied.contains("old-history"));
    assert!(copied.contains("compact_boundary"));
    assert!(copied.contains("content-replacement"));
    let history = harness.saved_session_history(&copy).await.unwrap();
    assert!(format!("{history:?}").contains("after compaction"));
    assert!(history.notice.as_deref().unwrap().contains("compacted"));

    // A rewind past the boundary makes old history current again; never
    // copy it with dangling parents.
    let rewound = old
        .into_iter()
        .chain(compacted)
        .chain([assistant("old-8", after, json!("rewound"), "end_turn")])
        .collect();
    let (_root, harness, _path) = claude_fixture(rewound);
    let source = harness
        .saved_sessions(None)
        .await
        .unwrap()
        .sessions
        .remove(0);
    let error = harness.copy_saved_session(&source).await.unwrap_err();
    assert!(error.to_string().contains("limit"), "{error}");
}

#[tokio::test]
async fn claude_sessions_with_only_local_commands_are_not_listed() {
    let ids = [
        "44444444-1111-2222-3333-444444444444",
        "55555555-1111-2222-3333-444444444444",
        "66666666-1111-2222-3333-444444444444",
    ];
    let mut caveat = user(
        None,
        ids[0],
        json!("<local-command-caveat>Caveat</local-command-caveat>"),
    );
    caveat["isMeta"] = true.into();
    let (_root, harness, _path) = claude_fixture(vec![
        caveat,
        user(
            Some(ids[0]),
            ids[1],
            json!("<command-name>/login</command-name>"),
        ),
        user(
            Some(ids[1]),
            ids[2],
            json!("<local-command-stdout>Login interrupted</local-command-stdout>"),
        ),
    ]);
    assert!(
        harness
            .saved_sessions(None)
            .await
            .unwrap()
            .sessions
            .is_empty()
    );

    // A prompt slash command starts a real turn and names the session.
    let (_root, harness, _path) = claude_fixture(vec![
        user(
            None,
            USER,
            json!(
                "<command-message>statusline</command-message>\n<command-name>/statusline</command-name>"
            ),
        ),
        assistant(USER, ASSISTANT, json!("configured"), "end_turn"),
    ]);
    let sessions = harness.saved_sessions(None).await.unwrap().sessions;
    assert_eq!(sessions[0].title, "/statusline");
}

#[cfg(unix)]
#[tokio::test]
async fn claude_live_session_registry_decides_whether_a_session_is_running() {
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let dead = child.id();
    child.wait().unwrap();
    let alive = std::process::id();
    // The source never answered its last prompt in every case.
    for (owners, running) in [
        (vec![], false),
        (vec![(alive, Some("busy"))], true),
        (vec![(alive, Some("idle"))], false),
        (vec![(dead, Some("busy"))], false),
        (vec![(alive, None)], true),
    ] {
        let (root, harness, _path) =
            claude_fixture(vec![user(None, USER, json!("never answered"))]);
        let registry = root.path().join("sessions");
        std::fs::create_dir(&registry).unwrap();
        for (pid, status) in &owners {
            let mut entry = json!({"pid":pid,"sessionId":SOURCE,"cwd":"/项目/a worktree"});
            if let Some(status) = status {
                entry["status"] = (*status).into();
            }
            std::fs::write(registry.join(format!("{pid}.json")), entry.to_string()).unwrap();
        }
        let source = harness
            .saved_sessions(None)
            .await
            .unwrap()
            .sessions
            .remove(0);
        assert_eq!(source.running, running, "{owners:?}");
        let copied = harness.copy_saved_session(&source).await;
        assert_eq!(copied.is_err(), running, "{owners:?}");
        if running {
            assert!(copied.unwrap_err().to_string().contains("still running"));
        }
    }
}

#[tokio::test]
async fn claude_copies_idle_sessions_that_end_with_local_commands() {
    let boundary = "33333333-1111-2222-3333-444444444444";
    let ids = [
        "44444444-1111-2222-3333-444444444444",
        "55555555-1111-2222-3333-444444444444",
        "66666666-1111-2222-3333-444444444444",
    ];
    let mut records = vec![
        user(None, USER, json!("request")),
        assistant(USER, ASSISTANT, json!("done"), "end_turn"),
    ];
    records.extend(local_command(ASSISTANT, ids, "fork", "Forked"));
    assert_eq!(copy_error(records).await, None);

    let mut summary = user(Some(boundary), USER, json!("compact summary"));
    summary["isCompactSummary"] = true.into();
    let compacted = vec![
        json!({"type":"system","subtype":"compact_boundary","uuid":boundary,"parentUuid":null,"sessionId":SOURCE,"cwd":"/项目/a worktree"}),
        summary,
    ];
    let mut records = compacted.clone();
    records.extend(local_command(USER, ids, "compact", "Compacted"));
    assert_eq!(copy_error(records).await, None);

    // An automatic compaction mid-turn leaves no command output behind.
    assert!(
        copy_error(compacted)
            .await
            .unwrap()
            .contains("Finish or stop")
    );

    // A prompt command without local output may still be running.
    let mut records = vec![
        user(None, USER, json!("request")),
        assistant(USER, ASSISTANT, json!("done"), "end_turn"),
    ];
    records.extend(
        local_command(ASSISTANT, ids, "review", "")
            .into_iter()
            .take(2),
    );
    assert!(
        copy_error(records)
            .await
            .unwrap()
            .contains("Finish or stop")
    );

    // Meta records injected mid-turn do not hide an unfinished tool call.
    let mut skill = user(
        Some(ids[0]),
        ids[1],
        json!([{"type":"text","text":"Base directory for this skill"}]),
    );
    skill["isMeta"] = true.into();
    let records = vec![
        user(None, USER, json!("request")),
        assistant(
            USER,
            ASSISTANT,
            json!([{"type":"tool_use","id":"tool-1","name":"Skill","input":{}}]),
            "tool_use",
        ),
        user(
            Some(ASSISTANT),
            ids[0],
            json!([{"type":"tool_result","tool_use_id":"tool-1","content":"loaded"}]),
        ),
        skill,
    ];
    assert!(
        copy_error(records)
            .await
            .unwrap()
            .contains("Finish or stop")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn claude_incomplete_registry_falls_back_to_the_transcript_boundary() {
    for malformed in [true, false] {
        for finished in [true, false] {
            let mut records = vec![user(None, USER, json!("request"))];
            if finished {
                records.push(assistant(USER, ASSISTANT, json!("done"), "end_turn"));
            }
            let (root, harness, path) = claude_fixture(records);
            let original = std::fs::read(&path).unwrap();
            let registry = root.path().join("sessions");
            std::fs::create_dir(&registry).unwrap();
            let owner = registry.join(format!("{}.json", std::process::id()));
            if malformed {
                std::fs::write(&owner, "{").unwrap();
            } else {
                // A failed read must not count as a confirmed missing owner.
                std::fs::create_dir(&owner).unwrap();
            }
            let source = harness
                .saved_sessions(None)
                .await
                .unwrap()
                .sessions
                .remove(0);
            assert_eq!(source.running, !finished);
            let copied = harness.copy_saved_session(&source).await;
            assert_eq!(copied.is_ok(), finished);
            assert_eq!(std::fs::read(path).unwrap(), original);
        }
    }
}

#[cfg(unix)]
fn current_process_start() -> String {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
        stat[stat.rfind(')').unwrap() + 1..]
            .split_whitespace()
            .nth(19)
            .unwrap()
            .to_owned()
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let output = std::process::Command::new("/bin/ps")
            .args(["-o", "lstart=", "-p", &std::process::id().to_string()])
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
}

#[cfg(unix)]
#[tokio::test]
async fn claude_registry_checks_start_tokens_and_preserves_known_busy_owners() {
    let start = current_process_start();
    for (token, running) in [
        (Some(start.clone()), true),
        (Some(format!("{start}-stale")), false),
        (None, true),
    ] {
        let (root, harness, _) = claude_fixture(vec![
            user(None, USER, json!("request")),
            assistant(USER, ASSISTANT, json!("done"), "end_turn"),
        ]);
        let registry = root.path().join("sessions");
        std::fs::create_dir(&registry).unwrap();
        let pid = std::process::id();
        let mut entry = json!({"pid":pid,"sessionId":SOURCE,"status":"busy"});
        if let Some(token) = token {
            entry["procStart"] = token.into();
        }
        std::fs::write(registry.join(format!("{pid}.json")), entry.to_string()).unwrap();
        let source = harness
            .saved_sessions(None)
            .await
            .unwrap()
            .sessions
            .remove(0);
        assert_eq!(source.running, running);
        assert_eq!(harness.copy_saved_session(&source).await.is_err(), running);
        if running {
            // An unrelated partial entry cannot hide an owner already observed busy.
            std::fs::write(registry.join("other.json"), "{").unwrap();
            let source = harness
                .saved_sessions(None)
                .await
                .unwrap()
                .sessions
                .remove(0);
            assert!(source.running);
            assert!(harness.copy_saved_session(&source).await.is_err());
        }
    }
}

#[tokio::test]
#[ignore = "set ZERON_IMPORT_CLAUDE_SDK to an installed SDK module; offline, isolated synthetic store"]
async fn rust_claude_copy_is_readable_by_the_official_sdk() {
    let module = std::env::var("ZERON_IMPORT_CLAUDE_SDK").expect("explicit SDK module path");
    let (root, harness, path) = claude_fixture(vec![
        user(None, USER, json!("remember turquoise")),
        assistant(
            USER,
            ASSISTANT,
            json!([{"type":"text","text":"remembered turquoise"}]),
            "end_turn",
        ),
    ]);
    let original = std::fs::read(&path).unwrap();
    let source = harness
        .saved_sessions(None)
        .await
        .unwrap()
        .sessions
        .remove(0);
    let copy = harness.copy_saved_session(&source).await.unwrap();
    let script = "const sdk=await import(process.argv[1]); const messages=await sdk.getSessionMessages(process.argv[2]); console.log(JSON.stringify(messages));";
    let result = std::process::Command::new("node")
        .args([
            "--input-type=module",
            "-e",
            script,
            &module,
            &copy.native_id,
        ])
        .env("CLAUDE_CONFIG_DIR", root.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let messages: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(messages.as_array().unwrap().len(), 2);
    assert!(messages.to_string().contains("remembered turquoise"));
    assert_eq!(std::fs::read(path).unwrap(), original);
}

#[cfg(unix)]
#[tokio::test]
async fn claude_strict_resume_rejects_missing_copies_and_a_different_native_id() {
    use futures::StreamExt;
    use zeron_harness::{CancellationToken, RunControls};
    use zeron_proto::{RunRequest, SandboxLevel};

    let (root, harness, path) = claude_fixture(vec![
        user(None, USER, json!("remember turquoise")),
        assistant(USER, ASSISTANT, json!("remembered"), "end_turn"),
    ]);
    let cwd = root.path().to_string_lossy().into_owned();
    let records = std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut record: Value = serde_json::from_str(line).unwrap();
            record["cwd"] = cwd.clone().into();
            format!("{record}\n")
        })
        .collect::<String>();
    std::fs::write(&path, records).unwrap();
    let original = std::fs::read(&path).unwrap();
    let harness = harness.with_executable(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-claude.sh"),
    );
    let source = harness
        .saved_sessions(None)
        .await
        .unwrap()
        .sessions
        .remove(0);
    let copy = harness.copy_saved_session(&source).await.unwrap();
    let controls = || {
        let (steer, rx) = tokio::sync::mpsc::channel(1);
        (
            steer,
            RunControls {
                turn: Default::default(),
                realtime: None,
                execution_lease: None,
                request_input: Box::new(|_| tokio::sync::oneshot::channel().1),
                steering: rx,
                interrupt: CancellationToken::new(),
            },
        )
    };
    let mut request = RunRequest {
        access: Default::default(),
        plan: false,
        code_mode: false,
        prompt: "scenario:happy".into(),
        cwd,
        harness: None,
        model: None,
        reasoning: None,
        model_options: Default::default(),
        sandbox: SandboxLevel::WorkspaceWrite,
        auto_approve: true,
        attachments: Vec::new(),
        resume: Some(uuid::Uuid::new_v4().to_string()),
        require_native_resume: true,
        worktree: None,
        mcp: None,
        extra_mcp: vec![],
        env: Default::default(),
    };
    let (_missing_mailbox, missing_controls) = controls();
    match harness.run(request.clone(), missing_controls).await {
        Err(error) => assert!(error.to_string().contains("missing")),
        Ok(_) => panic!("missing copy must fail before starting the CLI"),
    }
    request.resume = Some(copy.native_id.clone());
    // Keep the live mailbox open while checking identity, as the engine does.
    let (_live_mailbox, run_controls) = controls();
    let mut events = harness.run(request, run_controls).await.unwrap();
    let first = tokio::time::timeout(std::time::Duration::from_secs(10), events.next())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(first, Err(error) if error.to_string().contains("different session")));
    assert!(copy.locator.unwrap().exists());
    assert_eq!(std::fs::read(path).unwrap(), original);
}

#[cfg(unix)]
mod codex {
    use super::*;
    use futures::StreamExt;
    use std::os::unix::fs::PermissionsExt;
    use zeron_harness::{CancellationToken, CodexHarness, RunControls};
    use zeron_proto::{RunRequest, SandboxLevel};

    #[tokio::test]
    #[ignore = "requires an installed Codex CLI; uses only an isolated synthetic store, no model request"]
    async fn installed_codex_can_copy_and_reopen_synthetic_native_history() {
        for ending in [Some("task_complete"), Some("turn_aborted"), None] {
            let root = tempfile::tempdir().unwrap();
            let project = root.path().join("project worktree");
            std::fs::create_dir(&project).unwrap();
            let id = uuid::Uuid::new_v4().to_string();
            let turn = uuid::Uuid::new_v4().to_string();
            let mut records = vec![
                json!({"type":"session_meta","payload":{"id":id,"timestamp":"2026-10-01T12:00:00Z","cwd":project,"originator":"codex_cli_rs","cli_version":"0.160.1","source":"cli","model_provider":"openai"}}),
                json!({"type":"event_msg","payload":{"type":"task_started","turn_id":turn,"model_context_window":258400}}),
                json!({"type":"event_msg","payload":{"type":"user_message","message":"remember turquoise","images":[],"local_images":[],"text_elements":[]}}),
                json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"remember turquoise"}]}}),
                json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"remembered turquoise"}]}}),
                json!({"type":"event_msg","payload":{"type":"agent_message","message":"remembered turquoise"}}),
            ];
            if let Some(ending) = ending {
                records.push(
                    json!({"type":"event_msg","payload":{"type":ending,"turn_id":turn,
                    "last_agent_message":"remembered turquoise","reason":"interrupted"}}),
                );
            }
            let directory = root.path().join("sessions/2026/10/01");
            std::fs::create_dir_all(&directory).unwrap();
            let path = directory.join(format!("rollout-2026-10-01T12-00-00-{id}.jsonl"));
            let original = records
                .into_iter()
                .map(|mut r| {
                    r["timestamp"] = "2026-10-01T12:00:00Z".into();
                    format!("{r}\n")
                })
                .collect::<String>();
            std::fs::write(&path, &original).unwrap();
            let harness = CodexHarness::new().with_saved_session_home(root.path());
            let list = harness.saved_sessions(None).await.unwrap();
            let source = list.sessions.iter().find(|s| s.native_id == id).unwrap();
            assert!(!source.running);
            let copied = harness.copy_saved_session(source).await;
            if ending.is_some() {
                let copy = copied.unwrap();
                assert_ne!(copy.native_id, id);
                let history = harness.saved_session_history(&copy).await.unwrap();
                assert_eq!(history.messages.len(), 2);
                assert!(format!("{history:?}").contains("remembered turquoise"));
            } else {
                assert!(copied.unwrap_err().to_string().contains("still running"));
            }
            assert_eq!(std::fs::read_to_string(path).unwrap(), original);
        }
    }

    fn fixture(options: Value) -> (tempfile::TempDir, CodexHarness) {
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("saved-codex.py");
        std::fs::write(&executable, include_bytes!("fixtures/saved-codex.py")).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut state = json!({"thread":{"id":"original-native-id","cwd":root.path(),"name":"Original","createdAt":1,"updatedAt":6},
            "turns":(0..6).map(|i| json!({"id":format!("turn-{i}"),"status":"completed","startedAt":i+1,"itemsView":"full",
                "items":[{"type":"userMessage","id":format!("user-{i}"),"content":[{"type":"text","text":format!("prompt-{i}")}]},
                {"type":"agentMessage","id":format!("answer-{i}"),"text":format!("answer-{i}")}]})).collect::<Vec<_>>()});
        for (key, value) in options.as_object().unwrap() {
            state[key] = value.clone();
        }
        std::fs::write(root.path().join("fixture.json"), state.to_string()).unwrap();
        let harness = CodexHarness::new()
            .with_executable(executable)
            .with_saved_session_home(root.path())
            .with_graces(
                std::time::Duration::from_millis(20),
                std::time::Duration::from_millis(100),
            );
        (root, harness)
    }

    #[tokio::test]
    async fn codex_history_keeps_completed_plans_and_reviews() {
        let (_root, harness) = fixture(json!({"turns":[
            {"id":"turn-0","status":"completed","itemsView":"full","items":[
                {"type":"plan","text":"# First"},
                {"type":"exitedReviewMode","review":"No findings."}
            ]}
        ]}));
        let source = harness
            .saved_sessions(None)
            .await
            .unwrap()
            .sessions
            .remove(0);
        let history = harness.saved_session_history(&source).await.unwrap();
        assert_eq!(history.messages.len(), 2);
        assert!(history.notice.is_none());
        assert!(
            matches!(&history.messages[0].parts[0], SavedHistoryPart::Text(s) if s == "# First")
        );
        assert!(
            matches!(&history.messages[1].parts[0], SavedHistoryPart::Text(s) if s == "No findings.")
        );
    }

    #[tokio::test]
    async fn codex_forks_at_completed_boundary_and_reads_every_history_page() {
        let (root, harness) = fixture(json!({}));
        let original = std::fs::read(root.path().join("fixture.json")).unwrap();
        let page = harness.saved_sessions(None).await.unwrap();
        assert!(page.next_cursor.is_some());
        assert!(
            harness
                .saved_sessions(page.next_cursor.as_deref())
                .await
                .unwrap()
                .next_cursor
                .is_none()
        );
        let source = &page.sessions[0];
        let copy = harness.copy_saved_session(source).await.unwrap();
        assert_eq!(copy.native_id, "copy-native-id");
        assert_ne!(copy.native_id, source.native_id);
        let history = harness.saved_session_history(&copy).await.unwrap();
        assert_eq!(history.messages.len(), 12);
        assert_eq!(history.messages[10].timestamp_ms, 6000);
        assert_eq!(
            std::fs::read(root.path().join("fixture.json")).unwrap(),
            original
        );
        let calls = std::fs::read_to_string(root.path().join("calls.jsonl")).unwrap();
        assert!(calls.contains("lastTurnId"));
        assert!(!calls.contains("turn/start"));
    }

    #[tokio::test]
    async fn codex_marks_running_threads_and_never_forks_them() {
        let (root, harness) = fixture(json!({"turns":[
            {"id":"turn-0","status":"inProgress","completedAt":null,"items":[]}]}));
        let source = harness
            .saved_sessions(None)
            .await
            .unwrap()
            .sessions
            .remove(0);
        assert!(source.running);
        let error = harness.copy_saved_session(&source).await.unwrap_err();
        assert!(error.to_string().contains("still running"), "{error}");
        let calls = std::fs::read_to_string(root.path().join("calls.jsonl")).unwrap();
        assert!(!calls.contains("thread/fork"));

        let (_root, harness) = fixture(json!({"turns":[
            {"id":"turn-0","status":"interrupted","completedAt":5,"items":[]}]}));
        let source = harness
            .saved_sessions(None)
            .await
            .unwrap()
            .sessions
            .remove(0);
        assert!(!source.running);
        assert!(harness.copy_saved_session(&source).await.is_ok());
    }

    #[tokio::test]
    async fn codex_native_fork_decides_ambiguous_interrupted_boundaries() {
        for in_progress in [false, true] {
            let (root, harness) = fixture(json!({
                "turns":[{"id":"turn-0","status":"interrupted","completedAt":null,"items":[]}],
                "forkInProgress":in_progress
            }));
            let source = harness
                .saved_sessions(None)
                .await
                .unwrap()
                .sessions
                .remove(0);
            assert!(
                !source.running,
                "Missing completion time does not prove a turn is running"
            );
            let copied = harness.copy_saved_session(&source).await;
            if in_progress {
                assert!(copied.unwrap_err().to_string().contains("still running"));
            } else {
                assert_eq!(copied.unwrap().native_id, "copy-native-id");
            }
            let calls = std::fs::read_to_string(root.path().join("calls.jsonl")).unwrap();
            assert!(calls.contains("thread/fork"));
            assert!(!calls.contains("turn/start"));
        }
    }

    #[tokio::test]
    async fn codex_cursor_loops_unsupported_versions_and_oversized_frames_fail_explicitly() {
        for (options, expected) in [
            (json!({"loop":true}), "cursor"),
            (json!({"unsupported":true}), "Update Codex"),
            (json!({"oversized":true}), "limit"),
        ] {
            let (_root, harness) = fixture(options);
            let result = harness.saved_sessions(None).await;
            let error = if let Ok(page) = result {
                harness
                    .saved_session_history(&page.sessions[0])
                    .await
                    .unwrap_err()
                    .to_string()
            } else {
                result.unwrap_err().to_string()
            };
            assert!(error.contains(expected), "{error}");
        }
    }

    #[tokio::test]
    async fn codex_strict_resume_never_starts_fresh_or_accepts_a_different_id() {
        for options in [json!({"resumeError":true}), json!({"wrongResume":true})] {
            let (root, harness) = fixture(options);
            let (_steer, rx) = tokio::sync::mpsc::channel(1);
            let controls = RunControls {
                turn: Default::default(),
                realtime: None,
                execution_lease: None,
                request_input: Box::new(|_| tokio::sync::oneshot::channel().1),
                steering: rx,
                interrupt: CancellationToken::new(),
            };
            let request = RunRequest {
                access: Default::default(),
                plan: false,
                code_mode: false,
                prompt: "continue".into(),
                cwd: root.path().to_string_lossy().into_owned(),
                harness: None,
                model: None,
                reasoning: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                auto_approve: true,
                attachments: vec![],
                resume: Some("copy-native-id".into()),
                require_native_resume: true,
                worktree: None,
                mcp: None,
                extra_mcp: vec![],
                env: Default::default(),
            };
            let mut events = harness.run(request, controls).await.unwrap();
            let first = tokio::time::timeout(std::time::Duration::from_secs(5), events.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(matches!(
                first,
                zeron_proto::AgentEvent::Done {
                    status: zeron_proto::DoneStatus::Errored,
                    ..
                }
            ));
            let calls = std::fs::read_to_string(root.path().join("calls.jsonl")).unwrap();
            assert!(!calls.contains("thread/start"));
            assert!(!calls.contains("turn/start"));
        }
    }
}
