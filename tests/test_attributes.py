from terraform import WorkspaceFactory, changes, marked_paths, without_nulls

MAIN = "apphost_deployment.main"


def test_unknown_dynamic_and_set_elements(workspace: WorkspaceFactory) -> None:
    ws = workspace("minimal")
    (ws.path / "child.tf").write_text("""
resource "apphost_deployment" "child" {
  name  = "child"
  extra = apphost_deployment.main.id
  zones = [apphost_deployment.main.id, apphost_deployment.main.full_name]
}
""")
    child = "apphost_deployment.child"
    unknown = marked_paths(changes(ws.plan())[child]["after_unknown"])
    assert {"extra", "zones[0]", "zones[1]"} <= set(unknown)
    ws.apply_plan()
    state = ws.state()
    main, child_values = state[MAIN]["values"], state[child]["values"]
    assert child_values["extra"] == main["id"]
    assert sorted(child_values["zones"]) == sorted([main["id"], main["full_name"]])
    ws.no_changes()


def test_numeric_precision(workspace: WorkspaceFactory) -> None:
    ws = workspace("minimal")
    (ws.path / "numbers.tf").write_text("""
variable "number" { type = number }
resource "apphost_deployment" "numeric" {
  name  = "numeric"
  ratio = 0.1
  extra = { n = var.number }
}
""")
    n = 18446744073709551617
    numeric = "apphost_deployment.numeric"
    ws.set_vars(number=n)
    ws.apply()
    assert ws.state()[numeric]["values"]["extra"]["n"] == n
    ws.no_changes()
    ws.no_changes("-refresh=false")
    ws.set_vars(number=n + 1)
    assert changes(ws.plan())[numeric]["actions"] == ["update"]


def test_sensitive_and_write_only(workspace: WorkspaceFactory) -> None:
    ws = workspace("attributes")
    main = changes(ws.plan())[MAIN]
    assert list(marked_paths(main["after_sensitive"])) == ["secret"]
    assert main["after"].get("password") is None
    text = ws.run("show", "plan.tfplan")
    assert "(sensitive value)" in text
    assert "hunter2" not in text
    ws.apply_plan()
    for filename in ["store.json", "terraform.tfstate"]:
        assert "s3cret" not in (ws.path / filename).read_text()
    ws.no_changes()


def test_nested_blocks(workspace: WorkspaceFactory) -> None:
    ws = workspace("blocks")
    ws.apply()
    values = without_nulls(ws.state()[MAIN]["values"])
    assert values["mount"] == [{"path": "/cache", "read_only": True}, {"path": "/data"}]
    assert values["volume"] == {"data": {"size": 10}, "logs": {"size": 1}}
    ws.no_changes()


def test_attach_and_detach_volume(workspace: WorkspaceFactory) -> None:
    ws = workspace("minimal")
    ws.apply()
    # Override the fixture's volume blocks without duplicating its provider configuration.
    override = ws.path / "volume_override.tf"
    override.write_text(
        'resource "apphost_deployment" "main" {\n  volume "logs" { size = 1 }\n}\n'
    )
    assert changes(ws.plan())[MAIN]["actions"] == ["update"]
    ws.apply_plan()
    assert ws.state()[MAIN]["values"]["id"] == "deployment-1"
    override.unlink()
    main = changes(ws.plan())[MAIN]
    assert main["actions"] == ["delete", "create"]
    assert main["replace_paths"] == [["volume", "logs"]]
    ws.apply_plan()
    assert ws.state()[MAIN]["values"]["id"] == "deployment-2"
    ws.no_changes()
