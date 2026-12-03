#!/usr/bin/env python3
"""Exercise the public sentence-cloud CLI and recover a member's original body."""

import collections
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile


def main(binary):
    binary = str(Path(binary).resolve())
    with tempfile.TemporaryDirectory(prefix="abook-theme-smoke-") as root:
        def run(*args, ok=True):
            r = subprocess.run(
                [binary, *args, "--root", root, "--json"],
                capture_output=True, text=True, encoding="utf-8", timeout=30,
            )
            assert (r.returncode == 0) == ok, (args, r.returncode, r.stdout, r.stderr)
            return json.loads(r.stdout) if ok else None

        def add(plane, title, content):
            return run("memory", "write", "--plane", plane, "--title", title,
                       "--content", content, "--read-when", "CLI fixture")["id"]

        def snapshot():
            return {p.relative_to(root): hashlib.sha256(p.read_bytes()).digest()
                    for p in Path(root).rglob("*") if p.is_file()}

        resident = add("explicit", "示例偏好", "驻留正文")
        rule = add("rules", "示例规则", "规则正文不能进入句云")
        records = {}
        topics = ("果树嫁接", "布艺刺绣", "面包发酵", "摄影构图",
                  "帆船航海", "音乐编曲", "足球训练", "玻璃烧制",
                  "账本核算", "雨水收集", "山野徒步", "轨道交通")
        for idx, topic in enumerate(topics):
            for suffix in ("准备材料", "顺序说明", "结果复盘"):
                title = f"{topic}：{suffix}"
                content = f"示例正文：{title}\n原始记录保留。"
                plane = "long_term" if idx % 2 == 0 else "episodic"
                records[add(plane, title, content)] = (title, content)
        before = snapshot()
        options = ("--algorithm", "aplusplus", "--input", "title")
        data = run("memory", "themes", *options)
        again = run("memory", "themes", *options)
        for d in (data, again):
            d["stats"].pop("elapsed_ms")
        assert data == again, "same records must produce the same themes and IDs"
        assert data["records"] == len(records)
        assert data["stats"]["content_bytes"] == 0
        assert data["clusters"], "fixture must produce at least one expandable cluster"
        counts = collections.Counter()
        for group in data["clusters"]:
            response = run("theme-members", *options, "--cluster", group["id"])
            assert response["cluster"] == group["id"] and response["clusters"] == [group]
            assert group["size"] == len(group["members"])
            for member in group["members"]:
                key = member["id"]
                counts[key] += 1
                assert member["title"] == records[key][0]
                assert "content" not in member
        assert counts and max(counts.values()) <= 3
        assert set(counts).isdisjoint(data["unclustered"])
        assert set(counts) | set(data["unclustered"]) == set(records)
        assert resident not in counts and rule not in counts
        member_id = next(iter(counts))
        membership = run("theme-members", *options, "--id", member_id)
        assert membership["id"] == member_id and membership["clusters"]
        original = run("memory", "read", "--id", member_id)
        assert original["content"] == records[member_id][1]
        run("theme-members", *options, "--cluster", "theme-000000000000", ok=False)
        run("theme-members", *options, "--cluster", data["clusters"][0]["id"],
            "--id", member_id, ok=False)
        assert snapshot() == before, "read-only theme commands changed the fixture"
        print(f"theme CLI round-trip: {len(records)} records, {len(data['clusters'])} groups, original body recovered")


if __name__ == "__main__":
    main(sys.argv[1])
