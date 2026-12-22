#!/usr/bin/env python3
"""Exercise Self and fieldless structs through the real language-server protocol."""

import os
from pathlib import Path
import tempfile

from config_ide_protocol import LspClient, LS, position


SOURCE = """struct Marker;
struct Braced {};
struct Point { x: int; };
impl Point {
    fn origin() -> Self { return Self(x: 1); };
    fn copy(value: Self) -> Self { return value; };
    fn again() -> Self { return Self::origin(); };
};
trait ClonePoint {
    fn clone(self) -> Self;
    fn combine(value: Self) -> Self;
};
var marker = Marker();
var point = Point::origin();
var copied = Point::copy(value: point);
var again = Point::again();
"""


def main():
    with tempfile.TemporaryDirectory(prefix="spar-core-ide-") as temporary:
        project = Path(temporary)
        path = project / "core.spar"
        path.write_text(SOURCE)
        uri = path.as_uri()
        client = LspClient(LS, os.environ.copy())
        try:
            client.request("initialize", {"processId": None, "rootUri": project.as_uri(),
                                          "capabilities": {"textDocument": {
                                              "completion": {"completionItem": {"snippetSupport": True}}}}})
            client.notify("initialized", {})
            client.notify("textDocument/didOpen", {"textDocument": {
                "uri": uri, "languageId": "spar", "version": 1, "text": SOURCE}})
            diagnostics = client.diagnostics(uri, 1)
            assert not diagnostics, diagnostics

            def request(method, marker, after=False):
                return client.request(method, {"textDocument": {"uri": uri},
                                               "position": position(SOURCE, marker, after)})

            for marker in ("Self { return", "Self(x: 1)"):
                location = request("textDocument/definition", marker)
                if isinstance(location, list):
                    location = location[0]
                assert location and location["uri"] == uri and location["range"]["start"]["line"] == 2, location
            hover = request("textDocument/hover", "Self(x: 1)")
            assert hover and "Point" in str(hover), hover
            trait_line = position(SOURCE, "trait ClonePoint")["line"]
            for marker in ("Self;", "Self) -> Self;"):
                location = request("textDocument/definition", marker)
                if isinstance(location, list):
                    location = location[0]
                assert location and location["uri"] == uri and location["range"]["start"]["line"] == trait_line, location
                hover = request("textDocument/hover", marker)
                assert hover and "ClonePoint" in str(hover), hover
            marker_hover = request("textDocument/hover", "Marker;")
            assert marker_hover and "struct Marker" in str(marker_hover), marker_hover
            completion = request("textDocument/completion", "return Self(", True)
            items = completion if isinstance(completion, list) else completion.get("items", [])
            assert "x:" in {item["label"] for item in items}, items
            completion = request("textDocument/completion", "return Self::", True)
            items = completion if isinstance(completion, list) else completion.get("items", [])
            assert "origin" in {item["label"] for item in items}, items

            bad = "fn bad(value: Self) -> Self { return value; };"
            client.notify("textDocument/didChange", {"textDocument": {"uri": uri, "version": 2},
                                                     "contentChanges": [{"text": bad}]})
            errors = client.diagnostics(uri, 2)
            assert any("Self" in item["message"] for item in errors), errors
        finally:
            client.close()
    print("ok Self navigation, hover, completion, and fieldless struct diagnostics")


if __name__ == "__main__":
    main()
