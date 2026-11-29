use devdiary::{endpoint, freeze, receipt, scope};

#[test]
fn exact_receipt_types_and_duplicate_keys() {
    let wire = include_bytes!("fixtures/wire.json");
    let source = include_str!("fixtures/receipt.json");
    for (from, to) in [
        ("\"record_id\": 17", "\"record_id\": true"),
        ("\"record_id\": 17", "\"record_id\": 17.0"),
        ("\"record_id\": 17", "\"record_id\": -1"),
        ("\"record_id\": 17", "\"record_id\": 0"),
        ("\"record_id\": 17", "\"record_id\": 17, \"extra\": 1"),
        ("\"record_id\": 17", "\"record_id\": 17, \"record_id\": 17"),
        ("collector-fixture", "wrong"),
        ("22222222", "33333333"),
        ("11111111", "33333333"),
    ] {
        assert!(
            receipt(
                source.replace(from, to).as_bytes(),
                wire,
                "collector-fixture"
            )
            .is_err()
        );
    }
}

#[test]
fn no_remote_plaintext_or_endpoint_normalization() {
    for valid in [
        "https://example.test/ingest/v1/observations",
        "http://127.0.0.1:8888/ingest/v1/observations",
        "http://[::1]:8888/ingest/v1/observations",
    ] {
        assert!(endpoint(valid).is_ok());
    }
    for bad in [
        "http://example.test/ingest/v1/observations",
        "https://user:password@example.test/ingest/v1/observations",
        "https://example.test/ingest/v1/observations?q=1",
        "https://example.test/ingest/v1/observations#fragment",
        "http://127.1/ingest/v1/observations",
        "https://example.test/ingest/v1/sessions",
    ] {
        assert!(endpoint(bad).is_err());
    }
}

#[test]
fn python_frozen_bytes_and_rails_receipt() {
    let config = scope(include_bytes!("fixtures/scope.json")).unwrap();
    let wire = freeze(include_bytes!("fixtures/local-observation.json"), &config).unwrap();
    assert_eq!(wire, include_bytes!("fixtures/wire.json"));
    assert!(
        receipt(
            include_bytes!("fixtures/receipt.json"),
            &wire,
            "collector-fixture"
        )
        .is_ok()
    );
    for bad in [
        br#"{"record_id":true}"#.as_slice(),
        br#"{"record_id":17,"record_id":18}"#,
        br#"{"record_id":0}"#,
    ] {
        assert!(receipt(bad, &wire, "collector-fixture").is_err());
    }
}

#[test]
fn shared_python_decimal_timestamp_goldens() {
    let config = scope(include_bytes!("fixtures/scope.json")).unwrap();
    let cases: Vec<serde_json::Value> =
        serde_json::from_slice(include_bytes!("fixtures/timestamps.json")).unwrap();
    for case in cases {
        let mut row: serde_json::Value =
            serde_json::from_slice(include_bytes!("fixtures/local-observation.json")).unwrap();
        row["observed_at"] = case["observed_at"].clone();
        let actual = freeze(&serde_json::to_vec(&row).unwrap(), &config);
        if case["timestamp"].is_null() {
            assert!(actual.is_err(), "{case}");
        } else {
            let wire: serde_json::Value = serde_json::from_slice(&actual.unwrap()).unwrap();
            assert_eq!(wire["observed_at"], case["timestamp"], "{case}");
        }
    }
}

#[test]
fn refuses_scope_and_identity_coercion() {
    let config = scope(include_bytes!("fixtures/scope.json")).unwrap();
    let original = include_str!("fixtures/local-observation.json");
    for (from, to) in [
        ("\"schema_version\": 1", "\"schema_version\": true"),
        ("\"actor_ref\": null", "\"actor_ref\": \"invented\""),
        ("\"turn_id\": \"turn-1\"", "\"turn_id\": 1"),
        ("1720000000.123456", "1e25"),
        ("1720000000.123456", "-62135596800"),
        ("/fixture/repo", "/other/repo"),
    ] {
        assert!(freeze(original.replace(from, to).as_bytes(), &config).is_err());
    }
}

fn installation() -> devdiary::Object {
    scope(include_bytes!("fixtures/installation-scope.json")).unwrap()
}
fn local_v2() -> serde_json::Value {
    serde_json::from_slice(include_bytes!("fixtures/local-observation-v2.json")).unwrap()
}
fn frozen(config: &devdiary::Object, row: &serde_json::Value) -> Option<serde_json::Value> {
    freeze(&serde_json::to_vec(row).unwrap(), config)
        .ok()
        .map(|w| serde_json::from_slice(&w).unwrap())
}

#[test]
fn installation_scope_shape_is_exact() {
    let base: serde_json::Value =
        serde_json::from_slice(include_bytes!("fixtures/installation-scope.json")).unwrap();
    assert!(scope(&serde_json::to_vec(&base).unwrap()).is_ok());
    let mut opted = base.clone();
    opted["record_orchestrated_outside_repos"] = true.into();
    opted["observation_schema_versions"] = serde_json::json!([1]);
    assert!(scope(&serde_json::to_vec(&opted).unwrap()).is_ok());
    for (key, value) in [
        ("scope_kind", serde_json::json!("repository")),
        ("observation_schema_versions", serde_json::json!([2])),
        ("observation_schema_versions", serde_json::json!([1, 3])),
        ("observation_schema_versions", serde_json::json!([2, 1])),
        ("observation_schema_versions", serde_json::json!([1, 1])),
        ("observation_schema_versions", serde_json::json!("1,2")),
        (
            "record_orchestrated_outside_repos",
            serde_json::json!("true"),
        ),
        ("repository", serde_json::json!("/fixture/repo")),
        (
            "repository_ref",
            serde_json::json!("https://github.com/acme/project"),
        ),
    ] {
        let mut bad = base.clone();
        bad[key] = value;
        assert!(scope(&serde_json::to_vec(&bad).unwrap()).is_err(), "{key}");
    }
}

