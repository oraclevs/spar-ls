#!/usr/bin/env python3
"""Exercise spar-ls against the current typed Sparsh configuration package."""

import json
import os
from pathlib import Path
import select
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
LS = Path(os.environ.get("SPAR_LS_BIN", ROOT / "target/debug/spar-ls")).resolve()
SPAR = Path(os.environ.get("SPAR_BIN", ROOT.parent / "spar/target/debug/spar")).resolve()
PACKAGES = Path(os.environ.get("SPARSH_PACKAGE_ROOT", ROOT.parent / "sparsh/packages")).resolve()

SOURCE = """use pkg sparsh::ShellConfig;

fn configure() -> ShellConfig {
    return ShellConfig.default();
};
"""


class LspClient:
    def __init__(self, binary, env):
        self.proc = subprocess.Popen([str(binary)], stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                     env=env)
        self.buffer = b""
        self.next_id = 1

    def send(self, message):
        body = json.dumps(message, separators=(",", ":")).encode()
        self.proc.stdin.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
        self.proc.stdin.flush()

    def receive(self, timeout=60):
        deadline = time.monotonic() + timeout
        while True:
            header_end = self.buffer.find(b"\r\n\r\n")
            if header_end >= 0:
                header = self.buffer[:header_end].decode()
                length = next((int(line.split(":", 1)[1].strip())
                               for line in header.split("\r\n")
                               if line.lower().startswith("content-length:")), None)
                if length is None:
                    raise AssertionError(f"no Content-Length: {header}")
                end = header_end + 4 + length
                if len(self.buffer) >= end:
                    body = self.buffer[header_end + 4:end]
                    self.buffer = self.buffer[end:]
                    return json.loads(body)
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not select.select([self.proc.stdout], [], [], remaining)[0]:
                raise TimeoutError("spar-ls did not respond")
            chunk = os.read(self.proc.stdout.fileno(), 65536)
            if not chunk:
                raise RuntimeError("spar-ls exited before replying")
            self.buffer += chunk

    def request(self, method, params):
        request_id = self.next_id
        self.next_id += 1
        self.send({"jsonrpc": "2.0", "id": request_id, "method": method, "params": params})
        while True:
            response = self.receive()
            if response.get("id") == request_id:
                if "error" in response:
                    raise AssertionError(f"{method}: {response['error']}")
                return response.get("result")

    def notify(self, method, params):
        self.send({"jsonrpc": "2.0", "method": method, "params": params})

    def diagnostics(self, uri, version):
        while True:
            message = self.receive()
            if message.get("method") == "textDocument/publishDiagnostics":
                params = message["params"]
                if params.get("uri") == uri and params.get("version") == version:
                    return params["diagnostics"]

    def close(self):
        self.proc.terminate()
        try:
            self.proc.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.communicate()


def position(source, marker, after=False):
    at = source.index(marker) + (len(marker) if after else 0)
    before = source[:at]
    return {"line": before.count("\n"), "character": len(before.rsplit("\n", 1)[-1])}


def labels(result):
    items = result if isinstance(result, list) else result.get("items", [])
    return {item["label"]: item for item in items}


def main():
    package = PACKAGES / "sparsh"
    if not (package / "src/lib.spar").is_file():
        sys.exit("set SPARSH_PACKAGE_ROOT to first-party packages")
    with tempfile.TemporaryDirectory(prefix="sparsh-ide-") as temporary:
        project = Path(temporary)
        manifest = f'''var sparConfig: Record = {{
    name: "sparsh-ide-probe"; version: "0.1.0"; kind: "config";
    entry: "config.spar";
    dependencies: {{ sparsh: "path:{package}"; }};
}};'''
        (project / "SparManifest.spar").write_text(manifest)
        config = project / "config.spar"
        config.write_text(SOURCE)
        env = dict(os.environ, HOME=str(project / "home"),
                   XDG_CONFIG_HOME=str(project / "config"),
                   XDG_CACHE_HOME=str(project / "cache"),
                   XDG_DATA_HOME=str(project / "data"))
        installed = subprocess.run([str(SPAR), "install", "--offline"], cwd=project,
                                   env=env, capture_output=True, text=True, timeout=30)
        assert installed.returncode == 0, installed.stderr
        client = LspClient(LS, env)
        uri = config.as_uri()
        try:
            client.request("initialize", {"processId": None, "rootUri": project.as_uri(),
                                          "capabilities": {"textDocument": {
                                              "completion": {"completionItem": {"snippetSupport": True}}}}})
            client.notify("initialized", {})
            client.notify("textDocument/didOpen", {"textDocument": {
                "uri": uri, "languageId": "spar", "version": 1, "text": SOURCE}})
            initial = client.diagnostics(uri, 1)
            assert not any(item.get("severity") == 1 for item in initial), initial
            hover = client.request("textDocument/hover", {
                "textDocument": {"uri": uri}, "position": position(SOURCE, "ShellConfig", False)})
            assert hover and "ShellConfig" in str(hover), hover
            definition = client.request("textDocument/definition", {
                "textDocument": {"uri": uri}, "position": position(SOURCE, "ShellConfig", False)})
            target = definition[0] if isinstance(definition, list) else definition
            assert target and target["uri"].endswith("/sparsh/src/lib.spar"), definition

            incomplete = SOURCE + "\nfn probe() -> void { var cfg = ShellConfig. };\n"
            client.notify("textDocument/didChange", {"textDocument": {
                "uri": uri, "version": 2}, "contentChanges": [{"text": incomplete}]})
            client.diagnostics(uri, 2)
            completion = client.request("textDocument/completion", {
                "textDocument": {"uri": uri}, "position": position(incomplete, "ShellConfig.", True)})
            assert "default" in labels(completion or []), labels(completion or [])

            invalid = SOURCE + "\nfn probe() -> void { var cfg = ShellConfig(unknown: 1); };\n"
            client.notify("textDocument/didChange", {"textDocument": {
                "uri": uri, "version": 3}, "contentChanges": [{"text": invalid}]})
            diagnostics = client.diagnostics(uri, 3)
            assert any("unknown" in item["message"] for item in diagnostics), diagnostics

            formatted = 'var   text:string="😀";'
            client.notify("textDocument/didChange", {"textDocument": {
                "uri": uri, "version": 4}, "contentChanges": [{"text": formatted}]})
            assert not client.diagnostics(uri, 4)
            edits = client.request("textDocument/formatting", {
                "textDocument": {"uri": uri},
                "options": {"tabSize": 4, "insertSpaces": True}})
            assert edits and 'text: string = "😀"' in edits[0]["newText"], edits
        finally:
            client.close()
    print("ok current Sparsh package diagnostics, hover, definition, completion and formatting")


if __name__ == "__main__":
    main()
