"""Native Codex adapter fixtures. These do not qualify stock Codex."""

import json
import os
import subprocess
import unittest

import install_test
import isolation

USAGE = {
    "input_tokens": 26182,
    "cached_input_tokens": 13952,
    "cache_write_input_tokens": 0,
    "output_tokens": 38,
    "reasoning_output_tokens": 0,
    "total_tokens": 26220,
}


def summed(requests):
    """The wire's sum of that many requests with `USAGE`."""
    return {name.removesuffix("_tokens"): n * requests for name, n in USAGE.items()}


class CodexHookTest(unittest.TestCase):
    def setUp(self):
        self.fixture = install_test.InstallTest()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.setUp()
        self.fixture.runtime = "codex"
        self.fixture.data = self.fixture.codex_data
        self.fixture.settings = self.fixture.home / ".codex/hooks.json"
        # Setup asks to create hooks.json, then to append the entries.
        self.fixture.install("--vendor", "codex", answers=(b"y\n", b"y\n"))
        self.repo = self.fixture.root / "demo"
        subprocess.run(["git", "init", "-q", str(self.repo)], check=True)
        subprocess.run(
            [
                "git",
                "-C",
                str(self.repo),
                "remote",
                "add",
                "origin",
                "https://github.com/acme/demo",
            ],
            check=True,
        )

    def fire(self, event, **metadata):
        record = self.fixture.record()
        result = subprocess.run(
            [record["executable"], "hook", "codex", record["plan"]],
            input=json.dumps(
                {
                    "hook_event_name": event,
                    "session_id": "session-1",
                    "cwd": str(self.repo),
                    **metadata,
                }
            ).encode(),
            capture_output=True,
            env=self.fixture.env(),
            timeout=5,
            check=True,
        )
        self.assertEqual(result.stdout + result.stderr, b"")

    def sync(self):
        self.fixture.run_collector("sync", self.fixture.data / "connection")
        return self.fixture.received

    def test_hook_delivers_codex_correlation_without_private_content(self):
        self.fire(
            "UserPromptSubmit",
            turn_id="turn-1",
            prompt_id="not-codex",
            prompt="PRIVATE_CODEX_SENTINEL",
            transcript_path="PRIVATE_CODEX_SENTINEL",
        )
        rows = self.sync()
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["runtime"], "codex")
        self.assertEqual(rows[0]["turn_id"], "turn-1")
        self.assertNotIn("prompt_id", rows[0])
        self.assertNotIn("PRIVATE_CODEX_SENTINEL", json.dumps(rows))

    def test_permission_wait_retains_tool_and_turn_correlation(self):
        self.fire(
            "PermissionRequest",
            turn_id="turn-1",
            tool_use_id="call-1",
            tool_name="Bash",
            tool_input={"command": "PRIVATE_CODEX_SENTINEL"},
        )
        rows = self.sync()
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["tool_name"], "Bash")
        self.assertEqual(rows[0]["tool_use_id"], "call-1")
        self.assertEqual(rows[0]["turn_id"], "turn-1")
        self.assertNotIn("tool_input", rows[0])

    def test_resumed_children_deduplicate_per_turn_and_retry_keeps_bytes(self):
        for turn in ("one", "one", "two"):
            self.fire("SubagentStop", agent_id="child", turn_id=turn)
        self.fire("Interrupt", turn_id="two")
        self.fire("PostToolUseFailure", tool_use_id="not-a-codex-event")
        self.fixture.observation_status = 503
        self.sync()
        first = self.fixture.received[0]
        self.fixture.observation_status = 201
        self.sync()
        self.assertEqual(self.fixture.received[-1], first)
        self.assertEqual(self.fixture.received_raw[0], self.fixture.received_raw[-1])
        delivered = self.fixture.received[1:]
        self.assertEqual(len(delivered), 3)
        self.assertCountEqual(
            [(r["event"], r["turn_id"]) for r in delivered],
            [("SubagentStop", "one"), ("SubagentStop", "two"), ("Interrupt", "two")],
        )
        self.assertNotIn("SessionEnd", [r["event"] for r in delivered])

    def test_interruption_does_not_link_a_later_commit_to_the_cancelled_call(self):
        self.fire(
            "PreToolUse", turn_id="turn-1", tool_use_id="call-1", tool_name="Bash"
        )
        self.fire("Interrupt", turn_id="turn-1")
        subprocess.run(
            [
                "git",
                "-C",
                str(self.repo),
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
                "commit",
                "--allow-empty",
                "-qm",
                "after interruption",
            ],
            check=True,
        )
        self.fire(
            "PostToolUse", turn_id="turn-1", tool_use_id="call-1", tool_name="Bash"
        )
        rows = self.sync()
        self.assertEqual(len(rows), 3)
        self.assertNotIn("commits", rows[-1])

    def used(self, turn="turn-1", status="completed", usage=USAGE, **metadata):
        self.fire(
            "PostModelRequest",
            turn_id=turn,
            kind="sampling",
            request_id="request-1",
            attempt_number=1,
            thread_id="session-1",
            model="gpt-6.2-sol",
            status=status,
            error=None,
            token_usage=usage,
            response_id="PRIVATE_CODEX_SENTINEL",
            **metadata,
        )

    def drops(self):
        doctor = self.fixture.run_collector("doctor", "--json", "--vendor", "codex")
        return json.loads(doctor.stdout)["drops"]

    def accept_tokens(self):
        self.fixture.accepted = {"accepts_token_usage": True}
        self.sync()

    def tokens(self):
        return [
            (r["event"], r.get("token_usage"), r.get("model_request_count"))
            for r in self.sync()
        ]

    def test_a_turn_s_end_carries_the_sum_of_its_model_requests(self):
        self.accept_tokens()
        for _ in range(3):
            self.used()
        self.used(usage=None, status="cancelled")
        self.fire("Stop", turn_id="turn-1")
        self.assertEqual(self.tokens(), [("Stop", summed(3), 3)])
        self.assertEqual(self.drops(), {})

    def test_a_model_request_is_no_row(self):
        self.accept_tokens()
        self.used()
        self.assertEqual(self.sync(), [])
        self.assertEqual(self.drops(), {})

    def test_a_model_request_outside_the_recording_scope_is_no_drop(self):
        elsewhere = str(self.fixture.root)
        self.used(cwd=elsewhere)
        self.assertEqual(self.drops(), {})
        self.fire("Stop", turn_id="turn-1", cwd=elsewhere)
        self.assertEqual(self.drops(), {"outside_scope": 1})
        self.assertEqual(self.sync(), [])

    def test_a_turn_outside_a_repository_carries_no_tokens(self):
        self.accept_tokens()
        consent = self.fixture.data / "connection/outbox/record-outside-repos"
        consent.write_bytes(b"")
        consent.chmod(0o600)
        # Not a temporary folder and not in a repository, as in claude_hook.py.
        folder = isolation.real_home() / f"devdiary-outside-codex-{os.getpid()}"
        folder.mkdir(exist_ok=True)
        self.addCleanup(folder.rmdir)
        self.used(cwd=str(folder))
        self.fire("Stop", turn_id="turn-1", cwd=str(folder))
        self.assertEqual(self.tokens(), [("Stop", None, None)])
        self.assertNotIn("repository_ref", self.fixture.received[-1])
        self.assertEqual(self.fixture.count("token_sums"), 0)

    def test_a_subagent_s_requests_go_to_its_own_end_and_not_to_the_turn_s(self):
        self.accept_tokens()
        self.used()
        for _ in range(2):
            self.used(agent_id="child", agent_type="worker")
        self.fire("SubagentStop", turn_id="turn-1", agent_id="child")
        self.fire("Stop", turn_id="turn-1")
        self.assertEqual(
            self.tokens(), [("SubagentStop", summed(2), 2), ("Stop", summed(1), 1)]
        )

    def test_each_turn_has_its_own_sum_and_a_turn_with_no_request_has_none(self):
        self.accept_tokens()
        self.used(turn="turn-1")
        self.used(turn="turn-2")
        self.used(turn="turn-2")
        self.fire("Stop", turn_id="turn-1")
        self.fire("Stop", turn_id="turn-2")
        self.fire("Stop", turn_id="turn-3")
        self.assertEqual(
            self.tokens(),
            [("Stop", summed(1), 1), ("Stop", summed(2), 2), ("Stop", None, None)],
        )

    def test_the_sum_is_not_sent_until_the_scope_accepts_it(self):
        self.used()
        self.fire("Stop", turn_id="turn-1")
        self.assertEqual(self.tokens(), [("Stop", None, None)])

    def test_a_turn_that_started_before_the_answer_has_its_whole_sum(self):
        self.used()
        self.accept_tokens()
        self.used()
        self.fire("Stop", turn_id="turn-1")
        self.assertEqual(self.tokens(), [("Stop", summed(2), 2)])

    def test_a_request_with_a_count_the_wire_refuses_is_left_out_of_the_sum(self):
        self.accept_tokens()
        self.used()
        self.used(usage={**USAGE, "input_tokens": -1})
        self.used(usage={**USAGE, "total_tokens": "many"})
        self.used(usage={**USAGE, "output_tokens": 10**12 + 1})
        self.used(usage="PRIVATE_CODEX_SENTINEL")
        self.fire("Stop", turn_id="turn-1")
        self.assertEqual(self.tokens(), [("Stop", summed(1), 1)])

    def test_no_other_event_carries_tokens(self):
        self.accept_tokens()
        self.used()
        self.fire("UserPromptSubmit", turn_id="turn-1", token_usage=USAGE)
        self.fire("SessionEnd", turn_id="turn-1", token_usage=USAGE)
        self.assertEqual(
            self.tokens(),
            [("UserPromptSubmit", None, None), ("SessionEnd", None, None)],
        )

    def test_upgrade_and_remove_keep_unrelated_hooks_and_pending_evidence(self):
        settings = self.fixture.settings
        doc = json.loads(settings.read_bytes())
        unrelated = {"hooks": [{"type": "command", "command": "other-tool"}]}
        doc["hooks"]["Stop"].append(unrelated)
        settings.write_text(json.dumps(doc))
        self.fire("Stop", turn_id="turn-1")
        self.fixture.run_collector("upgrade", "--vendor", "codex", "--yes")
        self.fixture.run_collector("uninstall", "--vendor", "codex")
        self.assertEqual(
            json.loads(settings.read_bytes()), {"hooks": {"Stop": [unrelated]}}
        )
        self.assertFalse(
            (self.fixture.config / "systemd/user/devdiary-codex-sync.timer").exists()
        )
        rows = self.sync()
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["runtime"], "codex")


def setUpModule():
    isolation.guard()


if __name__ == "__main__":
    unittest.main()
