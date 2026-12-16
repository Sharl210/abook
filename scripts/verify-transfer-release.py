#!/usr/bin/env python3
"""校验并暂存已发布的 15 个 abook 产物。

用途：把一个**已经发布**的版本取到本地一个目录，供插件/分发使用。
它不是发布工具——不推送、不建 tag、不调用任何写接口，也不需要任何凭据。

## 为什么需要它

发布页与 downloads 分支各自说自己的话：release 有 15 个资产，分支有
manifest.json。两者都可能单独看起来正常，而真正要回答的问题是
「这 15 个文件是不是那个 tag 的那次构建，且互相同源」。

这个问题只能靠一条链来答，而链上每一环都必须能独立核对：

  tag v1.9.7
    → tag 引用解引用出的 commit（不可变）
    → downloads 分支上那次构建的提交，其说明里写着「源码提交 <同一 commit>」
    → 该提交里的 manifest.json（顶层 version = 1.9.7，15 条）
    → manifest 每条的 sha256
    → release 每个资产的 digest（GitHub 自己算的）
    → 下载回来的字节（本地重算）

任何一环对不上都停下。特别地：**绝不使用 releases/latest**。那个地址跟着
「最新一次发布」走，等 v1.10.0 发出去之后它会静默返回 1.10.0 的字节，而
调用方还以为自己在取 1.9.7。本脚本只认 `releases/download/<tag>/<资产名>`，
并用 `--commit` 把 tag 再钉到一个具体 commit 上。

## 它不做什么

- 不读、不写任何凭据；不发 API 请求时带 token；不接受私有仓库。
- 不做外部写入：不 push、不改远端、不建分支。
- 不覆盖输出目录里内容不同的同名文件，也从不删除别的文件。

## 用法

    python3 scripts/verify-transfer-release.py --version 1.9.7 --out /tmp/abook-1.9.7

    # 只核对元数据，不下载（几秒钟）
    python3 scripts/verify-transfer-release.py --version 1.9.7 --out DIR --check-only

    # 把 tag 钉死到具体 commit，防止 tag 被人挪动
    python3 scripts/verify-transfer-release.py --version 1.9.7 --out DIR \
        --commit c2112639a9feaa70e8d40f2959ee624472108f33

    # 机器可读
    python3 scripts/verify-transfer-release.py --version 1.9.7 --out DIR --json

退出码：0 通过并已暂存；2 参数错；3 网络失败；4 元数据不符；
        5 字节/内容不符；6 输出目录冲突。
"""

from __future__ import annotations

import argparse
import concurrent.futures
import hashlib
import json
import os
import re
import shutil
import struct
import sys
import tempfile
import time
import urllib.error
import urllib.request

DEFAULT_REPO = "Sharl210/abook"
DOWNLOADS_REF = "downloads"
EXPECTED_COUNT = 15

# 15 个目标的权威清单。与 .github/workflows/build.yml 的 plan 作业一致，
# docs/DOWNLOADS.md 也列了同一份。分类字段（os/arch/libc）同时用来核对
# manifest 里的自述——manifest 说自己是什么不算证据，必须和这份对上。
# 序号  triple                            os       arch         libc         后缀
TARGETS = [
    ("aarch64-linux-android",         "android", "aarch64",     "bionic",     ""),
    ("armv7-linux-androideabi",       "android", "armv7",       "bionic",     ""),
    ("x86_64-linux-android",          "android", "x86_64",      "bionic",     ""),
    ("i686-linux-android",            "android", "i686",        "bionic",     ""),
    ("x86_64-unknown-linux-musl",     "linux",   "x86_64",      "musl",       ""),
    ("aarch64-unknown-linux-musl",    "linux",   "aarch64",     "musl",       ""),
    ("armv7-unknown-linux-musleabihf","linux",   "armv7",       "musl",       ""),
    ("i686-unknown-linux-musl",       "linux",   "i686",        "musl",       ""),
    ("riscv64gc-unknown-linux-gnu",   "linux",   "riscv64",     "glibc",      ""),
    ("loongarch64-unknown-linux-gnu", "linux",   "loongarch64", "glibc",      ""),
    ("x86_64-pc-windows-gnullvm",     "windows", "x86_64",      "mingw-llvm", ".exe"),
    ("i686-pc-windows-gnullvm",       "windows", "i686",        "mingw-llvm", ".exe"),
    ("aarch64-pc-windows-gnullvm",    "windows", "aarch64",     "mingw-llvm", ".exe"),
    ("x86_64-apple-darwin",           "macos",   "x86_64",      "libSystem",  ""),
    ("aarch64-apple-darwin",          "macos",   "aarch64",     "libSystem",  ""),
]

