import os
import signal
import time

import pytest
from terraform import Workspace, WorkspaceFactory, changes

MAIN = "apphost_deployment.main"


@pytest.fixture
def ws(workspace: WorkspaceFactory) -> Workspace:
    return workspace("minimal")


def expect_error(ws: Workspace, summary: str, *args: str) -> None:
    (error,) = ws.diagnostics(*args, status=1)
    assert (error["severity"], error["summary"]) == ("error", summary)


def test_create(ws: Workspace) -> None:
    ws.set_vars(fail_on="create")
    expect_error(ws, "Failing create", "apply", "-auto-approve")
    assert MAIN not in ws.state()
    assert not ws.store()


def test_partial_create(ws: Workspace) -> None:
    ws.set_vars(fail_on="create_partially")
    expect_error(ws, "Failing create", "apply", "-auto-approve")
    main = ws.state()[MAIN]
    assert main["tainted"] is True
    assert main["values"]["id"] == "deployment-1"
    ws.set_vars()
    assert changes(ws.plan())[MAIN]["actions"] == ["delete", "create"]
    ws.apply_plan()
    assert set(ws.store()) == {"deployment-2"}


def test_update(ws: Workspace) -> None:
    ws.apply()
    ws.set_vars(fail_on="update", tags={"env": "prod"})
    expect_error(ws, "Failing update", "apply", "-auto-approve")
    values = ws.state()[MAIN]["values"]
    assert values["tags"] == {"env": "test"}
    assert values["revision"] == 1
    assert changes(ws.plan())[MAIN]["actions"] == ["update"]


def test_plan_delete_error(ws: Workspace) -> None:
    ws.set_vars(fail_on="plan_delete")
    ws.apply()
    expect_error(ws, "Failing plan_delete", "plan", "-destroy")
    assert ws.state()[MAIN]["values"]["id"] == "deployment-1"
    assert set(ws.store()) == {"deployment-1"}


def test_plan_delete_warning(ws: Workspace) -> None:
    ws.set_vars(tags={"warn_on_delete": "true"})
    ws.apply()
    (warning,) = ws.diagnostics("plan", "-destroy", "-out=plan.tfplan", status=0)
    assert (warning["severity"], warning["summary"]) == ("warning", "Planned deletion")
    assert warning["detail"] == "deployment-1 will be deleted."
    ws.apply_plan()
    assert MAIN not in ws.state()
    assert not ws.store()


def test_delete(ws: Workspace) -> None:
    ws.set_vars(fail_on="delete")
    ws.apply()
    expect_error(ws, "Failing delete", "destroy", "-auto-approve")
    assert MAIN in ws.state()
    assert set(ws.store()) == {"deployment-1"}


def test_cancellation(ws: Workspace) -> None:
    ws.set_vars(sleep_ms=60_000)
    ws.env["APPHOST_SHUTDOWN_LOG"] = "shutdown.log"
    marker = ws.path / "store.sleeping"
    with ws.spawn("apply", "-auto-approve") as proc:
        deadline = time.monotonic() + 30
        while not marker.exists():
            assert proc.poll() is None, proc.communicate()
            assert time.monotonic() < deadline, "create never started"
            time.sleep(0.05)
        os.killpg(proc.pid, signal.SIGINT)
        stdout, stderr = proc.communicate(timeout=20)
        assert proc.returncode != 0
        assert "Operation cancelled" in stdout + stderr
    assert not ws.store()
    assert (ws.path / "shutdown.log").read_text().splitlines().count(
        marker.read_text()
    ) == 1