#[test]
fn v2_frozen_bytes_carry_orchestrator_and_commit_fields() {
    let wire = freeze(
        include_bytes!("fixtures/local-observation-v2.json"),
        &installation(),
    )
    .unwrap();
    assert_eq!(wire, include_bytes!("fixtures/wire-v2.json"));
    assert!(
        !String::from_utf8(wire)
            .unwrap()
            .contains("PRIVATE-SENTINEL")
    );
}

#[test]
fn v2_refuses_identity_claims_and_malformed_capture() {
    let config = installation();
    let cases: Vec<(&str, serde_json::Value)> = vec![
        ("actor_ref", "invented".into()),
        ("attribution_basis", "explicit_local_binding".into()),
        ("orchestrator", "Not A Key".into()),
        ("orchestrator_agent_ref", "agent-7".into()),
        (
            "orchestrator_run_ref",
            "66666666-6666-4666-8666-66666666666G".into(),
        ),
        (
            "commits",
            serde_json::json!(["0123456789ABCDEF0123456789ABCDEF01234567"]),
        ),
        ("commits", serde_json::json!(["0123456"])),
        ("commits", serde_json::json!([])),
        (
            "commits",
            serde_json::json!(vec!["0123456789abcdef0123456789abcdef01234567"; 21]),
        ),
        ("overlap_count", 65.into()),
        ("overlap_count", (-1).into()),
        ("overlap_count", "0".into()),
        ("commit_gap", "reflog_overflow".into()),
        ("repository", "/fixture/repo".into()),
        (
            "repository_ref",
            "https://github.com/acme/project.git".into(),
        ),
        ("schema_version", 1.into()),
    ];
    for (key, value) in cases {
        let mut row = local_v2();
        row[key] = value;
        assert!(frozen(&config, &row).is_none(), "{key}");
    }
    let mut plain = local_v2();
    plain.as_object_mut().unwrap().remove("orchestrator");
    assert!(frozen(&config, &plain).is_none(), "refs need a preset key");
    for key in [
        "orchestrator_agent_ref",
        "orchestrator_run_ref",
        "orchestrator_task_ref",
    ] {
        plain.as_object_mut().unwrap().remove(key);
    }
    assert!(
        frozen(&config, &plain)
            .unwrap()
            .get("orchestrator")
            .is_none()
    );
    let mut other = local_v2();
    other["orchestrator"] = "cron".into();
    assert_eq!(frozen(&config, &other).unwrap()["orchestrator"], "cron");
    for key in ["none", "Upper", "has space", "a/b", ""] {
        let mut row = local_v2();
        row["orchestrator"] = key.into();
        assert!(frozen(&config, &row).is_none(), "{key}");
    }
    let mut gap = local_v2();
    gap.as_object_mut().unwrap().remove("commits");
    gap["commit_gap"] = "reflog_rewritten".into();
    assert_eq!(
        frozen(&config, &gap).unwrap()["commit_gap"],
        "reflog_rewritten"
    );
}

#[test]
fn v2_commit_fields_ride_only_on_a_bash_post_tool_row() {
    let config = installation();
    let failure = serde_json::json!({"event": "PostToolUseFailure"});
    assert!(frozen(&config, &merged(failure)).is_some());
    for change in [
        serde_json::json!({"event": "SessionStart"}),
        serde_json::json!({"event": "UserPromptSubmit"}),
        serde_json::json!({"event": "Stop"}),
        serde_json::json!({"event": "PreToolUse"}),
        serde_json::json!({"tool_name": "Edit"}),
        serde_json::json!({"tool_name": null}),
        serde_json::json!({"tool_use_id": null}),
        serde_json::json!({"overlap_count": null}),
    ] {
        assert!(
            frozen(&config, &merged(change.clone())).is_none(),
            "{change}"
        );
        let mut gap = merged(change.clone());
        gap.as_object_mut().unwrap().remove("commits");
        gap["commit_gap"] = "reflog_rewritten".into();
        if change.get("overlap_count").is_none() {
            assert!(frozen(&config, &gap).is_none(), "gap {change}");
        }
    }
}

fn merged(change: serde_json::Value) -> serde_json::Value {
    let mut row = local_v2();
    for (key, value) in change.as_object().unwrap() {
        row[key.as_str()] = value.clone();
    }
    row
}

#[test]
fn v2_repo_less_rows_keep_the_two_consents_apart() {
    let mut row = local_v2();
    row.as_object_mut().unwrap().remove("repository_ref");
    let mut opted_in = installation();
    opted_in.insert("record_orchestrated_outside_repos".into(), true.into());
    assert!(frozen(&opted_in, &row).is_none(), "repo-less commits");
    for key in ["commits", "overlap_count"] {
        row.as_object_mut().unwrap().remove(key);
    }
    assert!(frozen(&installation(), &row).is_none(), "no agent opt-in");
    let wire = frozen(&opted_in, &row).unwrap();
    assert!(wire.get("repository_ref").is_none());
    for key in [
        "orchestrator_agent_ref",
        "orchestrator_run_ref",
        "orchestrator_task_ref",
    ] {
        row.as_object_mut().unwrap().remove(key);
    }
    row["orchestrator"] = "unapproved".into();
    assert!(frozen(&opted_in, &row).is_none(), "unanswered offer");
    row.as_object_mut().unwrap().remove("orchestrator");
    assert!(frozen(&installation(), &row).is_some(), "owner row");
}

#[test]
fn installation_without_advertised_v2_sends_v1() {
    let mut config = installation();
    config.insert("observation_schema_versions".into(), serde_json::json!([1]));
    let mut row = local_v2();
    row["schema_version"] = 1.into();
    for key in ["commits", "overlap_count"] {
        row.as_object_mut().unwrap().remove(key);
    }
    let wire = frozen(&config, &row).unwrap();
    assert_eq!(wire["schema_version"], 1);
    assert_eq!(wire["repository_ref"], "https://github.com/acme/project");
    assert!(wire.get("orchestrator").is_none());
    assert!(wire.get("orchestrator_agent_ref").is_none());
    row.as_object_mut().unwrap().remove("repository_ref");
    assert!(frozen(&config, &row).is_none());
    row["schema_version"] = 2.into();
    assert!(frozen(&config, &row).is_none());
}