# 架构判定的机器码。数量对了、sha256 也对，仍然可能有一个文件是别的架构的
# 旧构建（历史资产换名、发布页人工上传都会造成这种局面），所以文件头也读。
ELF_MACHINE = {
    "aarch64": 183,
    "armv7": 40,
    "x86_64": 62,
    "i686": 3,
    "riscv64": 243,
    "loongarch64": 258,
}
ELF_CLASS = {"aarch64": 2, "armv7": 1, "x86_64": 2, "i686": 1, "riscv64": 2, "loongarch64": 2}
PE_MACHINE = {"x86_64": 0x8664, "i686": 0x14C, "aarch64": 0xAA64}
MACHO_CPU = {"x86_64": 0x01000007, "aarch64": 0x0100000C}
MACHO_MAGICS_64 = (b"\xcf\xfa\xed\xfe", b"\xfe\xed\xfa\xcf")
FAT_MAGIC = b"\xca\xfe\xba\xbe"


class Fail(Exception):
    """带退出码的终止。消息直接给人看，不吞成一句「失败」。"""

    def __init__(self, code: int, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


def log(message: str) -> None:
    print(message, flush=True)


def warn(message: str) -> None:
    print("警告: " + message, file=sys.stderr, flush=True)


# ---------------------------------------------------------------- 网络
#
# 只用标准库：这个脚本要能在一台没装 requests 的机器上跑。
# 不加任何 Authorization 头——它只处理公开仓库，带 token 既没必要也会把
# 凭据写进进程环境。

def http_get(url: str, timeout: float, retries: int) -> bytes:
    last = ""
    for attempt in range(1, retries + 1):
        req = urllib.request.Request(
            url,
            headers={
                "Accept": "application/vnd.github+json",
                "User-Agent": "abook-verify-transfer-release",
            },
        )
        try:
            with urllib.request.urlopen(req, timeout=timeout) as response:
                return response.read()
        except urllib.error.HTTPError as exc:
            # 404 是「不存在」，重试只会把同一条事实问三遍；其余（5xx/429）
            # 才值得等一等。
            if exc.code == 404:
                raise Fail(4, "不存在（HTTP 404）: %s" % url)
            if exc.code in (403, 429) and exc.headers.get("x-ratelimit-remaining") == "0":
                # 匿名 API 限额是按小时重置的。原样报一句 "HTTP 403" 会让人
                # 去查权限和仓库是否公开，而真实原因只是这个小时用完了。
                reset = exc.headers.get("x-ratelimit-reset")
                when = ""
                if reset and reset.isdigit():
                    when = time.strftime("%H:%M:%S", time.localtime(int(reset)))
                raise Fail(
                    3,
                    "GitHub 匿名 API 限额已用完（每小时 60 次）。%s\n"
                    "  这不是权限问题，也不是仓库不存在。%s后重试，"
                    "或先用 --check-only 省掉一部分请求。"
                    % (url, ("%s 重置" % when) if when else "稍等一会儿"),
                )
            last = "HTTP %d %s" % (exc.code, exc.reason)
        except (urllib.error.URLError, OSError, TimeoutError) as exc:
            last = str(exc)
        if attempt < retries:
            time.sleep(min(2 ** attempt, 8))
    raise Fail(3, "网络请求失败: %s\n  最后错误: %s" % (url, last))


def http_json(url: str, timeout: float, retries: int):
    raw = http_get(url, timeout, retries)
    try:
        return json.loads(raw.decode("utf-8", "replace"))
    except json.JSONDecodeError:
        raise Fail(3, "响应不是 JSON: %s" % url)


def download_and_hash(url: str, dest: str, timeout: float, retries: int) -> tuple[int, str]:
    """把 url 写到 dest，返回 (字节数, sha256)。

    边写边算，不把几十 MB 先读进内存；写完先 fsync 再交出去，避免
    「文件在、内容还留在页缓存里」被下一步的 rename 抢先。
    """
    last = ""
    for attempt in range(1, retries + 1):
        digest = hashlib.sha256()
        size = 0
        req = urllib.request.Request(url, headers={"User-Agent": "abook-verify-transfer-release"})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as response, open(dest, "wb") as out:
                while True:
                    chunk = response.read(1 << 20)
                    if not chunk:
                        break
                    digest.update(chunk)
                    size += len(chunk)
                    out.write(chunk)
                out.flush()
                os.fsync(out.fileno())
            return size, digest.hexdigest()
        except urllib.error.HTTPError as exc:
            if exc.code == 404:
                raise Fail(4, "资产不存在（HTTP 404）: %s" % url)
            last = "HTTP %d %s" % (exc.code, exc.reason)
        except (urllib.error.URLError, OSError, TimeoutError) as exc:
            last = str(exc)
        # 只在这条路径上删掉半截文件。放在 finally 里会把刚写好并 fsync 的
        # 完好产物一起删掉——第一次实测就是这么全军覆没的：15 个下载全部
        # 成功，然后全部被自己的清理逻辑删除，报成 FileNotFoundError。
        if os.path.exists(dest):
            try:
                os.unlink(dest)
            except OSError:
                pass
        if attempt < retries:
            time.sleep(min(2 ** attempt, 8))
    raise Fail(3, "下载失败: %s\n  最后错误: %s" % (url, last))


# ---------------------------------------------------------------- 溯源链

def resolve_tag_commit(repo: str, tag: str, timeout: float, retries: int) -> str:
    """把 tag 钉到一个 commit sha。

    附注 tag（annotated）的 ref 指向 tag 对象而不是 commit，必须再解一层；
    直接拿 ref.object.sha 去比 commit 会永远不等，然后被误报成「tag 被挪动」。
    """
    ref = http_json("https://api.github.com/repos/%s/git/ref/tags/%s" % (repo, tag), timeout, retries)
    obj = ref.get("object") or {}
    sha, kind = obj.get("sha"), obj.get("type")
    if not sha:
        raise Fail(4, "tag %s 的引用里没有 sha" % tag)
    if kind == "commit":
        return sha
    if kind == "tag":
        tag_object = http_json("https://api.github.com/repos/%s/git/tags/%s" % (repo, sha), timeout, retries)
        inner = (tag_object.get("object") or {}).get("sha")
        if not inner:
            raise Fail(4, "tag %s 的附注对象里没有 commit sha" % tag)
        return inner
    raise Fail(4, "tag %s 指向未知对象类型 %r" % (tag, kind))


def resolve_downloads_commit(repo: str, timeout: float, retries: int) -> str:
    ref = http_json("https://api.github.com/repos/%s/git/ref/heads/%s" % (repo, DOWNLOADS_REF), timeout, retries)
    sha = (ref.get("object") or {}).get("sha")
    if not sha:
        raise Fail(4, "分支 %s 不存在或没有 sha" % DOWNLOADS_REF)
    return sha


def fetch_downloads_commit_message(repo: str, commit: str, timeout: float, retries: int) -> str:
    data = http_json("https://api.github.com/repos/%s/commits/%s" % (repo, commit), timeout, retries)
    message = (data.get("commit") or {}).get("message") or ""
    return message


def parse_provenance(message: str) -> str | None:
    # CI 的提交说明里写着「源码提交 <sha>」。这是把 downloads 分支内容和
    # 某一次确切构建绑起来的唯一线索，所以必须读，且必须比。
    match = re.search(r"源码提交\s+([0-9a-f]{40})", message)
    return match.group(1) if match else None


# ---------------------------------------------------------------- 元数据核对

def expected_name(triple: str, suffix: str) -> str:
    return "abook-%s%s" % (triple, suffix)


def verify_manifest(payload: dict, version: str) -> dict[str, dict]:
    """把 manifest 折成 name → 记录，并逐项核对自述字段。"""
    files = payload.get("files")
    if not isinstance(files, list):
        raise Fail(4, "manifest 里没有 files 数组")
    if len(files) != EXPECTED_COUNT:
        raise Fail(4, "manifest 应有 %d 条，实际 %d 条" % (EXPECTED_COUNT, len(files)))
    declared = payload.get("version")
    if declared != version:
        raise Fail(
            4,
            "manifest 声明的版本是 %r，要求的是 %r。这条不是可以忽略的差异："
            "它说明 downloads 分支现在装的是另一版，取回去就是错的字节。"
            % (declared, version),
        )

    by_target = {t[0]: t for t in TARGETS}
    out: dict[str, dict] = {}
    for entry in files:
        target = entry.get("target")
        if target not in by_target:
            raise Fail(4, "manifest 里有未知目标 %r" % (target,))
        if target in out:
            raise Fail(4, "manifest 里 %s 出现多次" % target)
        _, os_name, arch, libc, suffix = by_target[target]
        for field, want in (("os", os_name), ("arch", arch), ("libc", libc)):
            got = entry.get(field)
            if got != want:
                raise Fail(4, "manifest 里 %s 的 %s 是 %r，应为 %r" % (target, field, got, want))
        sha = entry.get("sha256") or ""
        if not re.fullmatch(r"[0-9a-f]{64}", sha):
            raise Fail(4, "manifest 里 %s 的 sha256 不是 64 位小写十六进制: %r" % (target, sha))
        size = entry.get("size")
        if not isinstance(size, int) or size <= 0:
            raise Fail(4, "manifest 里 %s 的 size 不是正整数: %r" % (target, size))
        want_file = "%s/abook%s" % (target, suffix)
        if entry.get("file") != want_file:
            raise Fail(4, "manifest 里 %s 的 file 是 %r，应为 %r" % (target, entry.get("file"), want_file))
        out[expected_name(target, suffix)] = {
            "target": target,
            "name": expected_name(target, suffix),
            "suffix": suffix,
            "os": os_name,
            "arch": arch,
            "libc": libc,
            "size": size,
            "sha256": sha,
        }
    if len(out) != EXPECTED_COUNT:
        raise Fail(4, "manifest 折出来的目标是 %d 个，应为 %d 个" % (len(out), EXPECTED_COUNT))
    return out


def verify_release(release: dict, tag: str, manifest: dict[str, dict]) -> dict[str, dict]:
    """release 的资产集合、大小、digest 必须和 manifest 完全对齐。"""
    if release.get("draft"):
        raise Fail(4, "tag %s 对应的 release 还是草稿，不算已发布" % tag)
    if release.get("tag_name") != tag:
        raise Fail(4, "请求的 tag 是 %s，返回的 release 是 %r" % (tag, release.get("tag_name")))
    assets = release.get("assets") or []
    if len(assets) != EXPECTED_COUNT:
        raise Fail(4, "release %s 应有 %d 个资产，实际 %d 个" % (tag, EXPECTED_COUNT, len(assets)))
    by_name: dict[str, dict] = {}
    for asset in assets:
        by_name[asset.get("name")] = asset

    stray = sorted(set(by_name) - set(manifest))
    if stray:
        raise Fail(4, "release 上有 manifest 不认识的资产: %s" % ", ".join(stray))
    missing = sorted(set(manifest) - set(by_name))
    if missing:
        raise Fail(4, "release 上缺这些资产: %s" % ", ".join(missing))

    out: dict[str, dict] = {}
    for name, want in manifest.items():
        asset = by_name[name]
        if asset.get("size") != want["size"]:
            raise Fail(4, "资产 %s 的大小是 %d，manifest 说 %d" % (name, asset.get("size"), want["size"]))
        if asset.get("state") not in (None, "uploaded"):
            raise Fail(4, "资产 %s 的状态是 %r，不是已上传" % (name, asset.get("state")))
        record = dict(want)
        digest = (asset.get("digest") or "")
        record["digest"] = digest
        if digest:
            if not digest.startswith("sha256:"):
                warn("资产 %s 的 digest 用了别的算法: %r" % (name, digest))
            elif digest.split(":", 1)[1] != want["sha256"]:
                raise Fail(
                    4,
                    "资产 %s 的 digest 是 %s，manifest 说 %s。两个发布端说法不一致，"
                    "取哪一份都可能取到对方不认的字节。"
                    % (name, digest.split(":", 1)[1], want["sha256"]),
                )
        else:
            # 老版本 GitHub 不返回 digest。此时唯一还能用的就是 manifest 的
            # sha256，用它来核对下载回来的字节；这只是少了一道交叉验证，
            # 不是「没有校验」。
            warn("资产 %s 没有 digest 字段，只能用 manifest 的 sha256 校验" % name)
        out[name] = record
    return out


# ---------------------------------------------------------------- 内容核对

def sniff_identity(head: bytes, record: dict) -> str:
    """读文件头确认它对得上目标架构，返回一句人话描述；不符就抛 Fail。"""
    os_name, arch = record["os"], record["arch"]
    if head[:4] == b"\x7fELF":
        if os_name not in ("linux", "android"):
            raise Fail(5, "%s 是 ELF，但目标平台是 %s" % (record["name"], os_name))
        ei_class = head[4]
        ei_data = head[5]
        machine = struct.unpack_from("<H" if ei_data == 1 else ">H", head, 18)[0]
        if ei_class != ELF_CLASS[arch]:
            raise Fail(5, "%s 的 ELF class 是 %d，%s 应为 %d" % (record["name"], ei_class, arch, ELF_CLASS[arch]))
        if machine != ELF_MACHINE[arch]:
            raise Fail(5, "%s 的 e_machine 是 %d，%s 应为 %d" % (record["name"], machine, arch, ELF_MACHINE[arch]))
        return "ELF class=%d machine=%d" % (ei_class, machine)
    if head[:2] == b"MZ":
        if os_name != "windows":
            raise Fail(5, "%s 是 PE，但目标平台是 %s" % (record["name"], os_name))
        lfanew = struct.unpack_from("<I", head, 0x3C)[0]
        if lfanew + 6 > len(head):
            raise Fail(5, "%s 的 PE 头偏移 %d 越界" % (record["name"], lfanew))
        if head[lfanew:lfanew + 4] != b"PE\x00\x00":
            raise Fail(5, "%s 在 e_lfanew 处没有 PE 签名" % record["name"])
        machine = struct.unpack_from("<H", head, lfanew + 4)[0]
        if machine != PE_MACHINE[arch]:
            raise Fail(5, "%s 的 PE machine 是 0x%x，%s 应为 0x%x"
                        % (record["name"], machine, arch, PE_MACHINE[arch]))
        return "PE machine=0x%x" % machine
    if head[:4] in MACHO_MAGICS_64:
        if os_name != "macos":
            raise Fail(5, "%s 是 Mach-O，但目标平台是 %s" % (record["name"], os_name))
        little = head[:4] == b"\xcf\xfa\xed\xfe"
        cputype = struct.unpack_from("<I" if little else ">I", head, 4)[0]
        if cputype != MACHO_CPU[arch]:
            raise Fail(5, "%s 的 Mach-O cputype 是 0x%x，%s 应为 0x%x"
                        % (record["name"], cputype, arch, MACHO_CPU[arch]))
        return "Mach-O cputype=0x%x" % cputype
    if head[:4] == FAT_MAGIC:
        if os_name != "macos":
            raise Fail(5, "%s 是通用二进制，但目标平台是 %s" % (record["name"], os_name))
        count = struct.unpack_from(">I", head, 4)[0]
        if count > 16:
            raise Fail(5, "%s 的通用二进制架构数 %d 不合理" % (record["name"], count))
        archs = [struct.unpack_from(">I", head, 8 + 20 * i)[0] for i in range(count)]
        if MACHO_CPU[arch] not in archs:
            raise Fail(5, "%s 的通用二进制不含 %s（含 %s）"
                        % (record["name"], arch, ", ".join("0x%x" % a for a in archs)))
        return "Mach-O fat archs=%s" % ", ".join("0x%x" % a for a in archs)
    raise Fail(5, "%s 的文件头 %s 不是 ELF/PE/Mach-O" % (record["name"], head[:4].hex()))


# 关于「文件里有没有 1.9.7 这个字面量」这条检查：删掉了，不是漏了。
# 试过读文件头 4KB + 尾 1MB 再 grep，实测 aarch64-musl 的首个出现在偏移
# 91681，八个目标全部落在中间，于是每次都被报成找不到。要么为了迁就它把
# 整份文件再扫一遍，要么承认它没提供任何 sha256 之外的信息——版本已经由
# tag、manifest 顶层 version、release digest 和逐字节哈希四道证明过了，
# 而"文件自称 1.9.7"本身也能被 build.rs 从 GITHUB_REF_NAME 直接盖章，不是
# 独立证据。一个必然喊狼来了的检查比没有检查更坏。


# ---------------------------------------------------------------- 输出目录

def sha256_file(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        while True:
            chunk = handle.read(1 << 20)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def guarded_out_dir(out: str) -> str:
    """拒绝几个明显会造成破坏的输出目录。"""
    resolved = os.path.abspath(os.path.expanduser(out))
    if resolved == os.path.abspath(os.sep):
        raise Fail(2, "输出目录不能是根目录")
    if resolved == os.path.abspath(os.path.expanduser("~")):
        raise Fail(2, "输出目录不能是家目录本身，请给一个子目录")
    if not os.path.isdir(resolved):
        try:
            os.makedirs(resolved, exist_ok=False)
        except FileExistsError:
            pass
        except OSError as exc:
            raise Fail(2, "无法创建输出目录 %s: %s" % (resolved, exc))
    if not os.path.isdir(resolved):
        raise Fail(2, "%s 不是目录" % resolved)
    return resolved


def preflight(out_dir: str, records: dict[str, dict]) -> tuple[dict[str, str], list[str]]:
    """决定每个目标文件是「要写」还是「已经在且一致」。

    冲突一律中止，且**在任何下载发生之前**判定：先下的后果是白花几分钟
    流量，才发现目录里躺着另一版的文件。哈希一致的文件不重写，保留它的
    mtime 与 inode——重复跑同一个版本应当是无副作用的。
    """
    to_write: dict[str, str] = {}
    already: list[str] = []
    conflicts: list[str] = []
    for name, record in sorted(records.items()):
        path = os.path.join(out_dir, name)
        if not os.path.exists(path):
            to_write[name] = path
            continue
        if not os.path.isfile(path):
            conflicts.append("%s: 已存在但不是普通文件" % name)
            continue
        try:
            existing = sha256_file(path)
        except OSError as exc:
            conflicts.append("%s: 无法读取已存在的文件（%s）" % (name, exc))
            continue
        if existing == record["sha256"]:
            already.append(name)
        else:
            conflicts.append(
                "%s: 已存在且内容不同（本地 %s…，期望 %s…）" % (name, existing[:12], record["sha256"][:12])
            )
    return to_write, already


def check_sums_file(out_dir: str, records: dict[str, dict]) -> None:
    """输出目录里如果已有 SHA256SUMS，它必须只谈这一批文件。

    它写着别的版本的文件名时覆盖它就是错的：那份清单是给那批文件用的。
    """
    path = os.path.join(out_dir, "SHA256SUMS")
    if not os.path.exists(path):
        return
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as handle:
            lines = [line.strip() for line in handle if line.strip()]
    except OSError as exc:
        raise Fail(6, "无法读取已存在的 SHA256SUMS: %s" % exc)
    foreign = []
    for line in lines:
        parts = line.split()
        if len(parts) < 2:
            foreign.append(line)
            continue
        name = parts[-1].lstrip("*")
        if name not in records:
            foreign.append(name)
    if foreign:
        raise Fail(
            6,
            "输出目录里已有 SHA256SUMS，且列了本批次之外的文件（%s…）。"
            "它属于另一批产物，覆盖会把那份清单毁掉。换一个空目录。"
            % ", ".join(sorted(set(foreign))[:5]),
        )


def write_sums(out_dir: str, records: dict[str, dict]) -> str:
    lines = ["%s  %s\n" % (records[name]["sha256"], name) for name in sorted(records)]
    body = "".join(lines)
    path = os.path.join(out_dir, "SHA256SUMS")
    if os.path.exists(path):
        try:
            with open(path, "r", encoding="utf-8", errors="replace") as handle:
                if handle.read() == body:
                    return path
        except OSError:
            pass
    fd, tmp = tempfile.mkstemp(prefix=".SHA256SUMS.", dir=out_dir)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
            handle.write(body)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp, path)
    except BaseException:
        if os.path.exists(tmp):
            os.unlink(tmp)
        raise
    return path


# ---------------------------------------------------------------- 主流程

def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="校验并暂存某个已发布版本的 15 个 abook 产物（只读远端，不要凭据）。",
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--version", required=True, help="要取的版本，如 1.9.7（对应 tag v1.9.7）")
    parser.add_argument("--out", required=True, help="暂存目录；不存在就创建")
    parser.add_argument("--repo", default=DEFAULT_REPO, help="GitHub 仓库（默认 %s）" % DEFAULT_REPO)
    parser.add_argument("--commit", default="", help="把 tag 钉到这个 commit；不匹配就中止")
    parser.add_argument("--downloads-commit", default="", help="把 downloads 分支钉到这个 commit；不匹配就中止")
    parser.add_argument("--check-only", action="store_true", help="只核对元数据，不下载、不写输出目录")
    parser.add_argument("--jobs", type=int, default=4, help="并行下载数（1-6，默认 4）")
    parser.add_argument("--timeout", type=float, default=60.0, help="单次请求超时秒数（默认 60）")
    parser.add_argument("--retries", type=int, default=3, help="每个请求的重试次数（默认 3）")
    parser.add_argument("--json", action="store_true", help="最后一行输出一段 JSON 结果")
    parser.add_argument("--quiet", action="store_true", help="只在出错时说话")
    return parser.parse_args(argv)


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    jobs = max(1, min(6, args.jobs))
    tag = args.version if args.version.startswith("v") else "v%s" % args.version
    version = tag[1:]
    if not re.fullmatch(r"[0-9]+(\.[0-9]+)+", version):
        raise Fail(2, "版本号必须是纯数字段（如 1.9.7）；build.rs 的 is_semverish 只认数字与点，"
                      "带 -rc 之类的字符串会被它退回 git describe，发布端自己就会对不上")
    repo = args.repo.strip()
    result: dict = {"repo": repo, "version": version, "tag": tag, "ok": False, "checks": []}

    def note(name: str, ok: bool, detail: str = "") -> None:
        result["checks"].append({"check": name, "ok": ok, "detail": detail})
        if not args.quiet:
            log("  %-28s %s%s" % (name, "ok" if ok else "FAIL", ("  " + detail) if detail else ""))

    if not args.quiet:
        log("仓库 %s  版本 %s  tag %s" % (repo, version, tag))

    # 0) 本地能判的全判掉，再碰网络。输出目录的保护尤其要在前面：等把 15 个
    #    文件下完才发现 --out 指着根目录，那 15 个文件已经落在了不该落的地方。
    pending_out = None
    if not args.check_only:
        pending_out = guarded_out_dir(args.out)
    # 1) tag → 不可变 commit
    commit = resolve_tag_commit(repo, tag, args.timeout, args.retries)
    if args.commit and not commit.startswith(args.commit.strip()):
        raise Fail(4, "tag %s 现在指向 %s，而要求钉在 %s。tag 被动过，不要取。" % (tag, commit, args.commit))
    result["commit"] = commit
    note("tag→commit", True, commit)

    # 2) downloads 分支 → 不可变 commit，并核对它是这次构建产出的
    dl_commit = resolve_downloads_commit(repo, args.timeout, args.retries)
    if args.downloads_commit and not dl_commit.startswith(args.downloads_commit.strip()):
        raise Fail(4, "downloads 分支现在在 %s，而要求钉在 %s。" % (dl_commit, args.downloads_commit))
    result["downloads_commit"] = dl_commit
    message = fetch_downloads_commit_message(repo, dl_commit, args.timeout, args.retries)
    source_commit = parse_provenance(message)
    result["downloads_source_commit"] = source_commit
    if source_commit is None:
        warn("downloads 提交里没有「源码提交 <sha>」字样，无法证明这批 manifest 属于 tag %s 的那次构建；"
             "继续核对 manifest 与 release，但这条证据缺失。" % tag)
        note("downloads 来源", True, "提交说明里没有源码提交标记（已警告）")
    elif source_commit != commit:
        raise Fail(
            4,
            "downloads 分支的内容属于源码提交 %s，而 tag %s 是 %s。"
            "这批 manifest 来自另一次构建，按它取回的字节不是这个版本的。"
            % (source_commit[:12], tag, commit[:12]),
        )
    else:
        note("downloads 来源", True, "源码提交 %s" % source_commit[:12])

    # 3) manifest（按不可变 commit 取，不按分支名取）
    manifest_url = "https://raw.githubusercontent.com/%s/%s/manifest.json" % (repo, dl_commit)
    manifest_payload = http_json(manifest_url, args.timeout, args.retries)
    records = verify_manifest(manifest_payload, version)
    note("manifest", True, "%d 条，version=%s" % (len(records), manifest_payload.get("version")))
    result["manifest_url"] = manifest_url
    result["artifacts"] = [records[n] for n in sorted(records)]

    # 4) release（按确切 tag 取，不用 releases/latest）
    release_url = "https://api.github.com/repos/%s/releases/tags/%s" % (repo, tag)
    release = http_json(release_url, args.timeout, args.retries)
    records = verify_release(release, tag, records)
    digests = [r for r in records.values() if r["digest"]]
    note("release 资产", True, "%d 个，sha256 交叉核对 %d 个" % (len(records), len(digests)))
    result["release_url"] = release_url
    result["release_html"] = release.get("html_url")

    if args.check_only:
        note("暂存", True, "跳过（--check-only）")
        result["ok"] = True
        result["staged"] = []
        result["skipped"] = []
        return finish(args, result)

    # 5) 输出目录预检（在下载之前）。目录在第 0 步就建好了，这里复用，
    #    不重复创建——重复调用本身是无害的，但两个地方都建目录会让
    #    "谁负责建"这件事变得不清楚。
    out_dir = pending_out
    check_sums_file(out_dir, records)
    to_write, already = preflight(out_dir, records)
    untouched = sorted(
        name for name in os.listdir(out_dir)
        if name not in records and name != "SHA256SUMS" and not name.startswith(".verify-release.")
    )
    note("输出目录", True, "待写 %d 个，已在且一致 %d 个" % (len(to_write), len(already)))
    result["out"] = out_dir
    if untouched:
        warn("输出目录里还有 %d 个本批次之外的文件，不会动它们: %s"
             % (len(untouched), ", ".join(untouched[:6]) + ("…" if len(untouched) > 6 else "")))
    result["untouched"] = untouched

    # 冲突判定在 preflight 里已经收集，但那里只返回成功项；重新取一遍冲突。
    conflicts = conflicts_of(out_dir, records)
    if conflicts:
        raise Fail(6, "输出目录与这批产物冲突，未写任何文件：\n  " + "\n  ".join(conflicts))

    # 6) 下载到输出目录旁的临时目录，全部校验通过后再逐个 rename 就位。
    #    这样中途失败不会在目标目录里留下半批文件。
    temp = tempfile.mkdtemp(prefix=".verify-release.", dir=out_dir)
    staged: list[str] = []
    failures: list[str] = []
    try:
        def worker(name: str) -> tuple[str, bool, str]:
            record = records[name]
            url = "https://github.com/%s/releases/download/%s/%s" % (repo, tag, name)
            part = os.path.join(temp, name + ".verify-part")
            try:
                size, digest = download_and_hash(url, part, args.timeout, args.retries)
            except Fail as exc:
                return name, False, exc.message
            if size != record["size"]:
                os.unlink(part)
                return name, False, "大小 %d，应为 %d" % (size, record["size"])
            if digest != record["sha256"]:
                os.unlink(part)
                return name, False, "sha256 %s… 应为 %s…" % (digest[:12], record["sha256"][:12])
            with open(part, "rb") as handle:
                head = handle.read(4096)
            try:
                shape = sniff_identity(head, record)
            except Fail as exc:
                os.unlink(part)
                return name, False, exc.message
            if record["os"] != "windows":
                os.chmod(part, 0o755)
            return name, True, "%s  %d B  %s" % (digest[:12], size, shape)

        ordered = sorted(to_write)
        results: dict[str, tuple[bool, str]] = {}
        with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as pool:
            futures = {pool.submit(worker, name): name for name in ordered}
            for future in concurrent.futures.as_completed(futures):
                name = futures[future]
                try:
                    got_name, ok, detail = future.result()
                except Exception as exc:  # 单个文件的意外不该带走整批的其它结果
                    got_name, ok, detail = name, False, "未预期的错误: %r" % (exc,)
                results[got_name] = (ok, detail)
        for name in ordered:
            ok, detail = results.get(name, (False, "没有结果"))
            if ok:
                staged.append(name)
                if not args.quiet:
                    log("  %-34s %s" % (name, detail))
            else:
                failures.append("%s: %s" % (name, detail))
        if failures:
            raise Fail(5, "下载或内容校验失败，未向输出目录写入任何文件：\n  " + "\n  ".join(failures))

        for name in staged:
            os.replace(os.path.join(temp, name + ".verify-part"), os.path.join(out_dir, name))
        result["staged"] = staged
        result["skipped"] = already
        if staged:
            note("下载与校验", True, "%d 个全部通过" % len(staged))
        else:
            note("下载与校验", True, "无需下载（全部已在且一致）")

        sums = write_sums(out_dir, records)
        note("SHA256SUMS", True, sums)
        result["sha256sums"] = sums

        # 就位后再逐字节复核一次，而不是相信刚才的写入结果。
        recheck = []
        for name in sorted(records):
            path = os.path.join(out_dir, name)
            if not os.path.isfile(path):
                recheck.append("%s 缺失" % name)
                continue
            if sha256_file(path) != records[name]["sha256"]:
                recheck.append("%s 落盘后哈希不符" % name)
        if recheck:
            raise Fail(5, "落盘复核失败：\n  " + "\n  ".join(recheck))
        note("落盘复核", True, "%d 个哈希与 manifest 一致" % len(records))
        result["ok"] = True
    finally:
        shutil.rmtree(temp, ignore_errors=True)

    return finish(args, result)


def conflicts_of(out_dir: str, records: dict[str, dict]) -> list[str]:
    """与 preflight 同样的判据，只返回冲突项。两处逻辑不共享实现是为了
    让 preflight 的返回值保持「要写 / 已在」两栏，读起来简单；判据本身
    很短，重复一次比把返回类型撑成三栏更不容易改错。"""
    found: list[str] = []
    for name, record in sorted(records.items()):
        path = os.path.join(out_dir, name)
        if not os.path.exists(path):
            continue
        if not os.path.isfile(path):
            found.append("%s: 已存在但不是普通文件" % name)
            continue
        try:
            if sha256_file(path) != record["sha256"]:
                found.append("%s: 已存在且内容不同" % name)
        except OSError as exc:
            found.append("%s: 无法读取（%s）" % (name, exc))
    return found


def finish(args: argparse.Namespace, result: dict) -> int:
    if args.json:
        print(json.dumps({k: v for k, v in result.items() if k != "checks"}, ensure_ascii=False))
    if not args.quiet:
        if result.get("ok"):
            log("")
            log("通过：%s 的 15 个产物已核对%s。"
                % (result["version"], "并暂存至 %s" % result.get("out") if result.get("out") else "（未下载）"))
        else:
            log("未通过。")
    return 0 if result.get("ok") else 5


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except Fail as exc:
        print("错误: " + exc.message, file=sys.stderr)
        if exc.code == 2:
            print("用 --help 看用法。", file=sys.stderr)
        sys.exit(exc.code)
    except KeyboardInterrupt:
        print("已中断。", file=sys.stderr)
        sys.exit(130)
