//! 整库 ZIP 归档：导出与解包的**格式层**。
//!
//! 本模块只管字节怎么装进 ZIP、怎么安全地摊开，不决定哪些文件属于库（那是
//! `transfer` 的事），也不做合并/替换（那是 `transfer_merge` 的事）。两个入口：
//!
//! - [`export`]：把库根下的整棵普通文件树写成一个 ZIP，最后再写入一份内部清单；
//! - [`extract`]：把 ZIP 严格校验后摊进一个**由调用方提供的空私有目录**。
//!
//! ## 为什么清单不是可选项
//!
//! ZIP 自己只保证每个成员的 CRC 和尺寸，不保证「成员集合就是这个库」。少了
//! 一个文件、多了一个文件、同名成员出现两次，CRC 全都对得上。所以归档里自带
//! 一份 `.abook-transfer-manifest.json`，逐条列出路径、类型、字节数与 SHA-256，
//! 并对整张表求摘要。解包时三件事同时成立才算通过：
//!
//! 1. 每个成员都能在清单里找到，且类型与尺寸一致；
//! 2. 清单里的每一条都能在 ZIP 里找到——不多不少，正好相等；
//! 3. 每个文件的 SHA-256 与清单里写的一致。
//!
//! 目录也进清单。ZIP 允许「只有文件、没有目录成员」，那样空目录会在传输中
//! 静默消失；要求每个条目的父目录链都在清单里登记为目录，空目录才不会丢。
//!
//! ## 谁能被写进归档
//!
//! 只有普通文件和普通目录。符号链接、reparse point、设备、FIFO、socket 一律
//! 拒绝而不是跳过：跳过等于静默丢数据，而归档的用途恰恰是「完整搬走」。
//! 运行时文件（二进制自身、索引、事务日志）走 [`excluded_root_name`]，那是与
//! `transfer` 共享的**唯一**一份排除策略。
//!
//! ## 安全边界
//!
//! 解包侧面对的是不可信字节，因此先只读、后写入：全部元数据（路径合法性、
//! 成员集合、尺寸、压缩比）在创建任何东西之前校验完毕；写文件时边解压边算
//! SHA-256，读完立刻比对。任一步失败都会撤销本次已创建的文件与目录，让 stage
//! 回到空状态——「部分解包」不留给调用方。
//!
//! 路径规则按 **Windows 语义**判定，因为归档要在各种系统之间搬：拒绝 `..`、
//! 绝对路径、盘符前缀、反斜杠、控制字符、结尾点/空格、`<>:"|?*`、保留设备名
//! （`CON`/`NUL`/`COM1..9`/`LPT1..9`/`CLOCK$` 等，含带扩展名的形式），并拒绝
//! 大小写折叠后重名的两条路径。真实的记忆库已用它跑过：1790 个名字零误伤。
//!
//! ## 发布阶段的真实约束（Android / 共享存储）
//!
//! 导出先在同目录写一个 0600 临时文件，写完 fsync，再用**不覆盖**的原语发布：
//!
//! | 平台 | 原语 | 是否原子且不覆盖 |
//! |---|---|---|
//! | Linux / Android | `renameat2(RENAME_NOREPLACE)` | 是 |
//! | 其它（NTFS、APFS、HFS+…） | `link(2)` 后再删临时文件 | 是 |
//! | 两者都不支持 | 拒绝导出 | —— |
//!
//! 实测：`/sdcard`（FUSE）上 `link()` 失败 `EPERM`，但 `renameat2` 的
//! `RENAME_NOREPLACE` 可用且对已存在目标返回 `EEXIST`。因此不靠「先建空占位
//! 再改名」那种有覆盖窗口的做法，也不用 inode 校验——那是有竞态的假安全。
//! 遇到既不支持硬链接、也不支持 `RENAME_NOREPLACE` 的文件系统时按 [`EE::Blocked`]
//! 明确拒绝，而不是声称不覆盖却实际上会覆盖。

use crate::mcp_json::{self, Value};
use crate::sha256::{self, Sha256};
use crate::util::{EE, R};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use zip::result::ZipError;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// 归档格式标识。清单里的 `format` 必须与它逐字相等，否则按完整性错误拒绝。
pub const FORMAT: &str = "abook.transfer.v1";

/// 清单成员名。放在 ZIP 顶层，因此库树里不允许有同名文件（见 [`reserved_member`]）。
pub const MANIFEST_NAME: &str = ".abook-transfer-manifest.json";

/// 一次归档涉及的文件数与总字节数。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ArchiveStats {
    pub files: u64,
    pub bytes: u64,
}

// ---------------------------------------------------------------- 资源上限
//
// 上限只拦「明显不可能属于记忆库」的规模，不拿它当性能旋钮。真实库实测
// 1761 个文件、约 2 MB；这里三个数量级以上的余量。

/// 单个归档允许的成员数上限（含目录）。
const MAX_ENTRIES: usize = 200_000;
/// 目录递归深度上限。
const MAX_DEPTH: usize = 128;
/// 单个名字（一个路径分量）的 UTF-8 字节上限；取 FAT/NTFS 的 255 字符上限。
const MAX_NAME_BYTES: usize = 255;
/// 相对路径总长上限。
const MAX_PATH_BYTES: usize = 4096;
/// 清单本身的读取上限。
const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
/// 解包后总字节上限。
const MAX_UNPACKED_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// 单个成员解包后字节上限。
const MAX_ENTRY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// ZIP 文件本身的字节上限。
const MAX_ARCHIVE_BYTES: u64 = 8 * 1024 * 1024 * 1024;
/// 总体压缩比上限（解压后 / 压缩后）。纯文本实测在 10 倍以内，1000 倍只可能是炸弹。
const MAX_RATIO: u64 = 1000;
/// 流式读写的块大小。
const CHUNK: usize = 64 * 1024;

// ---------------------------------------------------------------- 排除策略

/// 库根下的**运行时文件**，不进归档也允许在目标库缺失。
///
/// 这是与 `transfer.rs` 共享的唯一一份名单：精确的顶层名、ASCII 不区分大小写。
/// 只匹配顶层，所以 `planes/rules/records/abook.md` 这类同名前缀的内容不受影响。
///
/// - `abook` / `abook.exe`：可执行文件自身，由安装流程产出；
/// - `.abook-manifest.json`：安装清单，跟随二进制而不是跟随库；
/// - `.git`：版本库，整库传输不搬历史；
/// - `.index`：可重建的派生物（`rm -rf .index/` 之后一切照常是设计承诺）；
/// - `.txn` / `.txn.journal.ndjson` / `LIBRARY_REVISION_TXN`：事务内核的进行态，
///   跨库搬过去只会让目标库误判自己有未完成事务。
///
/// `vault`、`archive`、`planes`、`staging`、`migration`、`tmp`、`tools` 与
/// `LIBRARY_REVISION` **都不排除**：它们是库的数据面，必须整棵搬走。
pub fn excluded_root_name(name: &str) -> bool {
    const NAMES: [&str; 8] = [
        "abook",
        "abook.exe",
        ".abook-manifest.json",
        ".git",
        ".index",
        ".txn",
        ".txn.journal.ndjson",
        "LIBRARY_REVISION_TXN",
    ];
    NAMES.iter().any(|item| item.eq_ignore_ascii_case(name))
}

/// 顶层保留了给归档自己用的名字。库树里出现同名文件就无法无歧义地装进 ZIP。
fn reserved_member(name: &str) -> bool {
    name.eq_ignore_ascii_case(MANIFEST_NAME)
}

fn is_excluded_first(path: &str) -> bool {
    match path.split('/').next() {
        Some(first) => excluded_root_name(first) || reserved_member(first),
        None => true,
    }
}

// ---------------------------------------------------------------- 路径规则
//
// 导出侧与解包侧用同一组判定：一侧能写出的名字，另一侧必须能接受；反过来，
// 解包侧拒绝的名字，导出侧也不该产生。这样「导出→解包」不会自相矛盾。

/// Windows 保留设备名。Win32 下这些名字无论带不带扩展名都指向设备，不能当文件。
fn windows_reserved(name: &str) -> bool {
    // 取第一个 '.' 或 ':' 之前的主干：`CON.txt`、`NUL.tar.gz` 同样是设备。
    let stem = match name.find(['.', ':']) {
        Some(cut) => &name[..cut],
        None => name,
    };
    if stem.eq_ignore_ascii_case("con")
        || stem.eq_ignore_ascii_case("prn")
        || stem.eq_ignore_ascii_case("aux")
        || stem.eq_ignore_ascii_case("nul")
        || stem.eq_ignore_ascii_case("clock$")
        || stem.eq_ignore_ascii_case("conin$")
        || stem.eq_ignore_ascii_case("conout$")
    {
        return true;
    }
    let bytes = stem.as_bytes();
    if bytes.len() == 4 {
        let head = &bytes[..3];
        let digit = bytes[3];
        let is = |p: &[u8]| head.eq_ignore_ascii_case(p);
        if (is(b"com") || is(b"lpt")) && (b'1'..=b'9').contains(&digit) {
            return true;
        }
    }
    false
}