const DECLARED_RUN: &str = "urn:devdiary:run:88888888-8888-4888-8888-888888888888";

#[test]
fn v2_declared_run_ref_freezes_to_exact_bytes() {
    let wire = freeze(
        include_bytes!("fixtures/local-observation-declared-run.json"),
        &installation(),
    )
    .unwrap();
    assert_eq!(wire, include_bytes!("fixtures/wire-declared-run.json"));
}

#[test]
fn v2_refuses_a_declared_run_ref_that_is_not_the_exact_urn() {
    for bad in [
        serde_json::json!("urn:devdiary:run:88888888-8888-4888-8888-88888888888A"),
        serde_json::json!("URN:DEVDIARY:RUN:88888888-8888-4888-8888-888888888888"),
        serde_json::json!("urn:devdiary:event:88888888-8888-4888-8888-888888888888"),
        serde_json::json!("urn:devdiary:run:88888888-8888-4888-8888-888888888888\n"),
        serde_json::json!(" urn:devdiary:run:88888888-8888-4888-8888-888888888888"),
        serde_json::json!("urn:devdiary:run:"),
        serde_json::json!("urn:devdiary:run:fixed-id"),
        serde_json::json!("88888888-8888-4888-8888-888888888888"),
        serde_json::json!(""),
        serde_json::json!(1),
        serde_json::json!([DECLARED_RUN]),
    ] {
        let mut row = local_v2();
        row["declared_run_ref"] = bad.clone();
        assert!(frozen(&installation(), &row).is_none(), "{bad}");
    }
}

#[test]
fn only_v2_rows_carry_a_declared_run_ref() {
    let mut config = installation();
    config.insert("observation_schema_versions".into(), serde_json::json!([1]));
    let mut row = local_v2();
    row["schema_version"] = 1.into();
    row["declared_run_ref"] = DECLARED_RUN.into();
    assert!(
        frozen(&config, &row)
            .unwrap()
            .get("declared_run_ref")
            .is_none()
    );
}

const BRANCH: &str = "feature/login";
const HEAD_SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const CHECKOUT_KEY: &str = "89abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567";

fn at_checkout(event: &str) -> serde_json::Value {
    let mut row = local_v2();
    let fields = row.as_object_mut().unwrap();
    fields.remove("commits");
    fields.remove("overlap_count");
    row["event"] = event.into();
    row["branch"] = BRANCH.into();
    row["head_sha"] = HEAD_SHA.into();
    row["checkout_key"] = CHECKOUT_KEY.into();
    row
}

#[test]
fn v2_checkout_state_rides_only_where_a_session_or_a_turn_starts_or_ends() {
    let config = installation();
    for event in ["SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"] {
        let wire = frozen(&config, &at_checkout(event)).expect(event);
        assert_eq!(wire["branch"], BRANCH, "{event}");
        assert_eq!(wire["head_sha"], HEAD_SHA, "{event}");
        assert_eq!(wire["checkout_key"], CHECKOUT_KEY, "{event}");
    }
    for event in [
        "PreToolUse",
        "PostToolUse",
        "PermissionRequest",
        "SubagentStart",
        "SubagentStop",
    ] {
        assert!(frozen(&config, &at_checkout(event)).is_none(), "{event}");
    }
}

#[test]
fn v2_checkout_state_keeps_any_part_that_was_read() {
    let mut row = at_checkout("Stop");
    row.as_object_mut().unwrap().remove("branch");
    let wire = frozen(&installation(), &row).unwrap();
    assert_eq!(wire.get("branch"), None);
    assert_eq!(wire["head_sha"], HEAD_SHA);
}

#[test]
fn v2_refuses_malformed_checkout_state() {
    let long = "x".repeat(201);
    for (field, bad) in [
        ("branch", serde_json::json!("a..b")),
        ("branch", serde_json::json!("-leading")),
        ("branch", serde_json::json!("/leading")),
        ("branch", serde_json::json!("refs/heads/main")),
        ("branch", serde_json::json!("refs/topic")),
        ("branch", serde_json::json!("trailing/")),
        ("branch", serde_json::json!("main.lock")),
        ("branch", serde_json::json!("has space")),
        ("branch", serde_json::json!("caf\u{e9}")),
        ("branch", serde_json::json!("fix#12")),
        ("branch", serde_json::json!(long)),
        ("branch", serde_json::json!("")),
        ("branch", serde_json::json!(1)),
        ("head_sha", serde_json::json!(&HEAD_SHA[1..])),
        ("head_sha", serde_json::json!(HEAD_SHA.to_uppercase())),
        ("head_sha", serde_json::json!([HEAD_SHA])),
        ("checkout_key", serde_json::json!(&CHECKOUT_KEY[1..])),
        (
            "checkout_key",
            serde_json::json!(CHECKOUT_KEY.to_uppercase()),
        ),
        ("checkout_key", serde_json::json!(HEAD_SHA)),
    ] {
        let mut row = at_checkout("Stop");
        row[field] = bad.clone();
        assert!(frozen(&installation(), &row).is_none(), "{field} {bad}");
    }
}

#[test]
fn v2_checkout_state_needs_a_repository() {
    let mut row = at_checkout("Stop");
    let fields = row.as_object_mut().unwrap();
    for field in [
        "repository_ref",
        "orchestrator",
        "orchestrator_agent_ref",
        "orchestrator_run_ref",
        "orchestrator_task_ref",
    ] {
        fields.remove(field);
    }
    assert!(frozen(&installation(), &row).is_none());
    for field in ["branch", "head_sha", "checkout_key"] {
        row.as_object_mut().unwrap().remove(field);
    }
    assert!(frozen(&installation(), &row).is_some());
}

#[test]
fn only_v2_rows_carry_checkout_state() {
    let mut config = installation();
    config.insert("observation_schema_versions".into(), serde_json::json!([1]));
    let mut row = at_checkout("Stop");
    row["schema_version"] = 1.into();
    let wire = frozen(&config, &row).unwrap();
    for field in ["branch", "head_sha", "checkout_key"] {
        assert_eq!(wire.get(field), None, "{field}");
    }
}

