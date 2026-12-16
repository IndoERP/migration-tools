"""Exercise Studio over a real MCP stdio connection with a synthetic project."""

import json
from pathlib import Path
import shutil

import anyio
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
import pytest


@pytest.mark.parametrize("project", [False, True], ids=["job", "project"])
def test_native_studio_mcp_is_pinned_and_read_only(tmp_path, project):
    executable = shutil.which("erp-migration-studio")
    if not executable:
        pytest.skip("erp-migration-studio is not installed")

    example = Path(__file__).resolve().parents[1] / "examples/studio/custom.json"
    job = json.loads(example.read_text(encoding="utf-8"))
    job["name"] = "private-label"
    source, transform, output = job["nodes"]
    source["key"] = "private-input.csv"
    output["key"] = "private-output.csv"
    region = next(f for f in transform["mapping"]["fields"] if f["target"] == "region_code")
    region["fallback"] = "private-default"
    path = tmp_path / "job.json"
    path.write_text(json.dumps(job), encoding="utf-8")
    data = tmp_path / source["key"]
    valid = (
        "site_key,site_label,region,capacity,opened,company\n"
        "S01,private-row,,87.50,2026-02-01,NORTH\n"
    )
    data.write_text(valid, encoding="utf-8")
    entry = path
    if project:
        entry = tmp_path / "private-project.studio.json"
        entry.write_text(
            json.dumps({"version": 1, "name": "private-name", "workflows": [path.name]}),
            encoding="utf-8",
        )
    server = StdioServerParameters(command=executable, args=["--mcp", str(entry)])

    async def check():
        with anyio.fail_after(15):
            async with stdio_client(server) as (reader, writer), ClientSession(reader, writer) as client:
                await client.initialize()
                tools = (await client.list_tools()).tools
                assert {"studio_describe", "studio_validate", "studio_audit"} <= {t.name for t in tools}
                assert all(t.annotations.readOnlyHint for t in tools)

                async def call(name, *, error=False):
                    arguments = {"workflow": 1} if project and name != "studio_describe" else {}
                    reply = await client.call_tool(name, arguments)
                    assert reply.isError is error
                    assert "private-" not in reply.model_dump_json()
                    return reply.structuredContent

                description = await call("studio_describe")
                if project:
                    (description,) = description["workflows"]
                    assert description["workflow"] == 1
                assert description["steps"][1]["target"]["model"] == "x_example.site"
                assert (await call("studio_validate"))["accepted"] == 1
                # The job stays pinned, while every scan reads the current extract.
                path.write_text("{}", encoding="utf-8")
                if project:
                    entry.write_text("{}", encoding="utf-8")
                data.write_text(valid + "S02,Site,,private-invalid,,NORTH\n", encoding="utf-8")
                await call("studio_validate", error=True)
                audit = await call("studio_audit")
                if project:
                    assert audit["workflow"] == 1
                assert (audit["accepted"], audit["rejected"]) == (1, 1)
                assert audit["samples"][0]["row"] == 2

    anyio.run(check)
    assert set(tmp_path.iterdir()) == {entry, path, data}
