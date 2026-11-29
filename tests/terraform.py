"""Drive the actual CLI. Each Workspace owns its configuration, state, store and log."""

import os
import signal
import subprocess
from collections.abc import Callable, Generator, Iterator
from contextlib import contextmanager, suppress
from pathlib import Path
from typing import Any, Literal

import simplejson as json

# The keys inside Terraform values depend on the provider schema.
type JSONObject = dict[str, Any]
type FixtureName = Literal[
    "attributes",
    "block_limits",
    "blocks",
    "for_each",
    "lifecycle",
    "minimal",
    "nested",
    "provider_validation",
    "unknown_provider",
    "validation",
]
type WorkspaceFactory = Callable[[FixtureName], Workspace]


def loads(text: str) -> Any:
    return json.loads(text, use_decimal=True)


def without_nulls(value: Any) -> Any:
    if isinstance(value, dict):
        return {k: without_nulls(v) for k, v in value.items() if v is not None}
    if isinstance(value, list):
        return [without_nulls(v) for v in value]
    return value


def marked_paths(value: object, path: str = "") -> Iterator[str]:
    """Terraform represents unknown and sensitive paths as nested boolean masks."""
    if value is True:
        yield path
    elif isinstance(value, dict):
        for key, child in value.items():
            yield from marked_paths(child, f"{path}.{key}" if path else key)
    elif isinstance(value, list):
        for index, child in enumerate(value):
            yield from marked_paths(child, f"{path}[{index}]")


def changes(plan: JSONObject) -> dict[str, JSONObject]:
    return {entry["address"]: entry["change"] for entry in plan["resource_changes"]}


class Workspace:
    def __init__(self, path: Path, plugins: Path) -> None:
        self.path = path
        cli = path / "cli.tfrc"
        cli.write_text(
            "provider_installation {\n  dev_overrides {\n"
            f'    "terracrab/apphost" = {json.dumps(str(plugins))}\n'
            "  }\n  direct {}\n}\n"
        )
        self.env = {
            k: v for k, v in os.environ.items() if not k.startswith(("TF_", "APPHOST_"))
        }
        self.env.update(
            TF_CLI_CONFIG_FILE=str(cli),
            TF_IN_AUTOMATION="1",
            TF_INPUT="0",
            CHECKPOINT_DISABLE="1",
            TF_LOG="debug",
            TF_LOG_PATH=str(path / "terraform.log"),
        )
        self.set_vars()

    def set_vars(self, **variables: object) -> None:
        (self.path / "terraform.tfvars.json").write_text(
            json.dumps({"store": str(self.path / "store.json"), **variables})
        )

    @contextmanager
    def spawn(self, *args: str) -> Generator[subprocess.Popen[str], None, None]:
        proc = subprocess.Popen(
            ["terraform", *args, "-no-color"],
            cwd=self.path,
            env=self.env,
            text=True,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )
        try:
            yield proc
        finally:
            if proc.poll() is None:
                with suppress(ProcessLookupError):
                    os.killpg(proc.pid, signal.SIGKILL)
            proc.communicate()

    def run(self, *args: str, status: int = 0) -> str:
        with self.spawn(*args) as proc:
            stdout, stderr = proc.communicate(timeout=90)
            assert proc.returncode == status, (
                f"terraform {' '.join(args)}\n{stdout}\n{stderr}\n{self.path}"
            )
            return stdout

    def diagnostics(self, *args: str, status: int) -> list[JSONObject]:
        text = self.run(*args, "-json", status=status)
        if args[0] == "validate":
            diagnostics = loads(text)["diagnostics"]
        else:
            events = (loads(line) for line in text.splitlines() if line.startswith("{"))
            diagnostics = [
                event["diagnostic"] for event in events if event["type"] == "diagnostic"
            ]
        return sorted(
            (
                d
                for d in diagnostics
                if d["summary"] != "Provider development overrides are in effect"
            ),
            key=lambda d: d["summary"],
        )

    def plan(self, *args: str) -> JSONObject:
        self.run("plan", "-out=plan.tfplan", *args)
        return loads(self.run("show", "-json", "plan.tfplan"))

    def apply(self) -> None:
        self.run("apply", "-auto-approve")

    def apply_plan(self) -> None:
        self.run("apply", "plan.tfplan")

    def no_changes(self, *args: str) -> None:
        self.run("plan", "-detailed-exitcode", *args)

    def state(self) -> dict[str, JSONObject]:
        state = loads(self.run("show", "-json"))
        root = state.get("values", {}).get("root_module", {})
        return {r["address"]: r for r in root.get("resources", [])}

    def output(self, name: str) -> Any:
        return without_nulls(loads(self.run("output", "-json", name)))

    def store(self, filename: str = "store.json") -> dict[str, JSONObject]:
        path = self.path / filename
        return loads(path.read_text()) if path.exists() else {}

    @contextmanager
    def edit_json(self, filename: str) -> Generator[JSONObject, None, None]:
        path = self.path / filename
        data = loads(path.read_text())
        yield data
        path.write_text(json.dumps(data))

    @contextmanager
    def edit_main_state(self) -> Generator[JSONObject, None, None]:
        with self.edit_json("terraform.tfstate") as state:
            main = next(
                r
                for r in state["resources"]
                if r["type"] == "apphost_deployment" and r["name"] == "main"
            )
            yield main["instances"][0]