fn at_prompt(change: serde_json::Value) -> serde_json::Value {
    let mut row = local_v2();
    let fields = row.as_object_mut().unwrap();
    fields.remove("commits");
    fields.remove("overlap_count");
    row["event"] = "UserPromptSubmit".into();
    for (key, value) in change.as_object().unwrap() {
        row[key.as_str()] = value.clone();
    }
    row
}

#[test]
fn v2_prompt_facts_freeze_as_a_string_and_a_number() {
    let row = at_prompt(serde_json::json!({"prompt_origin": "harness", "prompt_repeat": 2}));
    let wire = frozen(&installation(), &row).unwrap();
    assert_eq!(wire["prompt_origin"], "harness");
    assert_eq!(wire["prompt_repeat"], 2);
    assert_eq!(wire.get("prompt"), None);
    let last = at_prompt(serde_json::json!({"prompt_repeat": 64}));
    assert_eq!(frozen(&installation(), &last).unwrap()["prompt_repeat"], 64);
}

#[test]
fn v2_refuses_prompt_facts_that_are_not_the_collector_s() {
    for change in [
        serde_json::json!({"prompt_origin": "person"}),
        serde_json::json!({"prompt_origin": "Harness"}),
        serde_json::json!({"prompt_origin": true}),
        serde_json::json!({"prompt_repeat": 1}),
        serde_json::json!({"prompt_repeat": 0}),
        serde_json::json!({"prompt_repeat": 65}),
        serde_json::json!({"prompt_repeat": -2}),
        serde_json::json!({"prompt_repeat": 2.5}),
        serde_json::json!({"prompt_repeat": "2"}),
    ] {
        assert!(
            frozen(&installation(), &at_prompt(change.clone())).is_none(),
            "{change}"
        );
    }
}

#[test]
fn v2_prompt_facts_ride_only_on_a_prompt() {
    for event in ["SessionStart", "Stop", "PreToolUse", "SubagentStop"] {
        for change in [
            serde_json::json!({"event": event, "prompt_origin": "harness"}),
            serde_json::json!({"event": event, "prompt_repeat": 2}),
        ] {
            assert!(
                frozen(&installation(), &at_prompt(change.clone())).is_none(),
                "{change}"
            );
        }
    }
}

#[test]
fn only_v2_rows_carry_prompt_facts() {
    let mut config = installation();
    config.insert("observation_schema_versions".into(), serde_json::json!([1]));
    let mut row = at_prompt(serde_json::json!({"prompt_origin": "harness", "prompt_repeat": 2}));
    row["schema_version"] = 1.into();
    let wire = frozen(&config, &row).unwrap();
    assert_eq!(wire.get("prompt_origin"), None);
    assert_eq!(wire.get("prompt_repeat"), None);
}

fn on_event(event: &str, change: serde_json::Value) -> serde_json::Value {
    let mut row = local_v2();
    let fields = row.as_object_mut().unwrap();
    fields.remove("commits");
    fields.remove("overlap_count");
    row["event"] = event.into();
    for (key, value) in change.as_object().unwrap() {
        row[key.as_str()] = value.clone();
    }
    row
}

#[test]
fn v2_session_mode_rides_on_any_row_with_its_own_types() {
    let mode = serde_json::json!({
        "permission_mode": "acceptEdits",
        "effort": "xhigh",
        "session_attended": false,
        "entrypoint": "sdk-cli",
    });
    for event in ["SessionStart", "UserPromptSubmit", "PreToolUse", "Stop"] {
        let wire = frozen(&installation(), &on_event(event, mode.clone())).expect(event);
        assert_eq!(wire["permission_mode"], "acceptEdits", "{event}");
        assert_eq!(wire["effort"], "xhigh", "{event}");
        assert_eq!(wire["session_attended"], false, "{event}");
        assert_eq!(wire["entrypoint"], "sdk-cli", "{event}");
    }
}

fn outside(event: &str, change: serde_json::Value) -> serde_json::Value {
    // An owner's session outside a repository: no repository and no orchestrator.
    let mut row = on_event(event, change);
    let fields = row.as_object_mut().unwrap();
    fields.retain(|key, _| key != "repository_ref" && !key.starts_with("orchestrator"));
    row
}

#[test]
fn v2_a_row_outside_a_repository_carries_no_fact_of_the_session_or_the_prompt() {
    let config = installation();
    assert!(frozen(&config, &outside("Stop", serde_json::json!({}))).is_some());
    for (event, change) in [
        ("Stop", serde_json::json!({"permission_mode": "auto"})),
        ("Stop", serde_json::json!({"effort": "low"})),
        ("Stop", serde_json::json!({"session_attended": true})),
        ("Stop", serde_json::json!({"entrypoint": "cli"})),
        ("PostToolUse", serde_json::json!({"duration_ms": 5})),
        (
            "PostToolUseFailure",
            serde_json::json!({"interrupted": true}),
        ),
        (
            "UserPromptSubmit",
            serde_json::json!({"prompt_origin": "harness"}),
        ),
        ("UserPromptSubmit", serde_json::json!({"prompt_repeat": 2})),
    ] {
        assert!(
            frozen(&config, &outside(event, change.clone())).is_none(),
            "{event} {change}"
        );
    }
}

#[test]
fn v2_refuses_session_mode_of_the_wrong_type() {
    for change in [
        serde_json::json!({"session_attended": "true"}),
        serde_json::json!({"session_attended": 1}),
        serde_json::json!({"permission_mode": "has space"}),
        serde_json::json!({"permission_mode": ""}),
        serde_json::json!({"effort": {"level": "low"}}),
        serde_json::json!({"entrypoint": true}),
    ] {
        assert!(
            frozen(&installation(), &on_event("Stop", change.clone())).is_none(),
            "{change}"
        );
    }
}

