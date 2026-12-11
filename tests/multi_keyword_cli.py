"""Multi-keyword memory search: partial matches, punctuation and stable ranking."""
import json
from pathlib import Path
import subprocess
import tempfile

binary = Path(__file__).resolve().parent.parent / "target" / "debug" / "abook"
# Allow an explicit release/debug binary in CI.
import sys
if len(sys.argv) > 1:
    binary = Path(sys.argv[1]).resolve()

with tempfile.TemporaryDirectory(prefix="abook-multi-keyword-") as tmp:
    root = Path(tmp) / "library"

    def call(*args, code=0, stdin=None):
        p = subprocess.run([str(binary), *args, "--root", str(root), "--json"], text=True, input=stdin, capture_output=True)
        assert p.returncode == code, (args, p.returncode, p.stdout, p.stderr)
        return json.loads(p.stdout)

    call("memory", "init")
    records = [
        ("only-index", "索引记录", "索引相关内容"),
        ("only-recall", "召回记录", "召回相关内容"),
        ("both", "索引 召回", "索引 召回的联合记录"),
        ("apk", "索引 APK", "处理中英混排关键词"),
        ("noise", "无关记录", "其他内容"),
    ]
    ids = {}
    for ident, title, body in records:
        ids[ident] = call("memory", "write", "--plane", "explicit", "--title", title, "--content", body)["id"]

    def search(query, command="search"):
        return call("memory", command, "--query", query, "--per-page", "20")

    for query in ("索引 召回", "索引，召回", "索引；召回", "索引/召回", "索引＋召回"):
        result = search(query)
        got = [x["id"] for x in result["items"]]
        assert result["total"] >= 3, (query, result)
        assert got[0] == ids["both"], (query, got)
        assert ids["only-index"] in got and ids["only-recall"] in got, (query, got)
        assert ids["noise"] not in got, (query, got)

    # Fullwidth Latin and a missing context keyword must not erase the useful term.
    half = search("索引 APK")
    full = search("索引 ＡＰＫ")
    assert [x["id"] for x in half["items"]] == [x["id"] for x in full["items"]]
    subset = search("索引 不存在的上下文词")
    assert subset["total"] >= 3
    assert subset["items"][0]["id"] in {ids["only-index"], ids["both"], ids["apk"]}

    # Recall is the same structured search contract, not a separate strict-AND trap.
    recalled = search("索引 召回", command="recall")
    assert recalled["total"] >= 3 and recalled["items"][0]["id"] == ids["both"]

    # Dedicated vault search may inspect body text, but ordinary memory search may not.
    call("vault", "put", "multi-key", "--purpose", "关键词回归", "--stdin", stdin="索引 召回 vaultbodyonlymarker")
    vault_partial = call("vault", "search", "--stdin", stdin="索引 缺失上下文")
    assert vault_partial["total"] == 1 and vault_partial["items"][0]["ident"] == "multi-key"
    assert vault_partial["items"][0]["body"] == "索引 召回 vaultbodyonlymarker"
    vault_meta = call("vault", "search", "--stdin", "--metadata-only", stdin="索引 缺失上下文")
    assert vault_meta["total"] == 1 and "body" not in vault_meta["items"][0]
    assert call("memory", "search", "--query", "vaultbodyonlymarker")["total"] == 0

print("multi-keyword search: partial matches, punctuation, normalization, vault boundary and ranking OK")