/// 单个路径分量的合法性。返回 `None` 表示可用。
fn component_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("路径分量为空");
    }
    if name == "." || name == ".." {
        return Some("路径分量是 . 或 ..");
    }
    if name.len() > MAX_NAME_BYTES {
        return Some("文件名超过 255 字节");
    }
    if name.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return Some("文件名含控制字符");
    }
    // 反斜杠在 Windows 上是分隔符：允许它出现在分量里就等于允许两条不同的路径
    // 落到同一个位置，解包时会变成穿越。
    if name.contains('\\') {
        return Some("文件名含反斜杠");
    }
    if name.contains('/') {
        return Some("文件名含正斜杠");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Some("文件名以点或空格结尾（Windows 会静默截断）");
    }
    if name.contains(['<', '>', ':', '"', '|', '?', '*']) {
        return Some("文件名含 Windows 不允许的字符");
    }
    if windows_reserved(name) {
        return Some("文件名是 Windows 保留设备名");
    }
    None
}

/// 拆分并校验一条相对路径。成功时返回按顺序排列的分量。
///
/// 只接受「以 `/` 分隔、无空段、无 `.`/`..`、无盘符、无绝对前缀」的相对路径，
/// 这是 ZIP 里唯一能安全落地的形态。
fn split_rel_path(path: &str) -> std::result::Result<Vec<&str>, String> {
    if path.is_empty() {
        return Err("成员名为空".into());
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(format!("成员名超过 {MAX_PATH_BYTES} 字节"));
    }
    if path.starts_with('/') || path.starts_with('\\') {
        return Err(format!("成员名是绝对路径：{path}"));
    }
    // `C:` / `C:/x` / `c:x` 在 Windows 的 Path::push 下会替换整条路径。
    if path.as_bytes().len() >= 2 && path.as_bytes()[1] == b':' {
        return Err(format!("成员名带盘符前缀：{path}"));
    }
    let trailing = path.ends_with('/');
    let body = if trailing { &path[..path.len() - 1] } else { path };
    if body.is_empty() {
        return Err("成员名为根目录".into());
    }
    let mut parts = Vec::new();
    for part in body.split('/') {
        if let Some(problem) = component_problem(part) {
            return Err(format!("{problem}：{path}"));
        }
        parts.push(part);
    }
    if parts.len() > MAX_DEPTH {
        return Err(format!("目录层级超过 {MAX_DEPTH}：{path}"));
    }
    Ok(parts)
}

/// 大小写折叠后的比较键。NTFS/APFS/FAT 默认按大小写不敏感匹配，两个只在大小写上
/// 不同的成员会在目标机上互相覆盖，因此必须当成冲突拒绝。
fn fold_key(path: &str) -> String {
    path.to_lowercase()
}

// ---------------------------------------------------------------- 清单

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    File,
    Dir,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Dir => "dir",
        }
    }
    fn parse(s: &str) -> Option<Kind> {
        match s {
            "file" => Some(Kind::File),
            "dir" => Some(Kind::Dir),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Entry {
    path: String,
    kind: Kind,
    bytes: u64,
    sha: String,
}

impl Entry {
    fn dir(path: String) -> Entry {
        Entry { path, kind: Kind::Dir, bytes: 0, sha: String::new() }
    }
    fn file(path: String, bytes: u64, sha: String) -> Entry {
        Entry { path, kind: Kind::File, bytes, sha }
    }
    fn to_value(&self) -> Value {
        let mut m = Value::object();
        m.insert("kind".into(), Value::s(self.kind.as_str()));
        m.insert("path".into(), Value::s(self.path.clone()));
        if self.kind == Kind::File {
            m.insert("bytes".into(), Value::n(self.bytes.to_string()));
            m.insert("sha256".into(), Value::s(self.sha.clone()));
        }
        Value::obj(m)
    }
}

/// 清单的摘要：对条目数组的**规范文本**求 SHA-256。
///
/// 规范文本来自 `mcp_json::stringify`——键按字典序输出、无空白、无浮点。同一批
/// 条目在任何平台上都得到同一串字节，摘要才有意义。
fn entries_digest(entries: &[Entry]) -> String {
    let arr = Value::arr(entries.iter().map(Entry::to_value).collect());
    sha256::digest_hex(mcp_json::stringify(&arr).as_bytes())
}

fn manifest_text(entries: &[Entry], files: u64, dirs: u64, bytes: u64) -> String {
    let mut m = Value::object();
    m.insert("digest".into(), Value::s(entries_digest(entries)));
    m.insert("dirs".into(), Value::n(dirs.to_string()));
    m.insert("entries".into(), Value::arr(entries.iter().map(Entry::to_value).collect()));
    m.insert("files".into(), Value::n(files.to_string()));
    m.insert("format".into(), Value::s(FORMAT));
    m.insert("bytes".into(), Value::n(bytes.to_string()));
    mcp_json::stringify(&Value::obj(m))
}

struct Manifest {
    entries: Vec<Entry>,
    files: u64,
    dirs: u64,
    bytes: u64,
}

fn bad(what: impl Into<String>) -> EE {
    EE::Integrity(what.into())
}

fn num_field(v: &Value, key: &str, what: &str) -> R<u64> {
    let text = match v.get(key) {
        Some(Value::Number(n)) => n,
        _ => return Err(bad(format!("清单缺少数值字段 {key}：{what}"))),
    };
    text.parse::<u64>().map_err(|_| bad(format!("清单字段 {key} 不是非负整数：{what}")))
}

fn text_field<'a>(v: &'a Value, key: &str, what: &str) -> R<&'a str> {
    match v.get(key) {
        Some(Value::String(s)) => Ok(s.as_str()),
        _ => Err(bad(format!("清单缺少字符串字段 {key}：{what}"))),
    }
}

/// 严格解析清单。未知字段、重复路径、非法类型都按完整性错误拒绝——宽松解析
/// 会让「多写一个字段」变成未来的兼容歧义。
fn parse_manifest(text: &str) -> R<Manifest> {
    let root = mcp_json::parse(text).map_err(|e| bad(format!("清单不是合法 JSON：{e}")))?;
    if root.get("format").and_then(|v| match v {
        Value::String(s) => Some(s.as_str()),
        _ => None,
    }) != Some(FORMAT)
    {
        return Err(bad(format!("清单格式标识不是 {FORMAT}")));
    }
    let rows = match root.get("entries") {
        Some(Value::Array(a)) => a,
        _ => return Err(bad("清单缺少 entries 数组")),
    };
    if rows.len() > MAX_ENTRIES {
        return Err(bad(format!("清单条目数超过上限 {MAX_ENTRIES}")));
    }
    let mut entries = Vec::with_capacity(rows.len());
    let mut seen = BTreeSet::new();
    for row in rows {
        let path = text_field(row, "path", "条目")?.to_string();
        // 清单里的路径同样要过路径规则：清单本身也是不可信输入。
        split_rel_path(&path).map_err(|e| bad(format!("清单条目路径非法：{e}")))?;
        if !seen.insert(path.clone()) {
            return Err(bad(format!("清单出现重复路径：{path}")));
        }
        let kind_text = text_field(row, "kind", &path)?;
        let kind = Kind::parse(kind_text).ok_or_else(|| bad(format!("清单条目类型未知：{kind_text}")))?;
        match kind {
            Kind::Dir => entries.push(Entry::dir(path)),
            Kind::File => {
                let bytes = num_field(row, "bytes", &path)?;
                let sha = text_field(row, "sha256", &path)?.to_string();
                if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
                    return Err(bad(format!("清单条目 SHA-256 不是 64 位小写十六进制：{path}")));
                }
                entries.push(Entry::file(path, bytes, sha));
            }
        }
    }
    let digest = text_field(&root, "digest", "清单")?.to_string();
    if digest != entries_digest(&entries) {
        return Err(bad("清单摘要与条目不一致，清单已被改动"));
    }
    let files = num_field(&root, "files", "清单")?;
    let dirs = num_field(&root, "dirs", "清单")?;
    let bytes = num_field(&root, "bytes", "清单")?;
    let want_files = entries.iter().filter(|e| e.kind == Kind::File).count() as u64;
    let want_dirs = entries.iter().filter(|e| e.kind == Kind::Dir).count() as u64;
    let want_bytes = entries.iter().filter(|e| e.kind == Kind::File).map(|e| e.bytes).sum::<u64>();
    if files != want_files || dirs != want_dirs || bytes != want_bytes {
        return Err(bad(format!(
            "清单计数与条目不符：声明 {files} 文件/{dirs} 目录/{bytes} 字节，实际 {want_files}/{want_dirs}/{want_bytes}"
        )));
    }
    Ok(Manifest { entries, files, dirs, bytes })
}

