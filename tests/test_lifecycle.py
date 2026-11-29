import pytest
from terraform import Workspace, WorkspaceFactory, changes, marked_paths

MAIN = "apphost_deployment.main"
CHILD = "apphost_deployment.child"


@pytest.fixture
def ws(workspace: WorkspaceFactory) -> Workspace:
    return workspace("lifecycle")


def test_create(ws: Workspace) -> None:
    ws.run("validate")
    plan = changes(ws.plan())
    main, child = plan[MAIN], plan[CHILD]
    assert set(marked_paths(main["after_unknown"])) == {
        "endpoints[0].address",
        "endpoints[1].address",
        "full_name",
        "id",
        "revision",
        "rule[0].id",
        "rule[0].token_length",
        "rule[1].id",
        "rule[1].token_length",
    }
    assert main["after"]["size"] == 1
    assert main["after"]["region"] == "eu"
    assert list(marked_paths(main["after_sensitive"])) == ["secret"]
    assert child["after"]["extra"]["label"] == "child"
    assert "extra.id" in marked_paths(child["after_unknown"])

    ws.apply_plan()
    assert ws.output("main") == {
        "aliases": ["a", "b"],
        "enabled": True,
        "endpoints": [
            {"address": "localhost:8080", "host": "localhost", "port": 8080},
            {"address": "example.com", "host": "example.com"},
        ],
        "extra": {"answer": 42, "nested": ["x", "y"]},
        "full_name": "crab-alpha",
        "id": "deployment-1",
        "level": 1,
        "limits": {"cpu": 2},
        "mode": "safe",
        "mount": [],
        "name": "alpha",
        "owner": {"email": "ops@example.com", "name": "ops"},
        "ratio": 0.25,
        "region": "eu",
        "revision": 1,
        "rule": [
            {"id": "rule-22", "port": 22, "protocol": "tcp"},
            {"id": "rule-53", "port": 53},
        ],
        "secret": "hunter2",
        "size": 1,
        "source": {"image": {"name": "nginx"}},
        "tags": {"env": "test"},
        "volume": {},
        "zones": ["eu", "us"],
    }
    child = ws.output("child")
    assert child["extra"] == {"id": "deployment-1", "label": "child"}
    assert child["name"] == "child-deployment-1"
    assert child["full_name"] == "crab-child-deployment-1"
    assert set(ws.store()) == {"deployment-1", "deployment-2"}
    ws.no_changes()


def test_update_in_place(ws: Workspace) -> None:
    ws.apply()
    ws.set_vars(tags={"env": "prod"}, image_source={"build": {"context": "."}})
    plan = changes(ws.plan())
    assert {k: v["actions"] for k, v in plan.items()} == {
        CHILD: ["no-op"],
        MAIN: ["update"],
    }
    assert list(marked_paths(plan[MAIN]["after_unknown"])) == ["revision"]
    ws.apply_plan()
    main = ws.output("main")
    assert main["id"] == "deployment-1"
    assert main["revision"] == 2
    assert main["tags"] == {"env": "prod"}
    assert main["source"] == {"build": {"context": "."}}
    ws.no_changes()


def test_replace(ws: Workspace) -> None:
    ws.apply()
    ws.set_vars(name="beta")
    plan = changes(ws.plan())
    assert {k: v["actions"] for k, v in plan.items()} == {
        k: ["delete", "create"] for k in (CHILD, MAIN)
    }
    assert plan[MAIN]["replace_paths"] == [["name"]]
    assert set(marked_paths(plan[MAIN]["after_unknown"])) == {
        "endpoints[0].address",
        "endpoints[1].address",
        "full_name",
        "id",
        "revision",
        "rule[0].id",
        "rule[0].token_length",
        "rule[1].id",
        "rule[1].token_length",
    }
    ws.apply_plan()
    main = ws.output("main")
    assert main["id"] == "deployment-3"
    assert main["full_name"] == "crab-beta"
    assert main["revision"] == 1
    assert set(ws.store()) == {"deployment-3", "deployment-4"}
    ws.no_changes()


def test_drift(ws: Workspace) -> None:
    ws.apply()
    with ws.edit_json("store.json") as objects:
        del objects["deployment-1"]
    assert changes(ws.plan())[MAIN]["actions"] == ["create"]
    ws.apply_plan()
    ws.no_changes()


def test_import(ws: Workspace) -> None:
    ws.apply()
    ws.run("state", "rm", MAIN)
    ws.run("import", MAIN, "deployment-1")
    ws.no_changes()


def test_state_upgrade(ws: Workspace) -> None:
    ws.apply()
    with ws.edit_main_state() as instance:
        instance["schema_version"] = 0
        attrs = instance["attributes"]
        attrs["labels"] = attrs.pop("tags")
    ws.no_changes("-refresh=false")


def test_destroy(ws: Workspace) -> None:
    ws.apply()
    ws.run("destroy", "-auto-approve")
    assert ws.state() == {}
    assert ws.store() == {}
