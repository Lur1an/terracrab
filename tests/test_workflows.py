from pathlib import Path
from typing import Literal

import pytest

from terraform import Workspace, WorkspaceFactory, changes

MAIN = "apphost_deployment.main"


@pytest.fixture
def ws(workspace: WorkspaceFactory) -> Workspace:
    return workspace("minimal")


def test_shutdown_without_configuration(ws: Workspace) -> None:
    ws.env["APPHOST_SHUTDOWN_LOG"] = "shutdown.log"
    ws.run("validate")
    assert not (ws.path / "shutdown.log").exists()


@pytest.mark.parametrize("method", ["replace_flag", "taint"])
def test_force_replace(ws: Workspace, method: Literal["taint", "replace_flag"]) -> None:
    ws.apply()
    if method == "taint":
        ws.run("taint", MAIN)
        plan = ws.plan()
    else:
        plan = ws.plan(f"-replace={MAIN}")
    assert changes(plan)[MAIN]["actions"] == ["delete", "create"]
    ws.apply_plan()
    assert set(ws.store()) == {"deployment-2"}
    ws.no_changes()


def test_refresh_only(ws: Workspace) -> None:
    ws.apply()
    changed = {"env": "changed"}
    with ws.edit_json("store.json") as objects:
        objects["deployment-1"]["tags"] = changed
    plan = ws.plan("-refresh-only")
    assert plan["resource_drift"][0]["change"]["actions"] == ["update"]
    ws.apply_plan()
    assert ws.state()[MAIN]["values"]["tags"] == changed
    assert ws.store()["deployment-1"]["tags"] == changed
    assert changes(ws.plan())[MAIN]["actions"] == ["update"]


def import_block(ws: Workspace, deployment: str) -> Path:
    file = ws.path / "import.tf"
    file.write_text(f'import {{\n  to = {MAIN}\n  id = "{deployment}"\n}}\n')
    return file


def test_import_block(ws: Workspace) -> None:
    ws.apply()
    ws.run("state", "rm", MAIN)
    file = import_block(ws, "deployment-1")
    main = changes(ws.plan())[MAIN]
    assert main["actions"] == ["no-op"]
    assert main["importing"] == {"id": "deployment-1"}
    ws.apply_plan()
    file.unlink()
    ws.no_changes()


def test_import_missing(ws: Workspace) -> None:
    import_block(ws, "deployment-404")
    (error,) = ws.diagnostics("plan", status=1)
    assert (error["severity"], error["summary"]) == (
        "error",
        "Cannot import non-existent remote object",
    )


def test_newer_state(ws: Workspace) -> None:
    ws.apply()
    with ws.edit_main_state() as instance:
        instance["schema_version"] = 99
    (error,) = ws.diagnostics("plan", status=1)
    assert (error["severity"], error["summary"]) == (
        "error",
        "Resource instance managed by newer provider version",
    )


def test_without_tls(ws: Workspace) -> None:
    log = ws.path / "terraform.log"
    tls = "configuring client automatic mTLS"
    ws.run("plan")
    assert tls in log.read_text()
    ws.env["TF_DISABLE_PLUGIN_TLS"] = "1"
    log.unlink()
    ws.apply()
    ws.no_changes()
    ws.run("destroy", "-auto-approve")
    assert tls not in log.read_text()


def test_for_each(workspace: WorkspaceFactory) -> None:
    ws = workspace("for_each")
    ws.run("apply", "-auto-approve", "-parallelism=5")
    assert sorted(d["name"] for d in ws.store().values()) == ["a", "b", "c", "d", "e"]
    ws.no_changes()
    ws.run("destroy", "-auto-approve", "-parallelism=5")
    assert not ws.store()


def test_unknown_provider_config(workspace: WorkspaceFactory) -> None:
    ws = workspace("unknown_provider")
    (error,) = ws.diagnostics("plan", status=1)
    assert (error["severity"], error["summary"]) == ("error", "Unknown store")
    ws.run("apply", "-auto-approve", "-target=apphost_deployment.first")
    ws.apply()
    ws.no_changes()
    assert set(ws.store()) == {"deployment-1"}
    assert set(ws.store("store.json.deployment-1")) == {"deployment-1"}