#[test]
fn v2_tool_timing_rides_only_on_the_row_that_closes_a_call() {
    let config = installation();
    let closed = on_event("PostToolUse", serde_json::json!({"duration_ms": 1587}));
    assert_eq!(frozen(&config, &closed).unwrap()["duration_ms"], 1587);
    let failed = on_event(
        "PostToolUseFailure",
        serde_json::json!({"duration_ms": 0, "interrupted": true}),
    );
    let wire = frozen(&config, &failed).unwrap();
    assert_eq!(wire["duration_ms"], 0);
    assert_eq!(wire["interrupted"], true);
    for (event, change) in [
        ("PreToolUse", serde_json::json!({"duration_ms": 5})),
        ("Stop", serde_json::json!({"duration_ms": 5})),
        ("PostToolUse", serde_json::json!({"interrupted": false})),
        ("Stop", serde_json::json!({"interrupted": true})),
        (
            "PostToolUse",
            serde_json::json!({"duration_ms": 86_400_001}),
        ),
        ("PostToolUse", serde_json::json!({"duration_ms": -1})),
        ("PostToolUse", serde_json::json!({"duration_ms": 1.5})),
        ("PostToolUse", serde_json::json!({"duration_ms": "5"})),
        (
            "PostToolUseFailure",
            serde_json::json!({"interrupted": "true"}),
        ),
    ] {
        assert!(
            frozen(&config, &on_event(event, change.clone())).is_none(),
            "{event} {change}"
        );
    }
}

#[test]
fn only_v2_rows_carry_session_mode_and_tool_timing() {
    let mut config = installation();
    config.insert("observation_schema_versions".into(), serde_json::json!([1]));
    let mut row = on_event(
        "PostToolUseFailure",
        serde_json::json!({
            "permission_mode": "default", "effort": "low", "session_attended": true,
            "entrypoint": "cli", "duration_ms": 5, "interrupted": false,
        }),
    );
    row["schema_version"] = 1.into();
    let wire = frozen(&config, &row).unwrap();
    for field in [
        "permission_mode",
        "effort",
        "session_attended",
        "entrypoint",
        "duration_ms",
        "interrupted",
    ] {
        assert_eq!(wire.get(field), None, "{field}");
    }
}

fn pushing(event: &str, pushes: serde_json::Value) -> serde_json::Value {
    let mut row = local_v2();
    row["event"] = event.into();
    row["pushes"] = pushes;
    row
}

#[test]
fn v2_pushes_freeze_as_branch_and_commit_pairs() {
    let config = installation();
    let one = serde_json::json!({"branch": BRANCH, "sha": HEAD_SHA});
    let other = serde_json::json!({"branch": "main", "sha": HEAD_SHA});
    for event in ["PostToolUse", "PostToolUseFailure"] {
        let row = pushing(event, serde_json::json!([one, other]));
        let wire = frozen(&config, &row).expect(event);
        assert_eq!(wire["pushes"], serde_json::json!([one, other]), "{event}");
        assert!(wire.get("commits").is_some());
    }
    let mut alone = pushing("PostToolUse", serde_json::json!([one]));
    let fields = alone.as_object_mut().unwrap();
    fields.remove("commits");
    fields.remove("overlap_count");
    assert_eq!(frozen(&config, &alone).unwrap()["pushes"][0], one);
    let eight: Vec<_> = (0..8)
        .map(|i| serde_json::json!({"branch": format!("b{i}"), "sha": HEAD_SHA}))
        .collect();
    assert!(frozen(&config, &pushing("PostToolUse", eight.into())).is_some());
}

#[test]
fn v2_refuses_malformed_pushes() {
    let config = installation();
    let one = serde_json::json!({"branch": BRANCH, "sha": HEAD_SHA});
    let nine: Vec<_> = (0..9)
        .map(|i| serde_json::json!({"branch": format!("b{i}"), "sha": HEAD_SHA}))
        .collect();
    for pushes in [
        serde_json::json!([]),
        serde_json::json!(nine),
        serde_json::json!([one, one]),
        serde_json::json!(one),
        serde_json::json!([HEAD_SHA]),
        serde_json::json!([{"branch": BRANCH}]),
        serde_json::json!([{"sha": HEAD_SHA}]),
        serde_json::json!([{"branch": BRANCH, "sha": HEAD_SHA, "remote": "origin"}]),
        serde_json::json!([{"branch": "a b", "sha": HEAD_SHA}]),
        serde_json::json!([{"branch": "a..b", "sha": HEAD_SHA}]),
        serde_json::json!([{"branch": "refs/heads/main", "sha": HEAD_SHA}]),
        serde_json::json!([{"branch": BRANCH, "sha": "abc"}]),
        serde_json::json!([{"branch": BRANCH, "sha": HEAD_SHA.to_uppercase()}]),
        serde_json::json!([{"branch": 7, "sha": HEAD_SHA}]),
    ] {
        let row = pushing("PostToolUse", pushes.clone());
        assert!(frozen(&config, &row).is_none(), "{pushes}");
    }
}

#[test]
fn v2_pushes_ride_only_on_the_row_that_closes_a_bash_call_in_a_repository() {
    let config = installation();
    let pushes = serde_json::json!([{"branch": BRANCH, "sha": HEAD_SHA}]);
    for event in ["PreToolUse", "Stop", "UserPromptSubmit", "SessionEnd"] {
        let mut row = pushing(event, pushes.clone());
        let fields = row.as_object_mut().unwrap();
        fields.remove("commits");
        fields.remove("overlap_count");
        assert!(frozen(&config, &row).is_none(), "{event}");
    }
    for (field, value) in [
        ("tool_name", serde_json::json!("Edit")),
        ("tool_use_id", serde_json::Value::Null),
        ("repository_ref", serde_json::Value::Null),
    ] {
        let mut row = pushing("PostToolUse", pushes.clone());
        let fields = row.as_object_mut().unwrap();
        fields.remove("commits");
        fields.remove("overlap_count");
        row[field] = value;
        assert!(frozen(&config, &row).is_none(), "{field}");
    }
}

const PULL: &str = "https://github.com/acme/project/pull/12";

fn acting(event: &str, change: serde_json::Value) -> serde_json::Value {
    let mut row = on_event(event, change);
    row["tool_name"] = "Bash".into();
    row
}

