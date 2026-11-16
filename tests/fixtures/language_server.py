"""A tiny language server for tests: stdio, LSP framing, whole-word "semantics".

A line containing BUG is an error. A name is defined where `def name` stands. References are
whole-word uses of the name, except in comments, which is what text search cannot tell apart.
FAKE_LSP_PULL=1 answers textDocument/diagnostic instead of publishing.
"""

import json
import os
import re
import sys
from pathlib import Path
from urllib.parse import unquote, urlparse
from urllib.request import url2pathname

documents = {}
root = None
PULL = os.environ.get("FAKE_LSP_PULL") == "1"


def read():
    length = 0
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        line = line.strip()
        if not line:
            break
        name, _, value = line.partition(b":")
        if name.lower() == b"content-length":
            length = int(value)
    return json.loads(sys.stdin.buffer.read(length))


def send(message):
    body = json.dumps(message).encode("utf-8")
    sys.stdout.buffer.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
    sys.stdout.buffer.flush()


def path_of(uri):
    return Path(url2pathname(unquote(urlparse(uri).path)))


def text_of(path):
    uri = path.resolve().as_uri()
    return documents[uri] if uri in documents else path.read_text(encoding="utf-8")


def diagnose(text):
    return [{"range": {"start": {"line": number, "character": row.index("BUG")},
                       "end": {"line": number, "character": row.index("BUG") + 3}},
             "severity": 1, "code": "fake-bug", "message": "BUG  found\nhere", "source": "fake"}
            for number, row in enumerate(text.split("\n")) if "BUG" in row]


def word_at(text, position):
    row = text.split("\n")[position["line"]]
    for match in re.finditer(r"[A-Za-z_]\w*", row):
        if match.start() <= position["character"] <= match.end():
            return match.group(0)
    return ""


def uses(name, definitions_only=False):
    found = []
    for path in sorted(root.rglob("*.fake")):
        for number, row in enumerate(text_of(path).split("\n")):
            code = row.split("#", 1)[0]
            pattern = rf"\bdef {re.escape(name)}\b" if definitions_only else rf"\b{re.escape(name)}\b"
            for match in re.finditer(pattern, code):
                start = match.end() - len(name)
                found.append({"uri": path.resolve().as_uri(),
                              "range": {"start": {"line": number, "character": start},
                                        "end": {"line": number, "character": start + len(name)}}})
    return found


while True:
    message = read()
    if message is None:
        break
    method, params, number = message.get("method"), message.get("params") or {}, message.get("id")
    if method == "initialize":
        root = path_of(params["rootUri"])
        capabilities = {"textDocumentSync": 1, "hoverProvider": True, "definitionProvider": True,
                        "referencesProvider": True}
        if PULL:
            capabilities["diagnosticProvider"] = {"interFileDependencies": False, "workspaceDiagnostics": False}
        # Ask the client something first: a client that ignores server requests would hang here.
        send({"jsonrpc": "2.0", "id": "cfg-1", "method": "workspace/configuration", "params": {"items": [{}]}})
        send({"jsonrpc": "2.0", "id": number, "result": {"capabilities": capabilities}})
    elif method in ("textDocument/didOpen", "textDocument/didChange"):
        document = params["textDocument"]
        text = document["text"] if "text" in document else params["contentChanges"][-1]["text"]
        documents[path_of(document["uri"]).resolve().as_uri()] = text
        if not PULL:
            send({"jsonrpc": "2.0", "method": "textDocument/publishDiagnostics",
                  "params": {"uri": document["uri"], "diagnostics": diagnose(text)}})
    elif method == "textDocument/didClose":
        documents.pop(path_of(params["textDocument"]["uri"]).resolve().as_uri(), None)
    elif method == "textDocument/diagnostic":
        send({"jsonrpc": "2.0", "id": number,
              "result": {"kind": "full", "items": diagnose(text_of(path_of(params["textDocument"]["uri"])))}})
    elif method == "textDocument/references":
        name = word_at(text_of(path_of(params["textDocument"]["uri"])), params["position"])
        send({"jsonrpc": "2.0", "id": number, "result": uses(name)})
    elif method == "textDocument/definition":
        name = word_at(text_of(path_of(params["textDocument"]["uri"])), params["position"])
        send({"jsonrpc": "2.0", "id": number, "result": uses(name, definitions_only=True)})
    elif method == "textDocument/hover":
        name = word_at(text_of(path_of(params["textDocument"]["uri"])), params["position"])
        result = {"contents": {"kind": "plaintext", "value": f"function {name}() -> fake"}} if name else None
        send({"jsonrpc": "2.0", "id": number, "result": result})
    elif method == "shutdown":
        send({"jsonrpc": "2.0", "id": number, "result": None})
    elif method == "exit":
        break
    elif number is not None and method is not None:
        send({"jsonrpc": "2.0", "id": number, "error": {"code": -32601, "message": "not supported"}})
