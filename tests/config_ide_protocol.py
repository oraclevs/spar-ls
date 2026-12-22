#!/usr/bin/env python3
"""Exercise spar-ls JSON-RPC against the staged, typed Sparsh config packages.

Set SPARSH_PACKAGE_ROOT to the staged packages directory. This uses a disposable
project and HOME, then asks the real language server for editor features.
"""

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
SPARSH = Path(os.environ.get("SPARSH_BIN", ROOT.parent / "sparsh/target/debug/sparsh")).resolve()
PACKAGES = Path(os.environ.get("SPARSH_PACKAGE_ROOT", ""))

SOURCE = """use pkg sparsh::config::{ SparshConfig, PromptConfig };
use pkg sparsh::compile::{ compile };
use pkg sparsh::module::{ CacheKey };
use pkg sparshPrompts::{ promptTheme };

fn configure() -> SparshConfig {
    return SparshConfig(prompt: some<PromptConfig>(value: PromptConfig(
        theme: promptTheme(name: "lean"),
    )));
};
fn sparshConfigWire(config: SparshConfig) -> Record {
    return compile(config: config);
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
    if not (PACKAGES / "sparsh/src/config.spar").is_file():
        sys.exit("set SPARSH_PACKAGE_ROOT to staged first-party packages")
    with tempfile.TemporaryDirectory(prefix="sparsh-ide-") as temporary:
        home = Path(temporary)
        project = home / ".config/sparsh"
        project.mkdir(parents=True)
        manifest = f'''var sparConfig: Record = {{
    name: "sparsh-ide-probe"; version: "0.1.0"; kind: "config";
    entry: "config.spar";
    dependencies: {{
        sparsh: "path:{(PACKAGES / "sparsh").resolve()}";
        sparshPrompts: "path:{(PACKAGES / "sparsh-prompts").resolve()}";
    }};
}};'''
        (project / "SparManifest.spar").write_text(manifest)
        config = project / "config.spar"
        config.write_text(SOURCE)
        env = dict(os.environ, HOME=str(home), XDG_CONFIG_HOME=str(home / ".config"),
                   XDG_CACHE_HOME=str(home / ".cache"),
                   XDG_STATE_HOME=str(home / ".local/state"),
                   XDG_DATA_HOME=str(home / ".local/share"))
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
            assert not initial, f"valid config diagnostics: {initial}"
            print("ok valid typed package config has no diagnostics")

            def query(method, source, marker, after=False):
                nonlocal version
                version += 1
                client.notify("textDocument/didChange", {
                    "textDocument": {"uri": uri, "version": version},
                    "contentChanges": [{"text": source}]})
                diagnostics = client.diagnostics(uri, version)
                result = client.request(method, {"textDocument": {"uri": uri},
                                                 "position": position(source, marker, after)})
                return result, diagnostics

            version = 1
            for label, fragment, marker, expected in [
                ("type", "fn probe() -> void { var item: ", "item: ", "SparshConfig"),
                ("field", "fn probe() -> void { var cfg: SparshConfig = SparshConfig(); cfg.", "cfg.", "prompt"),
                ("enum variant", "fn probe() -> void { var key = CacheKey::", "CacheKey::", "Status"),
                ("constructor", "fn probe() -> void { var cfg = Sparsh", "cfg = Sparsh", "SparshConfig"),
                ("named argument", "fn probe() -> void { var cfg = SparshConfig(", "SparshConfig(", "prompt:"),
                ("function named argument", "fn probe() -> void { var theme = promptTheme(", "promptTheme(", "name:"),
            ]:
                source = SOURCE + "\n" + fragment
                response, _ = query("textDocument/completion", source, marker, True)
                items = labels(response or [])
                assert expected in items, f"{label}: expected {expected}, got {list(items)[:30]}"
                print(f"ok {label} completion: {expected}")

            hover, _ = query("textDocument/hover", SOURCE, "SparshConfig {", False)
            assert hover and "struct SparshConfig" in str(hover), f"type hover: {hover}"
            assert "prompt: Option<PromptConfig>" in str(hover), f"type field hover: {hover}"
            print("ok type hover")
            definition, _ = query("textDocument/definition", SOURCE, "SparshConfig {", False)
            target = definition[0] if isinstance(definition, list) else definition
            assert target and target["uri"].endswith("/sparsh/src/config.spar"), definition
            print("ok package type definition")
            hover, _ = query("textDocument/hover", SOURCE, "promptTheme(name", False)
            assert hover and "fn promptTheme(name: string) -> Option<Theme>" in str(hover), (
                f"function signature hover: {hover}")
            print("ok package function hover")
            definition, _ = query("textDocument/definition", SOURCE, "promptTheme(name", False)
            target = definition[0] if isinstance(definition, list) else definition
            assert target and target["uri"].endswith("/sparsh-prompts/src/lib.spar"), definition
            print("ok package function definition")
            bad = SOURCE + "\nfn probe() -> void { var cfg = SparshConfig(turbo: 1); };\n"
            _, errors = query("textDocument/hover", bad, "turbo", False)
            assert any("turbo" in item["message"] for item in errors), errors
            print("ok invalid named argument diagnostic")

            formatted_source = 'var   text:string="😀";'
            version += 1
            client.notify("textDocument/didChange", {
                "textDocument": {"uri": uri, "version": version},
                "contentChanges": [{"text": formatted_source}]})
            assert not client.diagnostics(uri, version)
            edits = client.request("textDocument/formatting", {
                "textDocument": {"uri": uri},
                "options": {"tabSize": 4, "insertSpaces": True}})
            assert edits and len(edits) == 1, edits
            assert edits[0]["range"]["end"] == {
                "line": 0, "character": len(formatted_source.encode("utf-16-le")) // 2}, edits
            assert 'text: string = "😀"' in edits[0]["newText"], edits
            print("ok Unicode formatting uses a UTF-16 document range")
        finally:
            client.close()

        # A fresh shell should seed a package-backed config that the editor can
        # understand without the user writing a manifest or an import first.
        seeded_home = home / "fresh-home"
        shipped = seeded_home / ".local/share/sparsh/releases/2026-11-30-2.0.0/packages"
        shipped.mkdir(parents=True)
        (shipped / "sparsh").symlink_to((PACKAGES / "sparsh").resolve(), target_is_directory=True)
        seed_env = dict(os.environ, HOME=str(seeded_home),
                        XDG_CONFIG_HOME=str(seeded_home / ".config"),
                        XDG_CACHE_HOME=str(seeded_home / ".cache"),
                        XDG_STATE_HOME=str(seeded_home / ".local/state"),
                        XDG_DATA_HOME=str(seeded_home / ".local/share"),
                        SPARSH_CONFIG_TIMEOUT_SECS="180")
        seeded = subprocess.run([str(SPARSH), "-c", "reload"], env=seed_env,
                                capture_output=True, text=True, timeout=190)
        assert seeded.returncode == 0, seeded.stderr
        seed_project = seeded_home / ".config/sparsh"
        seed_config = seed_project / "config.spar"
        seed_source = seed_config.read_text()
        assert "use pkg sparsh::config::{ SparshConfig };" in seed_source, seed_source
        assert "sparsh:" in (seed_project / "SparManifest.spar").read_text()
        seed_client = LspClient(LS, seed_env)
        seed_uri = seed_config.as_uri()
        try:
            seed_client.request("initialize", {"processId": None,
                                               "rootUri": seed_project.as_uri(),
                                               "capabilities": {}})
            seed_client.notify("initialized", {})
            seed_client.notify("textDocument/didOpen", {"textDocument": {
                "uri": seed_uri, "languageId": "spar", "version": 1,
                "text": seed_source}})
            diagnostics = seed_client.diagnostics(seed_uri, 1)
            assert not diagnostics, f"seeded config diagnostics: {diagnostics}"
            named = seed_client.request("textDocument/completion", {
                "textDocument": {"uri": seed_uri},
                "position": position(seed_source, "return SparshConfig(", True)})
            assert "history:" in labels(named or []), labels(named or [])
            field_source = seed_source + "\nfn probe() -> void { var cfg = SparshConfig(); cfg.\n};\n"
            seed_client.notify("textDocument/didChange", {
                "textDocument": {"uri": seed_uri, "version": 2},
                "contentChanges": [{"text": field_source}]})
            field_diagnostics = seed_client.diagnostics(seed_uri, 2)
            fields = seed_client.request("textDocument/completion", {
                "textDocument": {"uri": seed_uri},
                "position": position(field_source, "cfg.", True)})
            assert "prompt" in labels(fields or []), (labels(fields or []), field_diagnostics)
            print("ok freshly seeded XDG config offers typed constructor and fields")
        finally:
            seed_client.close()


if __name__ == "__main__":
    main()
