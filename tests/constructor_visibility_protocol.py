#!/usr/bin/env python3
"""Check designated constructor signatures and privacy through real LSP requests."""

import os
from pathlib import Path
import tempfile

from config_ide_protocol import LspClient, LS, position


PROVIDER = """export struct Gadget { private value: int; };
impl Gadget {
    #[constructor]
    export fn create(mut self, input: int) -> void { self.value = input; };
};
export struct Account { id: int; private secret: int; };
impl Account {
    #[constructor]
    fn initialize(mut self, token: int) -> void {
        self.id = token;
        self.secret = token;
    };
};
var own = Gadget(input: 3);
"""

CONSUMER = """use mod provider as p;
var gadget = p::Gadget(input: 5);
"""

PRIVATE_CALL = """use mod provider as p;
export fn main() -> int { var account = p::Account(token: 7); return 0; };
"""


def items(response):
    return response if isinstance(response, list) else response.get("items", [])


def main():
    with tempfile.TemporaryDirectory(prefix="spar-constructor-visibility-") as temporary:
        directory = Path(temporary)
        provider = directory / "provider.spar"
        consumer = directory / "consumer.spar"
        provider.write_text(PROVIDER)
        consumer.write_text(CONSUMER)
        client = LspClient(LS, os.environ.copy())
        try:
            client.request("initialize", {"processId": None, "rootUri": directory.as_uri(),
                                          "capabilities": {"textDocument": {
                                              "completion": {"completionItem": {"snippetSupport": True}}}}})
            client.notify("initialized", {})

            def open_file(path, source):
                client.notify("textDocument/didOpen", {"textDocument": {
                    "uri": path.as_uri(), "languageId": "spar", "version": 1, "text": source}})
                return client.diagnostics(path.as_uri(), 1)

            def request(method, path, source, marker):
                return client.request(method, {"textDocument": {"uri": path.as_uri()},
                                               "position": position(source, marker, True)})

            provider_diagnostics = open_file(provider, PROVIDER)
            assert not any(item.get("severity") == 1 for item in provider_diagnostics), provider_diagnostics
            consumer_diagnostics = open_file(consumer, CONSUMER)
            assert not any(item.get("severity") == 1 for item in consumer_diagnostics), consumer_diagnostics

            for path, source, marker in ((provider, PROVIDER, "Gadget("),
                                         (consumer, CONSUMER, "p::Gadget(")):
                labels = {item["label"] for item in items(request("textDocument/completion", path, source, marker))}
                assert "input:" in labels and "value:" not in labels, labels
                help_result = request("textDocument/signatureHelp", path, source, marker)
                assert help_result and help_result["signatures"], help_result
                signature = help_result["signatures"][0]["label"]
                assert "input: int" in signature and "value:" not in signature, signature

            namespace = items(request("textDocument/completion", consumer, CONSUMER, "p::"))
            gadget_item = next(item for item in namespace if item["label"] == "Gadget")
            assert gadget_item["kind"] == 4, gadget_item  # CompletionItemKind.CONSTRUCTOR
            assert "input: int" in gadget_item["detail"], gadget_item
            assert "input:" in gadget_item["insertText"], gadget_item
            assert "value:" not in gadget_item["insertText"], gadget_item

            client.notify("textDocument/didChange", {"textDocument": {
                "uri": consumer.as_uri(), "version": 2}, "contentChanges": [{"text": PRIVATE_CALL}]})
            errors = client.diagnostics(consumer.as_uri(), 2)
            assert any("private" in diagnostic["message"] for diagnostic in errors), errors
            private_completion = items(request("textDocument/completion", consumer, PRIVATE_CALL, "p::Account("))
            assert "token:" not in {item["label"] for item in private_completion}, private_completion
            assert request("textDocument/signatureHelp", consumer, PRIVATE_CALL, "p::Account(") is None
        finally:
            client.close()
    print("ok designated constructor parameters, namespaced completion/signature, and private constructor isolation")


if __name__ == "__main__":
    main()
