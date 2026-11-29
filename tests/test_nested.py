"""Computed, write-only and requires_replace attributes inside nested blocks and nested attributes."""

import pytest
from terraform import Workspace, WorkspaceFactory, changes, marked_paths, without_nulls

MAIN = "apphost_deployment.main"
TCP = {"port": 22, "protocol": "tcp", "token": "abcd"}
DNS = {"port": 53}


@pytest.fixture
def ws(workspace: WorkspaceFactory) -> Workspace:
    return workspace("nested")


def test_computed(ws: Workspace) -> None:
    main = changes(ws.plan())[MAIN]
    assert set(marked_paths(main["after_unknown"])) == {
        "endpoints[0].address",
        "full_name",
        "id",
        "revision",
        "rule[0].id",
        "rule[0].token_length",
        "rule[1].id",
        "rule[1].token_length",
    }
    ws.apply_plan()
    values = without_nulls(ws.state()[MAIN]["values"])
    assert values["rule"] == [
        {"id": "rule-22", "port": 22, "protocol": "tcp", "token_length": 4},
        {"id": "rule-53", "port": 53},
    ]
    assert values["endpoints"] == [
        {"address": "localhost:8080", "host": "localhost", "port": 8080}
    ]
    ws.no_changes()

    # Objects added in place get their computed values; existing ones keep theirs.
    ws.set_vars(
        rules=[TCP, DNS, {"port": 80}],
        endpoints=[{"host": "localhost", "port": 8080}, {"host": "example.com"}],
    )
    main = changes(ws.plan())[MAIN]
    assert main["actions"] == ["update"]
    assert set(marked_paths(main["after_unknown"])) == {
        "endpoints[1].address",
        "revision",
        "rule[2].id",
        "rule[2].token_length",
    }
    ws.apply_plan()
    values = ws.state()[MAIN]["values"]
    assert values["id"] == "deployment-1"
    assert [r["id"] for r in values["rule"]] == ["rule-22", "rule-53", "rule-80"]
    assert [e["address"] for e in values["endpoints"]] == [
        "localhost:8080",
        "example.com",
    ]
    ws.no_changes()


def test_write_only(ws: Workspace) -> None:
    main = changes(ws.plan())[MAIN]
    assert [rule.get("token") for rule in main["after"]["rule"]] == [None, None]
    ws.apply_plan()
    for filename in ["store.json", "terraform.tfstate"]:
        assert "abcd" not in (ws.path / filename).read_text()
    # The provider got the value while applying.
    assert ws.state()[MAIN]["values"]["rule"][0]["token_length"] == 4
    # Write-only values aren't part of the state, so changing one changes nothing.
    ws.set_vars(rules=[{**TCP, "token": "efghij"}, DNS])
    ws.no_changes()


def test_requires_replace(ws: Workspace) -> None:
    ws.apply()
    ws.set_vars(rules=[TCP, {"port": 54}])
    assert changes(ws.plan())[MAIN]["actions"] == ["update"]

    ws.set_vars(rules=[TCP, DNS, {"port": 80, "protocol": "udp"}])
    main = changes(ws.plan())[MAIN]
    assert main["actions"] == ["delete", "create"]
    assert main["replace_paths"] == [["rule", 2, "protocol"]]

    ws.set_vars(rules=[{**TCP, "protocol": "udp"}, DNS])
    main = changes(ws.plan())[MAIN]
    assert main["actions"] == ["delete", "create"]
    assert main["replace_paths"] == [["rule", 0, "protocol"]]
    ws.apply_plan()
    values = ws.state()[MAIN]["values"]
    assert values["id"] == "deployment-2"
    assert values["rule"][0]["protocol"] == "udp"
    ws.no_changes()