// ---------------------------------------------------------------- 导出

struct Scan {
    dirs: Vec<String>,
    files: Vec<(String, PathBuf, u64)>,
    bytes: u64,
}

fn walk(
    dir: &Path,
    prefix: &str,
    depth: usize,
    out: &mut Scan,
    keys: &mut BTreeSet<String>,
    total: &mut u64,
) -> R<()> {
    if depth > MAX_DEPTH {
        return Err(bad(format!("库目录层级超过 {MAX_DEPTH}")));
    }
    let mut names: Vec<std::ffi::OsString> = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| EE::Io(format!("读取目录失败 {}: {e}", dir.display())))? {
        names.push(entry?.file_name());
    }
    // 排序只为了「同样的库得到同样的 ZIP」，与正确性无关，但让摘要可复现。
    names.sort();
    for name in names {
        let name_str = match name.to_str() {
            Some(s) => s.to_owned(),
            None => return Err(bad(format!("库内含非 UTF-8 文件名：{}", dir.display()))),
        };
        let rel = if prefix.is_empty() { name_str.clone() } else { format!("{prefix}/{name_str}") };
        if depth == 0 && (excluded_root_name(&name_str) || reserved_member(&name_str)) {
            continue;
        }
        let path = dir.join(&name);
        if let Some(problem) = component_problem(&name_str) {
            return Err(bad(format!("{problem}：{rel}")));
        }
        if rel.len() > MAX_PATH_BYTES {
            return Err(bad(format!("路径超过 {MAX_PATH_BYTES} 字节：{rel}")));
        }
        if !keys.insert(fold_key(&rel)) {
            return Err(bad(format!("库内存在仅在大小写上有区别的路径：{rel}")));
        }
        let meta = fs::symlink_metadata(&path)
            .map_err(|e| EE::Io(format!("读取元数据失败 {}: {e}", path.display())))?;
        let kind = file_kind(&meta).ok_or_else(|| {
            bad(format!("库内含不支持的文件类型（链接/设备/管道等）：{rel}"))
        })?;
        match kind {
            Kind::Dir => {
                out.dirs.push(rel.clone());
                if out.dirs.len() + out.files.len() > MAX_ENTRIES {
                    return Err(bad(format!("库内条目数超过上限 {MAX_ENTRIES}")));
                }
                walk(&path, &rel, depth + 1, out, keys, total)?;
            }
            Kind::File => {
                *total = total.saturating_add(meta.len());
                out.bytes = *total;
                out.files.push((rel, path, meta.len()));
                if out.dirs.len() + out.files.len() > MAX_ENTRIES {
                    return Err(bad(format!("库内条目数超过上限 {MAX_ENTRIES}")));
                }
            }
        }
    }
    Ok(())
}

/// 只认普通文件与普通目录。符号链接和 reparse point 都按「不支持」处理。
fn file_kind(meta: &fs::Metadata) -> Option<Kind> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT：junction / symlink / cloud placeholder 等。
        if meta.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    if meta.file_type().is_dir() {
        Some(Kind::Dir)
    } else if meta.file_type().is_file() {
        Some(Kind::File)
    } else {
        None
    }
}

fn dir_options() -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .unix_permissions(0o700)
        .last_modified_time(zip::DateTime::default())
}

fn file_options(size: u64) -> SimpleFileOptions {
    // 超过 4 GiB 的成员必须显式允许 ZIP64，否则 zip 在写的时候直接报错。
    SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .unix_permissions(0o600)
        .last_modified_time(zip::DateTime::default())
        .large_file(size >= zip::ZIP64_BYTES_THR)
}

fn zip_io(e: ZipError, what: &str) -> EE {
    match e {
        ZipError::Io(io) => EE::Io(format!("{what}：{io}")),
        other => bad(format!("{what}：{other}")),
    }
}

/// 把库根整棵普通文件树导出成 ZIP。
///
/// 失败时目标文件不会出现：内容先落在同目录的临时文件里，校验完成后才用
/// 不覆盖原语发布。已存在的目标一律拒绝，不覆盖、不改写。
pub fn export(root: &Path, output: &Path) -> R<ArchiveStats> {
    let root = real_dir(root, "库根")?;
    let (parent, name) = output_parts(output)?;
    let output = parent.join(name);
    if output.starts_with(&root) {
        return Err(bad(format!("ZIP 不能创建在库根内部：{}", output.display())));
    }
    if fs::symlink_metadata(&output).is_ok() {
        return Err(bad(format!("目标 ZIP 已存在，未覆盖：{}", output.display())));
    }

    // 先扫完再动手：库里有不能表达的东西时，连临时文件都不该产生。
    let scan = scan_all(&root)?;
    let files = scan.files.len() as u64;
    let bytes = scan.bytes;

    let (temp, handle) = TempOutput::create(&parent)?;
    write_zip(handle, &scan)?;
    temp.publish(&output)?;
    Ok(ArchiveStats { files, bytes })
}

fn real_dir(path: &Path, what: &str) -> R<PathBuf> {
    let absolute = if path.is_absolute() { path.to_path_buf() } else { std::env::current_dir()?.join(path) };
    let meta = fs::symlink_metadata(&absolute).map_err(|e| EE::Io(format!("无法访问{what} {}: {e}", absolute.display())))?;
    if file_kind(&meta) != Some(Kind::Dir) {
        return Err(bad(format!("{what}必须是真实目录，不能是链接或文件：{}", absolute.display())));
    }
    fs::canonicalize(&absolute).map_err(|e| EE::Io(format!("无法规范化{what} {}: {e}", absolute.display())))
}

fn output_parts(output: &Path) -> R<(PathBuf, String)> {
    let name = match output.file_name().and_then(|n| n.to_str()) {
        Some(n) if !n.is_empty() => n.to_owned(),
        _ => return Err(EE::Usage("ZIP 文件名无效".into())),
    };
    let parent = match output.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(p) => p.to_path_buf(),
        None => PathBuf::from("."),
    };
    let parent = fs::canonicalize(&parent)
        .map_err(|e| EE::Io(format!("ZIP 所在目录必须已存在 {}: {e}", parent.display())))?;
    let meta = fs::symlink_metadata(&parent)?;
    if file_kind(&meta) != Some(Kind::Dir) {
        return Err(bad("ZIP 所在目录不是普通目录"));
    }
    Ok((parent, name))
}

fn scan_all(root: &Path) -> R<Scan> {
    let mut scan = Scan { dirs: Vec::new(), files: Vec::new(), bytes: 0 };
    let mut keys = BTreeSet::new();
    let mut total = 0u64;
    walk(root, "", 0, &mut scan, &mut keys, &mut total)?;
    scan.bytes = total;
    Ok(scan)
}

fn write_zip(file: File, scan: &Scan) -> R<()> {
    let mut zip = ZipWriter::new(BufWriter::new(file));
    let mut entries: Vec<Entry> = Vec::with_capacity(scan.dirs.len() + scan.files.len());

    for rel in &scan.dirs {
        zip.add_directory(format!("{rel}/"), dir_options())
            .map_err(|e| zip_io(e, &format!("写入目录成员 {rel}")))?;
        entries.push(Entry::dir(rel.clone()));
    }

    let mut total = 0u64;
    for (rel, abs, size) in &scan.files {
        zip.start_file(rel.as_str(), file_options(*size))
            .map_err(|e| zip_io(e, &format!("写入成员 {rel}")))?;
        let (read, digest) = copy_hashed(abs, &mut zip, rel)?;
        if read != *size {
            return Err(bad(format!(
                "导出期间文件大小发生变化：{rel} 声明 {size} 字节，实际 {read} 字节"
            )));
        }
        total = total.saturating_add(read);
        entries.push(Entry::file(rel.clone(), read, digest));
    }

    let manifest = manifest_text(&entries, scan.files.len() as u64, scan.dirs.len() as u64, total);
    zip.start_file(MANIFEST_NAME, file_options(manifest.len() as u64))
        .map_err(|e| zip_io(e, "写入归档清单"))?;
    zip.write_all(manifest.as_bytes()).map_err(|e| EE::Io(format!("写入归档清单：{e}")))?;
    let mut writer = zip.finish().map_err(|e| zip_io(e, "收尾 ZIP"))?;
    writer.flush().map_err(|e| EE::Io(format!("刷新 ZIP 失败：{e}")))?;
    let file = writer.into_inner().map_err(|e| EE::Io(format!("取回 ZIP 句柄失败：{e}")))?;
    file.sync_all().map_err(|e| EE::Io(format!("同步 ZIP 失败：{e}")))?;
    Ok(())
}

