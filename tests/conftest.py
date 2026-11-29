import json
import shutil
import subprocess
from pathlib import Path

import pytest
from terraform import FixtureName, Workspace, WorkspaceFactory

TESTS = Path(__file__).resolve().parent
BINARY = "terraform-provider-apphost"


@pytest.fixture(scope="session")
def plugins(tmp_path_factory: pytest.TempPathFactory) -> Path:
    if not shutil.which("terraform"):
        pytest.skip("terraform is not on PATH")
    build = subprocess.run(
        [
            "cargo",
            "build",
            "--locked",
            "--bin",
            BINARY,
            "--message-format=json-render-diagnostics",
        ],
        cwd=TESTS.parent,
        stdout=subprocess.PIPE,
        text=True,
        check=True,
    )
    artifacts = map(json.loads, build.stdout.splitlines())
    executable = next(
        a["executable"]
        for a in artifacts
        if a["reason"] == "compiler-artifact"
        and a["target"]["name"] == BINARY
        and a["executable"]
    )
    directory = tmp_path_factory.mktemp("plugins")
    (directory / BINARY).symlink_to(executable)
    return directory


@pytest.fixture
def workspace(tmp_path: Path, plugins: Path) -> WorkspaceFactory:
    def open_fixture(name: FixtureName) -> Workspace:
        shutil.copytree(TESTS / "fixtures" / name, tmp_path, dirs_exist_ok=True)
        return Workspace(tmp_path, plugins)

    return open_fixture
