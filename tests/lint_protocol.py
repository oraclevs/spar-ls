#!/usr/bin/env python3
"""Exercise compiler-backed lint diagnostics and edits through real LSP traffic."""

import os
from pathlib import Path
import tempfile

from config_ide_protocol import LspClient, LS, position


PLAIN = """fn main() -> int {
    var mut number: int = 4;
    var forgotten: int = 5;
    return number;
};
"""

CLEAN = "fn main() -> int { var number: int = 4; return number; };\n"

MANIFEST = """var sparConfig: Record = {
    name: "sample"; version: "1.0.0"; kind: "application";
    lints: { warnings: { unusedVariable: true; }; };
};
"""

MANIFEST_COMPLETION = """var sparConfig: Record = {
    name: "sample"; version: "1.0.0"; kind: "application";
    lints: {
        warnings: {

        };
    };
};
"""

MANIFEST_GROUP_COMPLETION = MANIFEST_COMPLETION.replace(
    "        };\n    };\n", "        };\n        \n    };\n")


def codes(diagnostics):
    return [item.get("code") for item in diagnostics]


def labels(result):
    items = result if isinstance(result, list) else result.get("items", [])
    return {item["label"] for item in items}


def main():
    with tempfile.TemporaryDirectory(prefix="spar-lint-ide-") as temporary:
        root = Path(temporary)
        plain = root / "plain" / "main.spar"
        project = root / "project"
        manifest = project / "SparManifest.spar"
        configured = project / "main.spar"
        plain.parent.mkdir()
        project.mkdir()
        plain.write_text(PLAIN)
        manifest.write_text(MANIFEST)
        configured_source = "fn main() -> int { var forgotten: int = 4; return 0; };\n"
        configured.write_text(configured_source)
        client = LspClient(LS, os.environ.copy())
        try:
            client.request("initialize", {"processId": None, "rootUri": root.as_uri(),
                                          "capabilities": {"textDocument": {
                                              "completion": {"completionItem": {"snippetSupport": True}}}}})
            client.notify("initialized", {})

            def open_file(path, source):
                client.notify("textDocument/didOpen", {"textDocument": {
                    "uri": path.as_uri(), "languageId": "spar", "version": 1, "text": source}})
                return client.diagnostics(path.as_uri(), 1)

            diagnostics = open_file(plain, PLAIN)
            assert codes(diagnostics).count("SPAR-L1001") == 1, diagnostics
            assert codes(diagnostics).count("SPAR-L1008") == 1, diagnostics
            unused = next(item for item in diagnostics if item.get("code") == "SPAR-L1001")
            mutable = next(item for item in diagnostics if item.get("code") == "SPAR-L1008")
            assert unused["severity"] == 1 and mutable["severity"] == 2, diagnostics
            assert "A local binding is never read." in unused["message"], unused
            assert "A mutable binding is never mutated." in mutable["message"], mutable

            action_params = {"textDocument": {"uri": plain.as_uri()},
                             "range": {"start": {"line": 0, "character": 0},
                                       "end": {"line": 5, "character": 0}},
                             "context": {"diagnostics": diagnostics}}
            actions = client.request("textDocument/codeAction", action_params) or []
            lint_fixes = [item for item in actions if item.get("title", "").startswith("Fix ")]
            assert len(lint_fixes) == 1 and lint_fixes[0]["title"] == "Fix unusedMut", lint_fixes
            edit = lint_fixes[0]["edit"]["changes"][plain.as_uri()][0]
            assert edit["newText"] == "", edit
            assert edit["range"]["start"] == position(PLAIN, "mut "), edit
            assert edit["range"]["end"] == position(PLAIN, "mut ", True), edit

            client.notify("textDocument/didChange", {"textDocument": {
                "uri": plain.as_uri(), "version": 2}, "contentChanges": [{"text": CLEAN}]})
            clean_diagnostics = client.diagnostics(plain.as_uri(), 2)
            assert not any(str(code).startswith("SPAR-L") for code in codes(clean_diagnostics)), clean_diagnostics
            action_params["context"]["diagnostics"] = clean_diagnostics
            actions = client.request("textDocument/codeAction", action_params) or []
            assert not any(item.get("title", "").startswith("Fix ") for item in actions), actions

            configured_diagnostics = open_file(configured, configured_source)
            assert codes(configured_diagnostics).count("SPAR-L1001") == 1, configured_diagnostics
            configured_lint = next(item for item in configured_diagnostics if item.get("code") == "SPAR-L1001")
            assert configured_lint["severity"] == 2, configured_lint

            open_file(manifest, MANIFEST)
            client.notify("textDocument/didChange", {"textDocument": {
                "uri": manifest.as_uri(), "version": 2},
                "contentChanges": [{"text": MANIFEST_COMPLETION}]})
            client.diagnostics(manifest.as_uri(), 2)
            completion = client.request("textDocument/completion", {
                "textDocument": {"uri": manifest.as_uri()},
                "position": position(MANIFEST_COMPLETION, "            ", True)})
            assert {"unusedVariable", "unusedMut"} <= labels(completion or []), completion
            client.notify("textDocument/didChange", {"textDocument": {
                "uri": manifest.as_uri(), "version": 3},
                "contentChanges": [{"text": MANIFEST_GROUP_COMPLETION}]})
            client.diagnostics(manifest.as_uri(), 3)
            completion = client.request("textDocument/completion", {
                "textDocument": {"uri": manifest.as_uri()},
                "position": position(MANIFEST_GROUP_COMPLETION, "        \n    };")})
            group_labels = labels(completion or [])
            assert "errors" in group_labels and "warnings" not in group_labels, group_labels
        finally:
            client.close()
    print("ok lint codes, severity, explanation, safe quick fix, refresh, and manifest policy completion")


if __name__ == "__main__":
    main()
