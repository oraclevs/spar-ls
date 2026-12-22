#!/usr/bin/env python3
"""Check compiler visibility through real LSP requests across a module boundary."""

import os
from pathlib import Path
import tempfile

from config_ide_protocol import LspClient, LS, position


PROVIDER = """fn helper() -> int { return 4; };
export fn publicValue() -> int { return helper() + 1; };
export struct Account { private balance: int; owner: string; };
impl Account {
    fn double(self) -> int { return self.balance * 2; };
    export fn read(self) -> int { return self.double(); };
};
export fn make() -> Account { return Account(balance: 7, owner: "A"); };
"""

CONSUMER = """use mod provider as p;
fn main() -> int {
    var account = p::make();
    return account.read() + p::publicValue();
};
"""

SELECTIVE = """use mod provider::{Account, make};
fn main() -> int { var account: Account = make(); return account.read(); };
"""


def labels(response):
    items = response if isinstance(response, list) else response.get("items", [])
    return {item["label"] for item in items}


def main():
    with tempfile.TemporaryDirectory(prefix="spar-visibility-ide-") as temporary:
        directory = Path(temporary)
        provider = directory / "provider.spar"
        consumer = directory / "consumer.spar"
        selective = directory / "selective.spar"
        provider.write_text(PROVIDER)
        consumer.write_text(CONSUMER)
        selective.write_text(SELECTIVE)
        client = LspClient(LS, os.environ.copy())
        try:
            client.request("initialize", {"processId": None, "rootUri": directory.as_uri(),
                                          "capabilities": {"textDocument": {
                                              "completion": {"completionItem": {"snippetSupport": True}}}}})
            client.notify("initialized", {})
            for path, source in ((provider, PROVIDER), (consumer, CONSUMER), (selective, SELECTIVE)):
                client.notify("textDocument/didOpen", {"textDocument": {
                    "uri": path.as_uri(), "languageId": "spar", "version": 1, "text": source}})
                diagnostics = client.diagnostics(path.as_uri(), 1)
                assert not diagnostics, (path, diagnostics)

            def request(method, path, source, marker, after=False):
                return client.request(method, {"textDocument": {"uri": path.as_uri()},
                                               "position": position(source, marker, after)})

            namespace = labels(request("textDocument/completion", consumer, CONSUMER, "p::", True))
            assert {"make", "publicValue", "Account"} <= namespace, namespace
            assert "helper" not in namespace, namespace
            member = labels(request("textDocument/completion", consumer, CONSUMER, "account.", True))
            assert "read" in member and "double" not in member and "balance" not in member, member
            local = labels(request("textDocument/completion", provider, PROVIDER, "self.", True))
            assert {"balance", "owner", "double", "read"} <= local, local

            local_hover = request("textDocument/hover", provider, PROVIDER, "balance *")
            assert local_hover and "balance" in str(local_hover), local_hover
            local_definition = request("textDocument/definition", provider, PROVIDER, "double();")
            assert local_definition and local_definition["uri"] == provider.as_uri(), local_definition
            field_definition = request("textDocument/definition", provider, PROVIDER, "balance *")
            assert field_definition and field_definition["uri"] == provider.as_uri(), field_definition
            local_rename = request("textDocument/prepareRename", provider, PROVIDER, "double();")
            assert local_rename, local_rename
            rename_edits = client.request("textDocument/rename", {
                "textDocument": {"uri": provider.as_uri()},
                "position": position(PROVIDER, "double();"),
                "newName": "triple",
            })
            assert rename_edits and provider.as_uri() in rename_edits.get("changes", {}), rename_edits
            assert len(rename_edits["changes"][provider.as_uri()]) >= 2, rename_edits
            assert consumer.as_uri() not in rename_edits["changes"], rename_edits

            exported_definition = request("textDocument/definition", consumer, CONSUMER, "publicValue();")
            assert exported_definition and exported_definition["uri"] == provider.as_uri(), exported_definition
            exported_hover = request("textDocument/hover", consumer, CONSUMER, "publicValue();")
            assert exported_hover and "publicValue" in str(exported_hover), exported_hover
            alias_hover = request("textDocument/hover", consumer, CONSUMER, "p;")
            assert alias_hover and "publicValue" in str(alias_hover), alias_hover
            assert "helper" not in str(alias_hover) and "balance" not in str(alias_hover), alias_hover
            selective_members = labels(request("textDocument/completion", selective, SELECTIVE, "account.", True))
            assert "read" in selective_members and "double" not in selective_members and "balance" not in selective_members, selective_members
            hidden_import = "use mod provider::helper; fn main() -> int { return helper(); };\n"
            client.notify("textDocument/didChange", {"textDocument": {"uri": selective.as_uri(), "version": 2},
                                                     "contentChanges": [{"text": hidden_import}]})
            hidden_diagnostics = client.diagnostics(selective.as_uri(), 2)
            assert any("helper" in item["message"] for item in hidden_diagnostics), hidden_diagnostics
            assert request("textDocument/hover", selective, hidden_import, "helper;") is None
            assert request("textDocument/definition", selective, hidden_import, "helper;") is None
            assert request("textDocument/prepareRename", selective, hidden_import, "helper;") is None
            exported_edits = client.request("textDocument/rename", {
                "textDocument": {"uri": consumer.as_uri()},
                "position": position(CONSUMER, "publicValue();"),
                "newName": "publishedValue",
            })
            assert exported_edits and provider.as_uri() in exported_edits.get("changes", {}), exported_edits
            assert consumer.as_uri() in exported_edits["changes"], exported_edits

            for version, (expression, marker, name) in enumerate((
                ("p::helper()", "helper()", "helper"),
                ("account.double()", "double()", "double"),
                ("account.balance", "balance;", "balance"),
            ), start=2):
                invalid = CONSUMER + f"fn invalid() -> int {{ var account = p::make(); return {expression}; }};\n"
                client.notify("textDocument/didChange", {"textDocument": {"uri": consumer.as_uri(), "version": version},
                                                         "contentChanges": [{"text": invalid}]})
                errors = client.diagnostics(consumer.as_uri(), version)
                assert errors and any(name in item["message"] for item in errors), (name, errors)
                assert request("textDocument/hover", consumer, invalid, marker) is None, marker
                assert request("textDocument/definition", consumer, invalid, marker) is None, marker
                assert request("textDocument/prepareRename", consumer, invalid, marker) is None, marker
        finally:
            client.close()
    print("ok visibility diagnostics, completion, hover, definition, and rename")


if __name__ == "__main__":
    main()
