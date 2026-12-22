#!/usr/bin/env python3
"""Exercise const functions and designated constructors through real LSP traffic."""

import os
from pathlib import Path
import tempfile

from config_ide_protocol import LspClient, LS, position


SOURCE = """export const fn twice(value: int) -> int { return value * 2; };
export struct Value { number: int; };
impl Value {
    #[constructor]
    export const fn initialize(mut self, number: int) -> void {
        self.number = number;
    };
};
const RESULT: int = twice(value: 4);
export var item = Value(number: RESULT);
"""


def labels(result):
    items = result if isinstance(result, list) else result.get("items", [])
    return {item["label"] for item in items}


def main():
    with tempfile.TemporaryDirectory(prefix="spar-const-constructor-ide-") as temporary:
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

            def change(source, version):
                if version == 1:
                    client.notify("textDocument/didOpen", {"textDocument": {
                        "uri": uri, "languageId": "spar", "version": 1, "text": source}})
                else:
                    client.notify("textDocument/didChange", {"textDocument": {
                        "uri": uri, "version": version}, "contentChanges": [{"text": source}]})
                return client.diagnostics(uri, version)

            def request(method, source, marker, after=False):
                return client.request(method, {"textDocument": {"uri": uri},
                                               "position": position(source, marker, after)})

            assert not change(SOURCE, 1)
            hover = request("textDocument/hover", SOURCE, "twice(value: 4)")
            assert hover and "const fn twice" in str(hover), hover
            hover = request("textDocument/hover", SOURCE, "initialize(mut self")
            assert hover and "const fn Value::initialize" in str(hover), hover
            hover = request("textDocument/hover", SOURCE, "constructor]")
            assert hover and "initializes a struct instance" in str(hover), hover

            edits = client.request("textDocument/formatting", {
                "textDocument": {"uri": uri},
                "options": {"tabSize": 4, "insertSpaces": True}})
            assert edits and len(edits) == 1, edits
            formatted = edits[0]["newText"]
            assert "export const fn twice" in formatted, formatted
            assert "export const fn initialize" in formatted, formatted
            assert "#[constructor]" in formatted, formatted

            incomplete = SOURCE.replace("#[constructor]", "#[")
            change(incomplete, 2)
            completion = request("textDocument/completion", incomplete, "#[", True)
            assert "constructor" in labels(completion or []), completion

            keyword_source = SOURCE + "\n"
            assert not change(keyword_source, 3)
            completion = request("textDocument/completion", keyword_source, "\n\n", True)
            assert "const fn" in labels(completion or []), completion

            invalid = "#[constructor] fn make() -> void {};\n"
            errors = change(invalid, 4)
            assert any("constructor" in item["message"] for item in errors), errors

            overflow = ("const fn increment(value: int) -> int { return value + 1; }; "
                        "const BAD: int = increment(value: 9223372036854775807);\n")
            errors = change(overflow, 5)
            assert any("overflow" in item["message"] for item in errors), errors
        finally:
            client.close()
    print("ok const function hover, completion, formatting, and compiler diagnostics; constructor attribute completion and hover")


if __name__ == "__main__":
    main()