#[test]
fn v2_a_command_names_its_kinds_and_the_records_it_made() {
    let config = installation();
    let comment = format!("{PULL}#issuecomment-99");
    for (event, change) in [
        (
            "PostToolUse",
            serde_json::json!({"command_kinds": ["git_push"]}),
        ),
        (
            "PostToolUseFailure",
            serde_json::json!({"command_kinds": ["gh_pr_create"]}),
        ),
        (
            "PostToolUse",
            serde_json::json!({
                "command_kinds": [
                    "git_push", "gh_pr_create", "gh_pr_merge", "gh_pr_comment", "gh_pr_review",
                    "gh_issue_create", "gh_issue_comment", "gh_issue_close",
                ],
            }),
        ),
        (
            "PostToolUse",
            serde_json::json!({
                "command_kinds": ["git_push", "gh_pr_comment"], "outcome_urls": [PULL, comment],
            }),
        ),
    ] {
        let wire = frozen(&config, &acting(event, change.clone())).unwrap();
        for (field, value) in change.as_object().unwrap() {
            assert_eq!(&wire[field], value, "{event} {field}");
        }
    }
}

#[test]
fn v2_a_row_outside_a_repository_carries_no_fact_of_a_later_event_or_command() {
    let config = installation();
    for event in ["StopFailure", "Notification", "UserPromptExpansion"] {
        let row = outside(event, serde_json::json!({}));
        assert!(frozen(&config, &row).is_some(), "{event}");
    }
    for (event, change) in [
        (
            "StopFailure",
            serde_json::json!({"stop_error": "rate_limit"}),
        ),
        (
            "PostModelSwitch",
            serde_json::json!({"from_model": "claude-sonnet-5-5"}),
        ),
        (
            "PostModelSwitch",
            serde_json::json!({"switch_source": "user"}),
        ),
        (
            "Notification",
            serde_json::json!({"notification_type": "idle_prompt"}),
        ),
        (
            "UserPromptExpansion",
            serde_json::json!({"expansion_type": "slash_command"}),
        ),
        (
            "UserPromptExpansion",
            serde_json::json!({"command_name": "review"}),
        ),
        (
            "UserPromptExpansion",
            serde_json::json!({"command_source": "plugin"}),
        ),
        (
            "PostToolUse",
            serde_json::json!({"command_kinds": ["git_push"]}),
        ),
        (
            "PostToolUse",
            serde_json::json!({"command_kinds": ["gh_pr_create"], "outcome_urls": [PULL]}),
        ),
    ] {
        assert!(
            frozen(&config, &outside(event, change.clone())).is_none(),
            "{event} {change}"
        );
    }
    let mut counted = counting(
        "Stop",
        serde_json::json!({"token_usage": usage(), "model_request_count": 3}),
    );
    let fields = counted.as_object_mut().unwrap();
    fields.retain(|key, _| key != "repository_ref" && !key.starts_with("orchestrator"));
    assert!(frozen(&codex(), &counted).is_none(), "tokens");
}

#[test]
fn v2_refuses_a_kind_or_a_url_that_does_not_fit_its_rule_or_its_row() {
    let config = installation();
    let created = serde_json::json!(["gh_pr_create"]);
    let many: Vec<_> = (1..=9)
        .map(|n| format!("https://github.com/acme/project/pull/{n}"))
        .collect();
    for (event, tool, change) in [
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({"command_kinds": []}),
        ),
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({"command_kinds": "git_push"}),
        ),
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({"command_kinds": ["gh_pr_view"]}),
        ),
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({"command_kinds": [1]}),
        ),
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({"command_kinds": ["git_push", "git_push"]}),
        ),
        (
            "PreToolUse",
            "Bash",
            serde_json::json!({"command_kinds": created}),
        ),
        (
            "Stop",
            "Bash",
            serde_json::json!({"command_kinds": created}),
        ),
        (
            "PostToolUse",
            "Edit",
            serde_json::json!({"command_kinds": created}),
        ),
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({"outcome_urls": [PULL]}),
        ),
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({"command_kinds": ["git_push"], "outcome_urls": [PULL]}),
        ),
        (
            "PostToolUseFailure",
            "Bash",
            serde_json::json!({"command_kinds": created, "outcome_urls": [PULL]}),
        ),
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({"command_kinds": created, "outcome_urls": []}),
        ),
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({"command_kinds": created, "outcome_urls": [PULL, PULL]}),
        ),
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({"command_kinds": created, "outcome_urls": many}),
        ),
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({"command_kinds": created, "outcome_urls": PULL}),
        ),
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({
                "command_kinds": created,
                "outcome_urls": ["https://github.com/acme/project/pull/12/files"],
            }),
        ),
        (
            "PostToolUse",
            "Bash",
            serde_json::json!({
                "command_kinds": created,
                "outcome_urls": ["https://example.com/acme/project/pull/12"],
            }),
        ),
    ] {
        let mut row = acting(event, change.clone());
        row["tool_name"] = tool.into();
        assert!(frozen(&config, &row).is_none(), "{event} {tool} {change}");
    }
}

#[test]
fn only_v2_rows_carry_a_kind_or_a_url() {
    let mut config = installation();
    config.insert("observation_schema_versions".into(), serde_json::json!([1]));
    let mut row = acting(
        "PostToolUse",
        serde_json::json!({"command_kinds": ["gh_pr_create"], "outcome_urls": [PULL]}),
    );
    row["schema_version"] = 1.into();
    let wire = frozen(&config, &row).unwrap();
    assert_eq!(wire.get("command_kinds"), None);
    assert_eq!(wire.get("outcome_urls"), None);
}

fn counting(event: &str, change: serde_json::Value) -> serde_json::Value {
    let mut row = on_event(event, change);
    let fields = row.as_object_mut().unwrap();
    fields.remove("tool_name");
    fields.remove("tool_use_id");
    row["runtime"] = "codex".into();
    row["turn_id"] = "turn-1".into();
    row
}
fn codex() -> devdiary::Object {
    let mut config = installation();
    config.insert("runtime".into(), "codex".into());
    config
}
fn usage() -> serde_json::Value {
    serde_json::json!({
        "input": 78803, "cached_input": 41856, "cache_write_input": 0,
        "output": 310, "reasoning_output": 64, "total": 79113,
    })
}

