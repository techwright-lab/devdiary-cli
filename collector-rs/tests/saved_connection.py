"""A connection saved the way pairing leaves it, so `devdiary setup` reuses it."""

import json
import os
import uuid
from pathlib import Path

import isolation
import terminal

COLLECTOR_REF = "urn:devdiary:collector:11111111-1111-4111-8111-111111111111"
TOKEN = "dc_live_" + "s" * 43
FAKE_SYSTEMCTL = """#!/bin/sh
case "$*" in
  *is-enabled*) echo enabled ;;
  *is-active*) echo active ;;
esac
"""
# Remembers which agents are loaded. Bootout of an agent that is not loaded
# fails, as launchctl's does.
FAKE_LAUNCHCTL = """#!/bin/sh
dir="$(dirname "$0")"
case "$1" in
  print)
    case "$2" in
      gui/*/*) test -e "$dir/loaded-${2##*/}" ;;
    esac ;;
  bootstrap) : > "$dir/loaded-$(basename "$3" .plist)" ;;
  bootout) rm "$dir/loaded-${2##*/}" 2>/dev/null || exit 3 ;;
esac
"""


def save(
    home,
    origin,
    refs,
    versions=(1, 2),
    opt_in=False,
    collector_ref=COLLECTOR_REF,
    installation_id=None,
):
    """Write installation.json and connection.json; return the connection folder."""
    data = Path(home) / ".local/share/devdiary/cli/claude"
    data.parent.mkdir(parents=True, exist_ok=True)
    data.mkdir(mode=0o700)
    connection = data / "connection"
    connection.mkdir(mode=0o700)
    installation = {
        "installation_id": installation_id or str(uuid.uuid4()),
        "origin": origin,
        "scope_kind": "installation",
        "record_orchestrated_outside_repos": opt_in,
    }
    scope = {
        "endpoint": origin + "/ingest/v1/observations",
        "collector_ref": collector_ref,
        "installation_id": installation["installation_id"],
        "scope_kind": "installation",
        "observation_schema_versions": list(versions),
        "record_orchestrated_outside_repos": opt_in,
    }
    saved = {"scope": scope, "token": TOKEN, "repository_refs": list(refs)}
    for name, value in (
        ("installation.json", installation),
        ("connection.json", saved),
    ):
        (connection / name).write_text(json.dumps(value))
        (connection / name).chmod(0o600)
    return connection


def environment(root, home, base=None):
    """HOME, a unit folder and a fake scheduler under `root`, and no wait for a first session."""
    systemctl = Path(root) / "bin/systemctl"
    launchctl = Path(root) / "bin/launchctl"
    systemctl.parent.mkdir(exist_ok=True)
    for path, script in ((systemctl, FAKE_SYSTEMCTL), (launchctl, FAKE_LAUNCHCTL)):
        path.write_text(script)
        path.chmod(0o700)
    base = terminal.local_browser(os.environ if base is None else base)
    return {
        **isolation.inherited(base),
        "HOME": str(home),
        "DEVDIARY_DEBUG_FIRST_SESSION_WAIT": "0",
        "XDG_CONFIG_HOME": str(Path(root) / "config"),
        "DEVDIARY_COLLECTOR_SYSTEMCTL": str(systemctl),
        isolation.LAUNCHCTL: str(launchctl),
    }
