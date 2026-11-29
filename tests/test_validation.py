from terraform import WorkspaceFactory


def test_resource(workspace: WorkspaceFactory) -> None:
    diagnostics = workspace("validation").diagnostics("validate", status=1)
    assert [(d["severity"], d["summary"]) for d in diagnostics] == [
        ("error", "Invalid name"),
        ("error", "Invalid port"),
    ]
    name, port = diagnostics
    assert name["snippet"]["code"].strip() == 'name = ""'
    assert port["snippet"]["code"].strip() == "port = 70000"
    assert port["detail"] == "70000 is not a valid port."


def test_provider(workspace: WorkspaceFactory) -> None:
    # Validate treats variables as unknown; planning checks the resolved value.
    (error,) = workspace("provider_validation").diagnostics("plan", status=1)
    assert (error["severity"], error["summary"]) == ("error", "Invalid store")
    assert error["snippet"]["code"].strip() == 'store = ""'


def test_warnings(workspace: WorkspaceFactory) -> None:
    deprecated, ratio = workspace("attributes").diagnostics("plan", status=0)
    assert (deprecated["severity"], deprecated["summary"]) == (
        "warning",
        "Argument is deprecated",
    )
    assert deprecated["snippet"]["code"].strip() == 'legacy   = "old"'
    assert deprecated["detail"] == "use `tags` instead"
    assert (ratio["severity"], ratio["summary"]) == ("warning", "Ratio above 1")
    assert ratio["snippet"]["code"].strip() == "ratio    = 2"


def test_block_limits(workspace: WorkspaceFactory) -> None:
    (error,) = workspace("block_limits").diagnostics("validate", status=1)
    assert (error["severity"], error["summary"]) == ("error", "Too many rule blocks")
