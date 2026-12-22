#!/usr/bin/env python3
"""A slow old edit must not delay or overwrite a newer document version."""

import os
from pathlib import Path
import tempfile

from config_ide_protocol import LspClient, LS


def main():
    with tempfile.TemporaryDirectory(prefix="spar-ls-change-order-") as temporary:
        project = Path(temporary)
        path = project / "main.spar"
        path.write_text("var first: int = 1;\n")
        uri = path.as_uri()
        client = LspClient(LS, os.environ.copy())
        try:
            client.request("initialize", {"processId": None, "rootUri": project.as_uri(),
                                          "capabilities": {}})
            client.notify("initialized", {})
            client.notify("textDocument/didOpen", {"textDocument": {
                "uri": uri, "languageId": "spar", "version": 1, "text": "var first: int = 1;\n"}})
            client.diagnostics(uri, 1)

            slow = "".join(f"var item{number}: int = {number};\n" for number in range(1500))
            latest = "var latest: int = missingValue;\n"
            client.notify("textDocument/didChange", {"textDocument": {
                "uri": uri, "version": 2}, "contentChanges": [{"text": slow}]})
            client.notify("textDocument/didChange", {"textDocument": {
                "uri": uri, "version": 3}, "contentChanges": [{"text": latest}]})

            seen = []
            while True:
                message = client.receive()
                if message.get("method") != "textDocument/publishDiagnostics":
                    continue
                params = message["params"]
                if params.get("uri") != uri or params.get("version") not in (2, 3):
                    continue
                seen.append(params["version"])
                if params["version"] == 3:
                    assert any("missingValue" in item["message"] for item in params["diagnostics"]), params
                    break
            assert seen == [3], f"stale edit published before current edit: {seen}"
        finally:
            client.close()
    print("ok newer edit overtakes stale compiler analysis")


if __name__ == "__main__":
    main()