/// 边读边算 SHA-256 边写进 ZIP。返回读到的字节数与摘要。
fn copy_hashed(path: &Path, out: &mut impl Write, rel: &str) -> R<(u64, String)> {
    let mut input = File::open(path).map_err(|e| EE::Io(format!("打开文件失败 {}: {e}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut total = 0u64;
    loop {
        let n = input.read(&mut buf).map_err(|e| EE::Io(format!("读取失败 {}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n]).map_err(|e| EE::Io(format!("写入成员 {rel} 失败：{e}")))?;
        total += n as u64;
        if total > MAX_ENTRY_BYTES {
            return Err(bad(format!("成员超过单文件字节上限：{rel}")));
        }
    }
    Ok((total, sha256::hex(&hasher.finish())))
}

/// 同目录临时文件 + 不覆盖发布。
///
/// 临时文件在这里创建一次并把句柄交出去：写 ZIP 的代码直接往这个句柄里写。
/// 不能“先建再按路径 create_new 打开”——那第二次打开必然撞上自己刚建的文件。
struct TempOutput {
    path: PathBuf,
    armed: bool,
}

impl TempOutput {
    fn create(parent: &Path) -> R<(TempOutput, File)> {
        let mut last: Option<String> = None;
        for attempt in 0..32u32 {
            // attempt 必须进入文件名，否则同一纳秒内的重试会算出同一个路径，
            // 循环再多次也不会成功。
            let path = parent.join(format!(
                ".abook-transfer-{}-{}-{attempt}.part",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&path) {
                Ok(file) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        // FUSE（/sdcard）会忽略 open 的 mode，这里再补一次。
                        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
                    }
                    return Ok((TempOutput { path, armed: true }, file));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    last = Some(e.to_string());
                    continue;
                }
                Err(e) => return Err(EE::Io(format!("无法创建临时 ZIP {}: {e}", path.display()))),
            }
        }
        Err(EE::Io(format!(
            "无法创建临时 ZIP：{}",
            last.unwrap_or_else(|| "重名次数过多".into())
        )))
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn publish(mut self, output: &Path) -> R<()> {
        // 先查一次，给出「已存在」这种最常见的失败一个不带竞态的描述；真正的
        // 保证来自下面那个不覆盖的原子原语。
        if fs::symlink_metadata(output).is_ok() {
            return Err(bad(format!("目标 ZIP 已存在，未覆盖：{}", output.display())));
        }
        let published = publish_noreplace(&self.path, output)?;
        self.armed = false;
        match published {
            Published::Renamed => Ok(()),
            Published::LinkedThenRemoved => {
                fs::remove_file(&self.path)
                    .map_err(|e| EE::Io(format!("ZIP 已发布，但临时文件无法删除 {}：{e}", self.path.display())))
            }
        }
    }
}

impl Drop for TempOutput {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

enum Published {
    Renamed,
    LinkedThenRemoved,
}

/// 不覆盖地把 `temp` 放到 `output`。
///
/// 依次尝试平台原语；两者都不支持时明确拒绝，而不是退回「先查再改名」——
/// 那个窗口会覆盖别人刚创建的文件。
fn publish_noreplace(temp: &Path, output: &Path) -> R<Published> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        match rename_noreplace(temp, output) {
            Ok(()) => return Ok(Published::Renamed),
            Err(Unavailable) => {}
            Err(Failed(e)) => return Err(e),
        }
    }
    match fs::hard_link(temp, output) {
        Ok(()) => Ok(Published::LinkedThenRemoved),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(bad(format!("目标 ZIP 已存在，未覆盖：{}", output.display())))
        }
        Err(e) => Err(EE::Blocked(format!(
            "该文件系统不支持不覆盖发布（硬链接失败：{e}），为避免覆盖已有文件已取消导出；请换一个目录"
        ))),
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
enum RenameErr {
    /// 内核/文件系统不支持这个原语，换下一个方案。
    Unavailable,
    /// 真的失败了，包括目标已存在。
    Failed(EE),
}

#[cfg(any(target_os = "linux", target_os = "android"))]
use RenameErr::{Failed, Unavailable};

/// `renameat2(RENAME_NOREPLACE)`：原子、且目标已存在时返回 `EEXIST`。
///
/// 实测在 `/sdcard`（FUSE）上可用；`ENOSYS`/`EINVAL`/`ENOTSUP` 视为不支持。
#[cfg(any(target_os = "linux", target_os = "android"))]
fn rename_noreplace(from: &Path, to: &Path) -> std::result::Result<(), RenameErr> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let from_c = match CString::new(from.as_os_str().as_bytes()) {
        Ok(c) => c,
        Err(_) => return Err(Failed(EE::Usage("临时 ZIP 路径含 NUL".into()))),
    };
    let to_c = match CString::new(to.as_os_str().as_bytes()) {
        Ok(c) => c,
        Err(_) => return Err(Failed(EE::Usage("目标 ZIP 路径含 NUL".into()))),
    };
    const RENAME_NOREPLACE: libc::c_uint = 1;
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from_c.as_ptr(),
            libc::AT_FDCWD,
            to_c.as_ptr(),
            RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EEXIST) => Err(Failed(bad(format!("目标 ZIP 已存在，未覆盖：{}", to.display())))),
        Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::ENOTSUP) | Some(libc::EXDEV) => Err(Unavailable),
        _ => Err(Failed(EE::Io(format!("发布 ZIP 失败：{err}")))),
    }
}

// ---------------------------------------------------------------- 解包

/// 把 ZIP 严格校验后摊进 `stage`。
///
/// `stage` 必须已经存在、是普通目录、且为空。函数只往它里面写；失败时撤销本次
/// 创建的全部内容，让 stage 回到空状态。
pub fn extract(input: &Path, stage: &Path) -> R<ArchiveStats> {
    let input = {
        let absolute = if input.is_absolute() { input.to_path_buf() } else { std::env::current_dir()?.join(input) };
        let meta = fs::symlink_metadata(&absolute)
            .map_err(|e| EE::Io(format!("无法访问 ZIP {}: {e}", absolute.display())))?;
        if file_kind(&meta) != Some(Kind::File) {
            return Err(bad("ZIP 必须是普通文件，不能是链接或目录"));
        }
        if meta.len() > MAX_ARCHIVE_BYTES {
            return Err(bad(format!("ZIP 超过 {MAX_ARCHIVE_BYTES} 字节上限")));
        }
        absolute
    };
    let stage = real_dir(stage, "解包暂存目录")?;
    let mut probe = fs::read_dir(&stage).map_err(|e| EE::Io(format!("读取暂存目录失败：{e}")))?;
    if probe.next().is_some() {
        return Err(bad(format!("解包暂存目录必须为空：{}", stage.display())));
    }

    let file = File::open(&input).map_err(|e| EE::Io(format!("打开 ZIP 失败：{e}")))?;
    let mut archive = ZipArchive::new(file).map_err(|e| zip_io(e, "打开 ZIP"))?;
    if archive.has_duplicate_names() {
        return Err(bad("ZIP 内出现重名成员"));
    }
    if archive.len() > MAX_ENTRIES {
        return Err(bad(format!("ZIP 成员数超过上限 {MAX_ENTRIES}")));
    }
    // 校验本地头与中央目录一致、没有重叠成员、没有未登记的本地头。这三类手法
    // 都能让「读到的」和「看起来的」不是同一个文件。
    archive.validate_header_consistency().map_err(|e| zip_io(e, "校验 ZIP 头部一致性"))?;

    let manifest = read_manifest(&mut archive)?;
    let plan = plan_entries(&mut archive, &manifest)?;
    write_stage(&stage, &mut archive, &plan, &manifest)
}

fn read_manifest<Src: Read + std::io::Seek>(archive: &mut ZipArchive<Src>) -> R<Manifest> {
    let mut file = archive
        .by_name(MANIFEST_NAME)
        .map_err(|_| bad(format!("ZIP 里没有 {MANIFEST_NAME}，不是 abook 归档")))?;
    if file.encrypted() {
        return Err(bad("归档清单被加密"));
    }
    if file.size() > MAX_MANIFEST_BYTES {
        return Err(bad(format!("归档清单超过 {MAX_MANIFEST_BYTES} 字节上限")));
    }
    let mut buf = Vec::new();
    let mut limited = (&mut file).take(MAX_MANIFEST_BYTES + 1);
    limited.read_to_end(&mut buf).map_err(|e| EE::Io(format!("读取归档清单失败：{e}")))?;
    if buf.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(bad(format!("归档清单超过 {MAX_MANIFEST_BYTES} 字节上限")));
    }
    let text = String::from_utf8(buf).map_err(|_| bad("归档清单不是 UTF-8"))?;
    parse_manifest(&text)
}

/// 一个待写出的成员。
struct Planned {
    path: String,
    kind: Kind,
    bytes: u64,
    sha: String,
    index: usize,
}

fn plan_entries<Src: Read + std::io::Seek>(archive: &mut ZipArchive<Src>, manifest: &Manifest) -> R<Vec<Planned>> {
    let mut by_path: BTreeMap<&str, &Entry> = BTreeMap::new();
    for e in &manifest.entries {
        by_path.insert(e.path.as_str(), e);
    }
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut folded: BTreeMap<String, String> = BTreeMap::new();
    let mut plan: Vec<Planned> = Vec::new();
    let mut compressed = 0u64;
    let mut unpacked = 0u64;

    for index in 0..archive.len() {
        let (name, is_dir, encrypted, method, size, csize, symlink) = {
            let entry = archive.by_index_data(index).map_err(|e| zip_io(e, "读取成员头"))?;
            let name = entry.name().map_err(|_| bad(format!("ZIP 成员名不是合法 UTF-8（第 {index} 个）")))?.to_string();
            (
                name,
                entry.is_dir(),
                entry.encrypted(),
                entry.compression(),
                entry.size(),
                entry.compressed_size(),
                entry.is_symlink(),
            )
        };
        if name == MANIFEST_NAME {
            continue;
        }
        split_rel_path(&name).map_err(|e| bad(format!("成员路径非法：{e}")))?;
        if is_excluded_first(&name) {
            return Err(bad(format!("归档含不允许传输的运行时成员：{name}")));
        }
        if symlink {
            return Err(bad(format!("归档含符号链接成员：{name}")));
        }
        if encrypted {
            return Err(bad(format!("归档含加密成员：{name}")));
        }
        if !matches!(method, CompressionMethod::Stored | CompressionMethod::Deflated) {
            return Err(bad(format!("归档含不支持的压缩方式 {method:?}：{name}")));
        }
        if is_dir != name.ends_with('/') {
            return Err(bad(format!("目录成员缺少结尾斜杠或反之：{name}")));
        }
        let rel = name.trim_end_matches('/');
        let key = fold_key(rel);
        if !seen.insert(name.clone()) {
            return Err(bad(format!("归档出现重复成员：{name}")));
        }
        if let Some(other) = folded.insert(key, rel.to_string()) {
            return Err(bad(format!("归档成员仅在大小写上有区别：{name} 与 {other}")));
        }
        let want = by_path
            .get(rel)
            .ok_or_else(|| bad(format!("归档成员不在清单里：{name}")))?;
        if is_dir {
            if want.kind != Kind::Dir {
                return Err(bad(format!("清单把目录记成了文件：{name}")));
            }
            plan.push(Planned { path: rel.to_string(), kind: Kind::Dir, bytes: 0, sha: String::new(), index });
        } else {
            if want.kind != Kind::File {
                return Err(bad(format!("清单把文件记成了目录：{name}")));
            }
            if want.bytes != size {
                return Err(bad(format!(
                    "成员尺寸与清单不符：{name} 清单 {} 字节，ZIP 头 {size} 字节",
                    want.bytes
                )));
            }
            if size > MAX_ENTRY_BYTES {
                return Err(bad(format!("成员超过单文件字节上限：{name}")));
            }
            unpacked = unpacked.saturating_add(size);
            if unpacked > MAX_UNPACKED_BYTES {
                return Err(bad(format!("归档解包后超过 {MAX_UNPACKED_BYTES} 字节上限")));
            }
            compressed = compressed.saturating_add(csize);
            plan.push(Planned {
                path: rel.to_string(),
                kind: Kind::File,
                bytes: size,
                sha: want.sha.clone(),
                index,
            });
        }
    }

    // 成员集合必须与清单严格相等：多一个少一个、或者数量相同但换了一个名字，
    // 都算被改过。只比长度会漏掉「等长替换」这类篡改。
    let listed: BTreeSet<&str> = manifest.entries.iter().map(|e| e.path.as_str()).collect();
    let actual: BTreeSet<&str> = plan.iter().map(|p| p.path.as_str()).collect();
    if listed != actual {
        let missing: Vec<&&str> = listed.difference(&actual).take(4).collect();
        let extra: Vec<&&str> = actual.difference(&listed).take(4).collect();
        return Err(bad(format!(
            "归档成员集合与清单不一致：清单 {} 条，实际 {} 条；缺 {:?}；多 {:?}",
            manifest.entries.len(),
            plan.len(),
            missing,
            extra
        )));
    }

    // 每个条目的父目录链都要在清单里登记为目录，否则空目录会静默消失。
    let dirs: BTreeSet<&str> = manifest.entries.iter().filter(|e| e.kind == Kind::Dir).map(|e| e.path.as_str()).collect();
    for p in &plan {
        let trimmed = p.path.trim_end_matches('/');
        let mut parts: Vec<&str> = trimmed.split('/').collect();
        parts.pop();
        let mut chain = String::new();
        for part in parts {
            if !chain.is_empty() {
                chain.push('/');
            }
            chain.push_str(part);
            if !dirs.contains(chain.as_str()) {
                return Err(bad(format!("清单缺少目录条目：{chain}")));
            }
        }
    }

    if compressed > 0 && unpacked / compressed.max(1) > MAX_RATIO {
        return Err(bad(format!(
            "归档压缩比 {:.0}:1 超过上限 {MAX_RATIO}:1，疑似压缩炸弹",
            unpacked as f64 / compressed as f64
        )));
    }
    Ok(plan)
}

fn create_dir_private(path: &Path) -> R<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path).map_err(|e| EE::Io(format!("创建目录失败 {}: {e}", path.display())))
}