#[test]
fn v2_the_end_of_a_codex_turn_names_its_tokens_and_its_requests() {
    let config = codex();
    for event in ["Stop", "SubagentStop"] {
        let row = counting(
            event,
            serde_json::json!({"token_usage": usage(), "model_request_count": 3}),
        );
        let wire = frozen(&config, &row).unwrap();
        assert_eq!(wire["token_usage"], usage(), "{event}");
        assert_eq!(wire["model_request_count"], 3, "{event}");
    }
    let mut most = usage();
    most["total"] = 1_000_000_000_000u64.into();
    let row = counting(
        "Stop",
        serde_json::json!({"token_usage": most, "model_request_count": 100_000}),
    );
    assert!(frozen(&config, &row).is_some());
}

#[test]
fn v2_refuses_tokens_that_do_not_fit_their_rule_or_their_row() {
    let config = codex();
    let with = |key: &str, value: serde_json::Value| {
        let mut changed = usage();
        changed[key] = value;
        changed
    };
    let mut short = usage();
    short.as_object_mut().unwrap().remove("reasoning_output");
    for (event, usage, requests) in [
        ("Stop", usage(), serde_json::json!(0)),
        ("Stop", usage(), serde_json::json!(100_001)),
        ("Stop", usage(), serde_json::json!(1.5)),
        ("Stop", usage(), serde_json::json!("3")),
        ("Stop", usage(), serde_json::Value::Null),
        ("Stop", serde_json::Value::Null, serde_json::json!(3)),
        (
            "Stop",
            serde_json::json!([1, 2, 3, 4, 5, 6]),
            serde_json::json!(3),
        ),
        ("Stop", short, serde_json::json!(3)),
        ("Stop", with("input_tokens", 5.into()), serde_json::json!(3)),
        ("Stop", with("input", (-1).into()), serde_json::json!(3)),
        (
            "Stop",
            with("input", serde_json::json!(1.5)),
            serde_json::json!(3),
        ),
        (
            "Stop",
            with("input", serde_json::json!(true)),
            serde_json::json!(3),
        ),
        (
            "Stop",
            with("total", 1_000_000_000_001u64.into()),
            serde_json::json!(3),
        ),
        ("UserPromptSubmit", usage(), serde_json::json!(3)),
        ("SessionEnd", usage(), serde_json::json!(3)),
    ] {
        let mut row = counting(event, serde_json::json!({}));
        row["token_usage"] = usage.clone();
        row["model_request_count"] = requests.clone();
        assert!(
            frozen(&config, &row).is_none(),
            "{event} {usage} {requests}"
        );
    }
    let mut claude = counting(
        "Stop",
        serde_json::json!({"token_usage": usage(), "model_request_count": 3}),
    );
    claude["runtime"] = "claude-code".into();
    assert!(frozen(&installation(), &claude).is_none(), "claude-code");
}

#[test]
fn only_v2_rows_carry_tokens() {
    let mut config = codex();
    config.insert("observation_schema_versions".into(), serde_json::json!([1]));
    let mut row = counting(
        "Stop",
        serde_json::json!({"token_usage": usage(), "model_request_count": 3}),
    );
    row["schema_version"] = 1.into();
    let wire = frozen(&config, &row).unwrap();
    assert_eq!(wire.get("token_usage"), None);
    assert_eq!(wire.get("model_request_count"), None);
}

#[test]
fn only_v2_rows_carry_pushes() {
    let mut config = installation();
    config.insert("observation_schema_versions".into(), serde_json::json!([1]));
    let mut row = pushing(
        "PostToolUse",
        serde_json::json!([{"branch": BRANCH, "sha": HEAD_SHA}]),
    );
    row["schema_version"] = 1.into();
    assert_eq!(frozen(&config, &row).unwrap().get("pushes"), None);
}

#[test]
fn v2_a_failed_turn_names_its_error_and_a_switch_names_its_models() {
    let config = installation();
    let failed = on_event(
        "StopFailure",
        serde_json::json!({"stop_error": "rate_limit"}),
    );
    let wire = frozen(&config, &failed).unwrap();
    assert_eq!(
        (&wire["event"], &wire["stop_error"]),
        (&"StopFailure".into(), &"rate_limit".into())
    );
    let switched = on_event(
        "PostModelSwitch",
        serde_json::json!({
            "model": "claude-opus-5-5", "from_model": "claude-sonnet-5-5",
            "switch_source": "user",
        }),
    );
    let wire = frozen(&config, &switched).unwrap();
    assert_eq!(wire["model"], "claude-opus-5-5");
    assert_eq!(wire["from_model"], "claude-sonnet-5-5");
    assert_eq!(wire["switch_source"], "user");
    let denied = on_event("PermissionDenied", serde_json::json!({}));
    assert_eq!(frozen(&config, &denied).unwrap()["tool_use_id"], "toolu_01");
    for event in ["StopFailure", "PermissionDenied", "PostModelSwitch"] {
        assert!(
            frozen(&config, &on_event(event, serde_json::json!({}))).is_some(),
            "{event}"
        );
    }
}

#[test]
fn v2_refuses_an_error_or_a_switch_on_another_event() {
    let config = installation();
    for (event, change) in [
        ("Stop", serde_json::json!({"stop_error": "rate_limit"})),
        (
            "PostModelSwitch",
            serde_json::json!({"stop_error": "rate_limit"}),
        ),
        (
            "StopFailure",
            serde_json::json!({"from_model": "claude-opus-5-5"}),
        ),
        ("SessionStart", serde_json::json!({"switch_source": "user"})),
        (
            "StopFailure",
            serde_json::json!({"stop_error": "rate limit"}),
        ),
        ("StopFailure", serde_json::json!({"stop_error": 429})),
        (
            "PostModelSwitch",
            serde_json::json!({"from_model": "claude-fable-5-2[1m]"}),
        ),
    ] {
        assert!(
            frozen(&config, &on_event(event, change.clone())).is_none(),
            "{event} {change}"
        );
    }
}