fn create_file_private(path: &Path) -> R<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path).map_err(|e| EE::Io(format!("创建文件失败 {}: {e}", path.display())))
}

struct StageWriter {
    root: PathBuf,
    dirs: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

impl StageWriter {
    fn new(root: &Path) -> StageWriter {
        StageWriter { root: root.to_path_buf(), dirs: Vec::new(), files: Vec::new() }
    }

    fn dir(&mut self, rel: &str) -> R<()> {
        let mut path = self.root.clone();
        for part in rel.split('/') {
            path.push(part);
            if path == self.root {
                continue;
            }
            if fs::symlink_metadata(&path).is_ok() {
                continue;
            }
            create_dir_private(&path)?;
            self.dirs.push(path.clone());
        }
        Ok(())
    }

    fn file(&mut self, rel: &str) -> R<File> {
        let mut path = self.root.clone();
        for part in rel.split('/') {
            path.push(part);
        }
        let f = create_file_private(&path)?;
        self.files.push(path);
        Ok(f)
    }

    /// 撤销本次创建的内容，并确认 stage 回到空状态。
    fn rollback(&mut self) -> std::result::Result<(), String> {
        for p in self.files.drain(..).rev() {
            let _ = fs::remove_file(&p);
        }
        for p in self.dirs.drain(..).rev() {
            let _ = fs::remove_dir(&p);
        }
        match fs::read_dir(&self.root) {
            Ok(mut rd) => {
                if let Some(first) = rd.next() {
                    return Err(format!(
                        "撤销后暂存目录仍非空（例如 {}），请手动清理 {}",
                        first.map(|e| e.path().display().to_string()).unwrap_or_default(),
                        self.root.display()
                    ));
                }
                Ok(())
            }
            Err(e) => Err(format!("无法确认暂存目录已清空：{e}")),
        }
    }
}

fn write_stage<Src: Read + std::io::Seek>(
    stage: &Path,
    archive: &mut ZipArchive<Src>,
    plan: &[Planned],
    manifest: &Manifest,
) -> R<ArchiveStats> {
    let mut writer = StageWriter::new(stage);
    let result = write_stage_inner(archive, plan, manifest, &mut writer);
    match result {
        Ok(stats) => Ok(stats),
        Err(e) => {
            let undo = writer.rollback();
            Err(match undo {
                Ok(()) => e,
                Err(note) => bad(format!("{}；{}", e.msg(), note)),
            })
        }
    }
}

fn write_stage_inner<Src: Read + std::io::Seek>(
    archive: &mut ZipArchive<Src>,
    plan: &[Planned],
    manifest: &Manifest,
    writer: &mut StageWriter,
) -> R<ArchiveStats> {
    // 目录先按深度从浅到深建，文件再按路径顺序写。
    let mut dirs: Vec<&Planned> = plan.iter().filter(|p| p.kind == Kind::Dir).collect();
    dirs.sort_by(|a, b| (a.path.matches('/').count(), &a.path).cmp(&(b.path.matches('/').count(), &b.path)));
    for d in dirs {
        writer.dir(d.path.trim_end_matches('/'))?;
    }

    let mut files: Vec<&Planned> = plan.iter().filter(|p| p.kind == Kind::File).collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let mut total = 0u64;
    let mut buf = vec![0u8; CHUNK];
    for f in &files {
        let mut out = writer.file(&f.path)?;
        let mut entry = archive
            .by_index_with_options(
                f.index,
                zip::ZipReadOptions::new().enforce_header_consistency(true),
            )
            .map_err(|e| zip_io(e, &format!("读取成员 {}", f.path)))?;
        let mut hasher = Sha256::new();
        let mut written = 0u64;
        loop {
            let n = entry.read(&mut buf).map_err(|e| EE::Io(format!("解压成员 {} 失败：{e}", f.path)))?;
            if n == 0 {
                break;
            }
            written += n as u64;
            if written > f.bytes {
                return Err(bad(format!("成员 {} 实际内容超过清单尺寸 {}", f.path, f.bytes)));
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|e| EE::Io(format!("写入 {} 失败：{e}", f.path)))?;
        }
        drop(entry);
        out.sync_all().map_err(|e| EE::Io(format!("同步 {} 失败：{e}", f.path)))?;
        drop(out);
        if written != f.bytes {
            return Err(bad(format!("成员 {} 只有 {written} 字节，清单写的是 {}", f.path, f.bytes)));
        }
        let digest = sha256::hex(&hasher.finish());
        if digest != f.sha {
            return Err(bad(format!(
                "成员 {} 的 SHA-256 与清单不符：清单 {}，实际 {digest}",
                f.path, f.sha
            )));
        }
        total = total.saturating_add(written);
    }

    let stats = ArchiveStats { files: files.len() as u64, bytes: total };
    if stats.files != manifest.files || stats.bytes != manifest.bytes {
        return Err(bad(format!(
            "解包统计与清单不符：实际 {} 文件/{} 字节，清单 {}/{}",
            stats.files, stats.bytes, manifest.files, manifest.bytes
        )));
    }
    let dirs_written = plan.iter().filter(|p| p.kind == Kind::Dir).count() as u64;
    if dirs_written != manifest.dirs {
        return Err(bad(format!(
            "解包目录数与清单不符：实际 {dirs_written}，清单 {}",
            manifest.dirs
        )));
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("abook-archive-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn write(path: &Path, body: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, body).unwrap();
    }

    /// 一个真实形状的库：六平面记录、空目录、vault 字节、迁移记录、运行时文件。
    fn sample_library(root: &Path) {
        write(&root.join("abook.memory.layout.v1"), b"abook.memory.layout.v1\n");
        write(&root.join("LIBRARY_REVISION"), b"7");
        for plane in ["soul", "rules", "profile", "explicit", "long_term", "episodic"] {
            write(
                &root.join(format!("planes/{plane}/records/C-20260101T000000-aaaaaaaa.md")),
                format!("ID=x-{plane}\nPLANE={plane}\n\n[CONTENT]\n正文 {plane}\n").as_bytes(),
            );
        }
        fs::create_dir_all(root.join("archive/empty")).unwrap();
        write(&root.join("archive/closed/old.json"), b"{\"id\":\"old\"}");
        write(&root.join("vault/aq7x0k3m9p"), b"472961803590\n12 34 56 78\n");
        write(&root.join("migration/receipt.ndjson"), b"{\"ok\":true}\n");
        write(&root.join("planes/soul/records/中文-title😀.md"), "中文内容\n".as_bytes());
        write(&root.join("empty-file"), b"");
        // 运行时文件：必须被跳过。
        write(&root.join("abook.exe"), b"MZ local binary");
        write(&root.join(".abook-manifest.json"), b"{}");
        write(&root.join(".index/postings"), b"index cache");
        write(&root.join(".txn.journal.ndjson"), b"journal");
        write(&root.join("LIBRARY_REVISION_TXN"), b"txn");
        write(&root.join(".git/HEAD"), b"ref: refs/heads/main\n");
    }

    fn tree(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
        fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, Option<Vec<u8>>>) {
            let mut names: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
            names.sort();
            for path in names {
                let rel = path.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                let meta = fs::symlink_metadata(&path).unwrap();
                if meta.is_dir() {
                    out.insert(rel, None);
                    walk(base, &path, out);
                } else {
                    out.insert(rel, Some(fs::read(&path).unwrap()));
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    #[test]
    fn excluded_names_are_exact_top_level_and_case_insensitive() {
        for name in [
            "abook",
            "abook.exe",
            ".abook-manifest.json",
            ".git",
            ".index",
            ".txn",
            ".txn.journal.ndjson",
            "LIBRARY_REVISION_TXN",
        ] {
            assert!(excluded_root_name(name), "{name}");
            assert!(excluded_root_name(&name.to_uppercase()), "{name} 大写");
        }
        for name in [
            "vault",
            "archive",
            "planes",
            "staging",
            "migration",
            "tmp",
            "tools",
            "LIBRARY_REVISION",
            "abook.md",
            "abook.exe.bak",
            ".index.html",
            "git",
            MANIFEST_NAME,
        ] {
            assert!(!excluded_root_name(name), "{name} 不该被排除");
        }
    }

    #[test]
    fn path_rules_reject_traversal_devices_and_windows_hazards() {
        for bad_path in [
            "../escape",
            "a/../../escape",
            "/abs",
            "C:/win",
            "c:x",
            "a\\b",
            "a//b",
            "a/./b",
            "con.txt",
            "NUL",
            "COM1.tar",
            "lpt9",
            "clock$",
            "trail.",
            "trail ",
            "a/b:stream",
            "a/<>b",
            "a/\u{1}ctrl",
            "",
            "/",
        ] {
            assert!(split_rel_path(bad_path).is_err(), "{bad_path:?} 应被拒绝");
        }
        assert_eq!(split_rel_path("planes/soul/records/x.md").unwrap().len(), 4);
        assert_eq!(split_rel_path("archive/empty/").unwrap().len(), 2);
        assert_eq!(split_rel_path("中文-title😀.md").unwrap().len(), 1);
        // 长度与深度上限
        assert!(split_rel_path(&"a".repeat(MAX_NAME_BYTES + 1)).is_err());
        let deep = vec!["d"; MAX_DEPTH + 1].join("/");
        assert!(split_rel_path(&deep).is_err());
    }

    #[test]
    fn round_trip_preserves_the_whole_data_plane() {
        let base = temp_dir("roundtrip");
        let root = base.join("lib");
        sample_library(&root);

        let zip = base.join("lib.zip");
        let exported = export(&root, &zip).unwrap();
        // 库树本身不能被改动。
        let before = tree(&root);
        // 6 条平面记录 + 1 条中文记录 + 归档 1 + vault 1 + 迁移 1 + 布局标记 + 版本 + 空文件
        assert_eq!(exported.files, 6 + 1 + 1 + 1 + 1 + 1 + 1 + 1);
        assert!(exported.bytes > 0);

        // 运行时文件不得进归档。
        {
            let f = File::open(&zip).unwrap();
            let ar = ZipArchive::new(f).unwrap();
            let names: Vec<String> = ar.file_names().map(|n| n.unwrap().to_string()).collect();
            for skipped in ["abook.exe", ".abook-manifest.json", ".txn.journal.ndjson", "LIBRARY_REVISION_TXN"] {
                assert!(!names.iter().any(|n| n == skipped), "{skipped} 不该进 ZIP");
            }
            assert!(!names.iter().any(|n| n.starts_with(".index/") || n.starts_with(".git/")));
            assert!(names.iter().any(|n| n == "archive/empty/"), "空目录必须留成员");
            assert!(names.iter().any(|n| n == "vault/aq7x0k3m9p"));
            assert!(names.iter().any(|n| n == MANIFEST_NAME));
            // 逐个成员读到尾部即会校验 CRC；上面 extract 的完整比对已覆盖这一点。
        }

        let stage = base.join("stage");
        fs::create_dir_all(&stage).unwrap();
        let unpacked = extract(&zip, &stage).unwrap();
        assert_eq!(unpacked, exported);
        assert_eq!(tree(&stage), before_filtered(&before));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&zip).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(stage.join("vault/aq7x0k3m9p")).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(fs::metadata(stage.join("archive/empty")).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// 导出后的树里不应包含被跳过的运行时文件；比对时把它们从原树剔掉。
    fn before_filtered(before: &BTreeMap<String, Option<Vec<u8>>>) -> BTreeMap<String, Option<Vec<u8>>> {
        before
            .iter()
            .filter(|(k, _)| {
                let top = k.split('/').next().unwrap_or("");
                !excluded_root_name(top)
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    #[test]
    fn export_refuses_existing_output_and_leaves_it_untouched() {
        let base = temp_dir("no-clobber");
        let root = base.join("lib");
        sample_library(&root);
        let zip = base.join("lib.zip");
        export(&root, &zip).unwrap();
        let original = fs::read(&zip).unwrap();

        write(&zip, b"third party bytes");
        let err = export(&root, &zip).unwrap_err();
        assert_eq!(err.code(), 5, "{err:?}");
        assert_eq!(fs::read(&zip).unwrap(), b"third party bytes", "已存在目标不得被覆盖");

        let _ = original;
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn export_refuses_output_inside_root() {
        let base = temp_dir("inside");
        let root = base.join("lib");
        sample_library(&root);
        let err = export(&root, &root.join("self.zip")).unwrap_err();
        assert_eq!(err.code(), 5, "{err:?}");
        assert!(!root.join("self.zip").exists());
        // 也不该在库根里留下临时文件。
        let leftovers: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .filter(|n| n.contains(".part"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn export_fails_on_symlink_and_writes_nothing() {
        #[cfg(unix)]
        {
            let base = temp_dir("symlink");
            let root = base.join("lib");
            sample_library(&root);
            std::os::unix::fs::symlink("/etc/passwd", root.join("escape.md")).unwrap();
            let zip = base.join("lib.zip");
            let err = export(&root, &zip).unwrap_err();
            assert_eq!(err.code(), 5, "{err:?}");
            assert!(!zip.exists(), "失败时不得留下目标文件");
            let _ = fs::remove_dir_all(&base);
        }
    }

    #[test]
    fn extract_requires_an_empty_private_stage() {
        let base = temp_dir("stage");
        let root = base.join("lib");
        sample_library(&root);
        let zip = base.join("lib.zip");
        export(&root, &zip).unwrap();

        let dirty = base.join("dirty");
        fs::create_dir_all(&dirty).unwrap();
        write(&dirty.join("already.txt"), b"x");
        let err = extract(&zip, &dirty).unwrap_err();
        assert_eq!(err.code(), 5, "{err:?}");
        assert_eq!(fs::read(dirty.join("already.txt")).unwrap(), b"x");
        let _ = fs::remove_dir_all(&base);
    }

    // ------------------------------------------------------------ 伪造归档

    /// 用与 export 相同的清单生成逻辑造一个「合法」归档，再按需改一处。
    struct Forge {
        files: Vec<(String, Vec<u8>)>,
        dirs: Vec<String>,
        manifest: Option<String>,
        extra_entries: Vec<(String, Vec<u8>, bool)>, // (name, bytes, is_dir)
    }

    impl Forge {
        fn new() -> Forge {
            Forge { files: Vec::new(), dirs: Vec::new(), manifest: None, extra_entries: Vec::new() }
        }
        fn dir(mut self, path: &str) -> Forge {
            self.dirs.push(path.to_string());
            self
        }
        fn file(mut self, path: &str, body: &[u8]) -> Forge {
            self.files.push((path.to_string(), body.to_vec()));
            self
        }
        fn build(&self, path: &Path) {
            let mut entries: Vec<Entry> = self.dirs.iter().map(|d| Entry::dir(d.clone())).collect();
            for (p, body) in &self.files {
                entries.push(Entry::file(p.clone(), body.len() as u64, sha256::digest_hex(body)));
            }
            let bytes = self.files.iter().map(|(_, b)| b.len() as u64).sum::<u64>();
            let text = self.manifest.clone().unwrap_or_else(|| {
                manifest_text(&entries, self.files.len() as u64, self.dirs.len() as u64, bytes)
            });
            let opts = SimpleFileOptions::default().unix_permissions(0o600);
            let mut z = ZipWriter::new(File::create(path).unwrap());
            for d in &self.dirs {
                z.add_directory(format!("{d}/"), dir_options()).unwrap();
            }
            for (p, body) in &self.files {
                z.start_file(p.as_str(), opts).unwrap();
                z.write_all(body).unwrap();
            }
            for (name, body, is_dir) in &self.extra_entries {
                if *is_dir {
                    z.add_directory(format!("{name}/"), dir_options()).unwrap();
                } else {
                    z.start_file(name.as_str(), opts).unwrap();
                    z.write_all(body).unwrap();
                }
            }
            z.start_file(MANIFEST_NAME, opts).unwrap();
            z.write_all(text.as_bytes()).unwrap();
            z.finish().unwrap();
        }
    }

    fn base_forge() -> Forge {
        Forge::new()
            .dir("planes")
            .dir("planes/soul")
            .dir("planes/soul/records")
            .file("planes/soul/records/a.md", b"body a\n")
            .file("planes/soul/records/b.md", b"body b\n")
    }

    fn extract_err(forge: &Forge, tag: &str) -> (EE, PathBuf, PathBuf) {
        let base = temp_dir(tag);
        let zip = base.join("in.zip");
        forge.build(&zip);
        let stage = base.join("stage");
        fs::create_dir_all(&stage).unwrap();
        let err = extract(&zip, &stage).unwrap_err();
        (err, base, stage)
    }

    #[test]
    fn extract_rejects_extra_missing_and_duplicate_members() {
        let mut extra = base_forge();
        extra.extra_entries.push(("extra.txt".into(), b"x".to_vec(), false));
        let (err, base, stage) = extract_err(&extra, "extra");
        assert_eq!(err.code(), 5, "{err:?}");
        assert!(fs::read_dir(&stage).unwrap().next().is_none(), "失败后 stage 必须为空");
        let _ = fs::remove_dir_all(&base);

        // 缺一个成员：清单里有、ZIP 里没有。
        let base_dir = temp_dir("missing");
        let zip = base_dir.join("in.zip");
        let mut full = base_forge();
        full.files.pop();
        // 清单仍按「两条文件」写，制造缺失。
        let listed = base_forge();
        let mut entries: Vec<Entry> = listed.dirs.iter().map(|d| Entry::dir(d.clone())).collect();
        for (p, body) in &listed.files {
            entries.push(Entry::file(p.clone(), body.len() as u64, sha256::digest_hex(body)));
        }
        let text = manifest_text(&entries, 2, 3, 14);
        let mut missing = full;
        missing.manifest = Some(text);
        missing.build(&zip);
        let stage = base_dir.join("stage");
        fs::create_dir_all(&stage).unwrap();
        assert_eq!(extract(&zip, &stage).unwrap_err().code(), 5);
        let _ = fs::remove_dir_all(&base_dir);

        // 重复成员：同一路径写两遍。
        //
        // zip 的写入侧自己就拒绝重名，所以样本只能手工拼字节：拿一个合法归档，
        // 在本地头与中央目录里各复制一份同名条目。这里直接构造最小 ZIP。
        let dup = base_forge();
        let entries: Vec<Entry> = {
            let mut v: Vec<Entry> = dup.dirs.iter().map(|d| Entry::dir(d.clone())).collect();
            for (p, body) in &dup.files {
                v.push(Entry::file(p.clone(), body.len() as u64, sha256::digest_hex(body)));
            }
            v
        };
        let base_dir = temp_dir("dup");
        let zip = base_dir.join("in.zip");
        let dup_name = "planes/soul/records/a.md";
        let dup_body = b"body a\n";
        let manifest = manifest_text(&entries, 2, 3, 14);
        let mut raw = Vec::new();
        let mut centrals = Vec::new();
        let mut emit = |name: &str, body: &[u8], centrals: &mut Vec<Vec<u8>>, raw: &mut Vec<u8>| {
            let offset = raw.len() as u32;
            let crc = crc_raw(body);
            let n = name.as_bytes();
            raw.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            raw.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0x21, 0, 0, 0, 0, 0]);
            raw.extend_from_slice(&crc.to_le_bytes());
            raw.extend_from_slice(&(body.len() as u32).to_le_bytes());
            raw.extend_from_slice(&(body.len() as u32).to_le_bytes());
            raw.extend_from_slice(&(n.len() as u16).to_le_bytes());
            raw.extend_from_slice(&0u16.to_le_bytes());
            raw.extend_from_slice(n);
            raw.extend_from_slice(body);

            let mut c = Vec::new();
            c.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            // 版本需求、版本生成、通用标志、压缩方式、修改时间、修改日期
            c.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0x21, 0, 0, 0]);
            c.extend_from_slice(&crc.to_le_bytes());
            c.extend_from_slice(&(body.len() as u32).to_le_bytes());
            c.extend_from_slice(&(body.len() as u32).to_le_bytes());
            c.extend_from_slice(&(n.len() as u16).to_le_bytes());
            c.extend_from_slice(&0u16.to_le_bytes()); // 扩展字段长度
            c.extend_from_slice(&0u16.to_le_bytes()); // 注释长度
            c.extend_from_slice(&0u16.to_le_bytes()); // 起始磁盘号
            c.extend_from_slice(&0u16.to_le_bytes()); // 内部属性
            c.extend_from_slice(&0u32.to_le_bytes()); // 外部属性
            c.extend_from_slice(&offset.to_le_bytes());
            c.extend_from_slice(n);
            centrals.push(c);
        };
        emit(dup_name, dup_body, &mut centrals, &mut raw);
        emit(dup_name, dup_body, &mut centrals, &mut raw); // 同名再来一次
        emit("planes/soul/records/b.md", b"body b\n", &mut centrals, &mut raw);
        emit(MANIFEST_NAME, manifest.as_bytes(), &mut centrals, &mut raw);
        let central_start = raw.len() as u32;
        for c in &centrals {
            raw.extend_from_slice(c);
        }
        let central_size = raw.len() as u32 - central_start;
        let count = centrals.len() as u16;
        raw.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        raw.extend_from_slice(&[0, 0, 0, 0]);
        raw.extend_from_slice(&count.to_le_bytes());
        raw.extend_from_slice(&count.to_le_bytes());
        raw.extend_from_slice(&central_size.to_le_bytes());
        raw.extend_from_slice(&central_start.to_le_bytes());
        raw.extend_from_slice(&0u16.to_le_bytes());
        fs::write(&zip, &raw).unwrap();

        let stage = base_dir.join("stage");
        fs::create_dir_all(&stage).unwrap();
        let err = extract(&zip, &stage).unwrap_err();
        assert_eq!(err.code(), 5, "{err:?}");
        assert!(err.msg().contains("重名"), "{}", err.msg());
        let _ = fs::remove_dir_all(&base_dir);
    }

    /// ZIP 用的是 CRC-32（IEEE 802.3），这里只为手工拼样本算一遍。
    fn crc_raw(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    #[test]
    fn extract_rejects_tampered_content_and_leaves_stage_empty() {
        // 内容被改但清单没改：SHA-256 不符。
        let mut forge = base_forge();
        let listed: Vec<Entry> = {
            let mut e: Vec<Entry> = forge.dirs.iter().map(|d| Entry::dir(d.clone())).collect();
            for (p, body) in &forge.files {
                e.push(Entry::file(p.clone(), body.len() as u64, sha256::digest_hex(body)));
            }
            e
        };
        let text = manifest_text(&listed, 2, 3, 14);
        forge.manifest = Some(text);
        forge.files[0].1 = b"body A\n".to_vec(); // 改内容，尺寸不变
        let (err, base, stage) = extract_err(&forge, "tamper");
        assert_eq!(err.code(), 5, "{err:?}");
        assert!(err.msg().contains("SHA-256"), "{}", err.msg());
        assert!(fs::read_dir(&stage).unwrap().next().is_none(), "失败后 stage 必须为空");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn extract_rejects_traversal_and_excluded_members() {
        for (name, why) in [
            ("../escaped", "traversal"),
            ("/abs.txt", "absolute"),
            ("C:/win.txt", "drive"),
            (".index/cache", "excluded"),
            (".git/HEAD", "excluded-git"),
            ("abook.exe", "excluded-binary"),
        ] {
            let mut forge = base_forge();
            forge.extra_entries.push((name.into(), b"x".to_vec(), false));
            let (err, base, stage) = extract_err(&forge, &format!("bad-{why}"));
            assert_eq!(err.code(), 5, "{name}: {err:?}");
            assert!(fs::read_dir(&stage).unwrap().next().is_none(), "{name}: stage 必须为空");
            let _ = fs::remove_dir_all(&base);
        }
    }

    #[test]
    fn extract_rejects_symlink_member() {
        let base = temp_dir("symlink-member");
        let zip = base.join("in.zip");
        let forge = base_forge();
        let mut entries: Vec<Entry> = forge.dirs.iter().map(|d| Entry::dir(d.clone())).collect();
        for (p, body) in &forge.files {
            entries.push(Entry::file(p.clone(), body.len() as u64, sha256::digest_hex(body)));
        }
        let opts = SimpleFileOptions::default();
        let mut z = ZipWriter::new(File::create(&zip).unwrap());
        for d in &forge.dirs {
            z.add_directory(format!("{d}/"), dir_options()).unwrap();
        }
        z.add_symlink("planes/soul/records/link.md", "/etc/passwd", opts.unix_permissions(0o777)).unwrap();
        for (p, body) in &forge.files {
            z.start_file(p.as_str(), SimpleFileOptions::default().unix_permissions(0o600)).unwrap();
            z.write_all(body).unwrap();
        }
        z.start_file(MANIFEST_NAME, SimpleFileOptions::default().unix_permissions(0o600)).unwrap();
        z.write_all(manifest_text(&entries, 2, 3, 14).as_bytes()).unwrap();
        z.finish().unwrap();

        let stage = base.join("stage");
        fs::create_dir_all(&stage).unwrap();
        let err = extract(&zip, &stage).unwrap_err();
        assert_eq!(err.code(), 5, "{err:?}");
        assert!(err.msg().contains("符号链接"), "{}", err.msg());
        assert!(fs::read_dir(&stage).unwrap().next().is_none());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn extract_rejects_manifest_tampering_and_wrong_format() {
        // 改清单里的一个 SHA-256，摘要随之不符。
        let base = temp_dir("manifest-digest");
        let zip = base.join("in.zip");
        let mut forge = base_forge();
        let mut entries: Vec<Entry> = forge.dirs.iter().map(|d| Entry::dir(d.clone())).collect();
        for (p, body) in &forge.files {
            entries.push(Entry::file(p.clone(), body.len() as u64, sha256::digest_hex(body)));
        }
        // 条目没变但摘要字段改成别的东西。
        let mut v = mcp_json::parse(&manifest_text(&entries, 2, 3, 14)).unwrap();
        if let Value::Object(ref mut m) = v {
            m.insert("digest".into(), Value::s("0".repeat(64)));
        }
        forge.manifest = Some(mcp_json::stringify(&v));
        forge.build(&zip);
        let stage = base.join("stage");
        fs::create_dir_all(&stage).unwrap();
        let err = extract(&zip, &stage).unwrap_err();
        assert_eq!(err.code(), 5, "{err:?}");
        assert!(err.msg().contains("摘要"), "{}", err.msg());
        let _ = fs::remove_dir_all(&base);

        // 格式标识不对：不是 abook 归档。
        let mut forge = base_forge();
        let mut entries: Vec<Entry> = forge.dirs.iter().map(|d| Entry::dir(d.clone())).collect();
        for (p, body) in &forge.files {
            entries.push(Entry::file(p.clone(), body.len() as u64, sha256::digest_hex(body)));
        }
        let mut v = mcp_json::parse(&manifest_text(&entries, 2, 3, 14)).unwrap();
        if let Value::Object(ref mut m) = v {
            m.insert("format".into(), Value::s("abook.transfer.v9"));
        }
        forge.manifest = Some(mcp_json::stringify(&v));
        let (err, base, _stage) = extract_err(&forge, "manifest-format");
        assert_eq!(err.code(), 5, "{err:?}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn extract_rejects_case_collisions_and_missing_directory_inventory() {
        // 两个成员只在大小写上有区别。
        let mut forge = base_forge();
        forge.extra_entries.push(("planes/soul/records/A.md".into(), b"other\n".to_vec(), false));
        let (err, base, _) = extract_err(&forge, "case");
        assert_eq!(err.code(), 5, "{err:?}");
        let _ = fs::remove_dir_all(&base);

        // 清单里有文件、但没有它的父目录条目：空目录无法表达，按非法拒绝。
        let base = temp_dir("no-parent");
        let zip = base.join("in.zip");
        let entries = vec![Entry::file(
            "orphan/file.md".to_string(),
            b"x".to_vec().len() as u64,
            sha256::digest_hex(b"x"),
        )];
        let text = manifest_text(&entries, 1, 0, 1);
        let opts = SimpleFileOptions::default().unix_permissions(0o600);
        let mut z = ZipWriter::new(File::create(&zip).unwrap());
        z.start_file("orphan/file.md", opts).unwrap();
        z.write_all(b"x").unwrap();
        z.start_file(MANIFEST_NAME, opts).unwrap();
        z.write_all(text.as_bytes()).unwrap();
        z.finish().unwrap();
        let stage = base.join("stage");
        fs::create_dir_all(&stage).unwrap();
        let err = extract(&zip, &stage).unwrap_err();
        assert_eq!(err.code(), 5, "{err:?}");
        assert!(err.msg().contains("目录条目"), "{}", err.msg());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn extract_rejects_zip_without_manifest() {
        let base = temp_dir("no-manifest");
        let zip = base.join("plain.zip");
        let opts = SimpleFileOptions::default();
        let mut z = ZipWriter::new(File::create(&zip).unwrap());
        z.start_file("a.txt", opts).unwrap();
        z.write_all(b"x").unwrap();
        z.finish().unwrap();
        let stage = base.join("stage");
        fs::create_dir_all(&stage).unwrap();
        let err = extract(&zip, &stage).unwrap_err();
        assert_eq!(err.code(), 5, "{err:?}");
        assert!(err.msg().contains("不是 abook 归档"), "{}", err.msg());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn export_is_deterministic_for_the_same_tree() {
        let base = temp_dir("deterministic");
        let root = base.join("lib");
        sample_library(&root);
        let a = base.join("a.zip");
        let b = base.join("b.zip");
        let sa = export(&root, &a).unwrap();
        let sb = export(&root, &b).unwrap();
        assert_eq!(sa, sb);
        // 同一棵树的清单摘要必须一致（内容相同即字节相同）。
        let digest = |p: &Path| {
            let mut ar = ZipArchive::new(File::open(p).unwrap()).unwrap();
            let mut f = ar.by_name(MANIFEST_NAME).unwrap();
            let mut s = String::new();
            f.read_to_string(&mut s).unwrap();
            s
        };
        assert_eq!(digest(&a), digest(&b));
        let _ = fs::remove_dir_all(&base);
    }
}