#[test]
fn v2_a_notification_names_its_kind_and_an_expansion_its_command() {
    let config = installation();
    let notified = on_event(
        "Notification",
        serde_json::json!({"notification_type": "idle_prompt"}),
    );
    assert_eq!(
        frozen(&config, &notified).unwrap()["notification_type"],
        "idle_prompt"
    );
    let expanded = on_event(
        "UserPromptExpansion",
        serde_json::json!({
            "expansion_type": "slash_command", "command_name": "review",
            "command_source": "plugin",
        }),
    );
    let wire = frozen(&config, &expanded).unwrap();
    assert_eq!(wire["expansion_type"], "slash_command");
    assert_eq!(wire["command_name"], "review");
    assert_eq!(wire["command_source"], "plugin");
    for event in ["Notification", "UserPromptExpansion"] {
        assert!(
            frozen(&config, &on_event(event, serde_json::json!({}))).is_some(),
            "{event}"
        );
    }
}

#[test]
fn v2_refuses_a_notification_kind_or_a_command_on_another_event() {
    let config = installation();
    for (event, change) in [
        (
            "Stop",
            serde_json::json!({"notification_type": "idle_prompt"}),
        ),
        (
            "UserPromptExpansion",
            serde_json::json!({"notification_type": "idle_prompt"}),
        ),
        (
            "UserPromptSubmit",
            serde_json::json!({"command_name": "review"}),
        ),
        (
            "Notification",
            serde_json::json!({"expansion_type": "slash_command"}),
        ),
        (
            "Notification",
            serde_json::json!({"command_source": "plugin"}),
        ),
        (
            "Notification",
            serde_json::json!({"notification_type": "needs input"}),
        ),
        (
            "UserPromptExpansion",
            serde_json::json!({"command_name": "review now"}),
        ),
        (
            "UserPromptExpansion",
            serde_json::json!({"command_name": ["review"]}),
        ),
    ] {
        assert!(
            frozen(&config, &on_event(event, change.clone())).is_none(),
            "{event} {change}"
        );
    }
}

#[test]
fn v2_checkout_state_rides_on_a_failed_turn() {
    let wire = frozen(&installation(), &at_checkout("StopFailure")).unwrap();
    assert_eq!(wire["branch"], BRANCH);
}

#[test]
fn only_v2_rows_carry_an_error_or_a_switch() {
    let mut config = installation();
    config.insert("observation_schema_versions".into(), serde_json::json!([1]));
    for (event, change) in [
        (
            "StopFailure",
            serde_json::json!({"stop_error": "rate_limit"}),
        ),
        (
            "PostModelSwitch",
            serde_json::json!({"from_model": "a", "switch_source": "user"}),
        ),
    ] {
        let mut row = on_event(event, change);
        row["schema_version"] = 1.into();
        let wire = frozen(&config, &row).unwrap();
        for field in ["stop_error", "from_model", "switch_source"] {
            assert_eq!(wire.get(field), None, "{field}");
        }
    }
}

fn touching(event: &str, tool: &str, paths: serde_json::Value) -> serde_json::Value {
    let mut row = on_event(event, serde_json::json!({"paths": paths}));
    row["tool_name"] = tool.into();
    row
}

#[test]
fn v2_paths_ride_on_the_row_that_closes_a_file_tool_s_call() {
    let config = installation();
    let paths = serde_json::json!([
        "src/app.rs",
        "docs/a file (1).md",
        ".github/workflows/ci.yml"
    ]);
    for tool in [
        "Edit",
        "MultiEdit",
        "Write",
        "Read",
        "NotebookEdit",
        "apply_patch",
    ] {
        for event in ["PostToolUse", "PostToolUseFailure"] {
            let wire = frozen(&config, &touching(event, tool, paths.clone())).expect(tool);
            assert_eq!(wire["paths"], paths, "{tool} {event}");
        }
    }
    let eight: Vec<_> = (0..8).map(|i| format!("f{i}")).collect();
    assert!(frozen(&config, &touching("PostToolUse", "Edit", eight.into())).is_some());
    let long = serde_json::json!(["a".repeat(1024)]);
    assert!(frozen(&config, &touching("PostToolUse", "Edit", long)).is_some());
    for (event, tool) in [
        ("PreToolUse", "Edit"),
        ("PostToolUse", "Bash"),
        ("Stop", "Edit"),
    ] {
        assert!(
            frozen(&config, &touching(event, tool, paths.clone())).is_none(),
            "{event} {tool}"
        );
    }
    let mut outside = touching("PostToolUse", "Edit", paths);
    outside["repository_ref"] = serde_json::Value::Null;
    assert!(frozen(&config, &outside).is_none());
}

#[test]
fn v2_refuses_malformed_paths() {
    let config = installation();
    let nine: Vec<_> = (0..9).map(|i| format!("f{i}")).collect();
    for paths in [
        serde_json::json!([]),
        serde_json::json!(nine),
        serde_json::json!("src/app.rs"),
        serde_json::json!(["src/app.rs", "src/app.rs"]),
        serde_json::json!([7]),
        serde_json::json!([""]),
        serde_json::json!(["/etc/hosts"]),
        serde_json::json!(["~/notes.md"]),
        serde_json::json!(["src//app.rs"]),
        serde_json::json!(["src/"]),
        serde_json::json!(["./src/app.rs"]),
        serde_json::json!(["src/../../etc/hosts"]),
        serde_json::json!(["src\\app.rs"]),
        serde_json::json!(["src/a\nb.rs"]),
        serde_json::json!(["src/na\u{ef}ve.rs"]),
        serde_json::json!(["a".repeat(1025)]),
    ] {
        let row = touching("PostToolUse", "Edit", paths.clone());
        assert!(frozen(&config, &row).is_none(), "{paths}");
    }
}

#[test]
fn only_v2_rows_carry_paths() {
    let mut config = installation();
    config.insert("observation_schema_versions".into(), serde_json::json!([1]));
    let mut row = touching("PostToolUse", "Edit", serde_json::json!(["src/app.rs"]));
    row["schema_version"] = 1.into();
    assert_eq!(frozen(&config, &row).unwrap().get("paths"), None);
}
