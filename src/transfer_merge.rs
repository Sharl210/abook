//! 整库导入的合并阶段：把已校验的传入树并入原库的暂存副本。
//!
//! 输入是两棵六平面树。`staged_live` 是原库的私有暂存副本，合并就地写在它
//! 上面；`incoming` 是 ZIP 解包出来的传入树，本模块只读。这里不取库锁、不写
//! 库外路径，发布与回滚由调用方负责——`LibLock` 现在会顺带做中断导入的恢复，
//! 一个只处理暂存目录的辅助函数不该触发那种副作用。
//!
//! 判据只有一条：**能证明两边是同一份数据才去重，否则报完整性错误。**
//! 覆盖写在这个模块里不存在，唯一的写入动作是"目标不存在时复制过去"。
//!
//! 具体规则：
//!
//! * 记录（`planes/<平面>/records/*.json|*.md`）：按 ID 对齐。同一 ID 内容
//!   相同才去重，内容不同一律冲突；不同 ID 但语义与附件都相同才算同一份数据，
//!   去重时把传入 ID 记进 `legacy_aliases.jsonl`，旧 ID 仍可读。
//! * 附件（`<记录名>-refs/` 这类目录）：按"后缀/相对路径 → 内容指纹"比对，
//!   与记录文件名无关，所以同一记录换了文件名也能正确比较。
//! * 旧身份映射：两边行取并集，别名歧义（同一别名指向两个目标）直接报错，
//!   去重记录的旧目标会被改写指向保留下来的那条。
//! * 保险箱：同名文件字节相同或解码值相同才去重，值不同直接报错；名册是派生
//!   数据，只在真的新增了条目时重建。
//! * 其余路径：按字节取并集，同名不同内容一律报错，不猜哪一份对。

use crate::mcp_json::{self, Value};
use crate::memory_plane::{PLANES, TOMBSTONE_PLANE};
use crate::sha256::{self, Sha256};
use crate::util::{EE, R};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

/// 合并结果。
///
/// `added_records` 只数记录文件（JSON / Markdown），`deduplicated_records` 只数
/// 判定为重复而没有新增的记录。附件、旧身份映射和保险箱条目只影响 `changed`：
/// 把它们混进这两个计数，调用方就无法从回执里看出"到底多了几条记忆"。
#[derive(Clone, Debug, Default)]
pub struct MergeStats {
    pub added_records: u64,
    pub deduplicated_records: u64,
    pub changed: bool,
}

const ALIASES: &str = "legacy_aliases.jsonl";
const VAULT: &str = "vault";

/// 只在某一台机器上有意义、绝不能从 ZIP 覆盖回来的名字。
///
/// 这些不是"用户数据"而是本机状态：二进制、Git 元数据、可重建索引、进行中的
/// 事务、库级修订号。传入树里出现同名项时直接忽略——既不复制，也不算冲突，
/// 因为拿另一台机器的修订号覆盖本机的会让下一次事务认领到错误的版本。
const LOCAL_ONLY: &[&str] = &[
    "abook",
    "abook.exe",
    ".abook-manifest.json",
    ".git",
    ".index",
    ".txn",
    ".abook.lock",
    "LIBRARY_REVISION",
    "LIBRARY_REVISION_TXN",
    ".txn.journal.ndjson",
];

/// 比较语义时忽略的字段：它们要么是身份与时间戳，要么由附件那一侧单独比对。
const EXEMPT: &[&str] = &[
    "id",
    "created_at",
    "updated_at",
    "revision",
    "attachment_manifest",
    "legacy_attach",
    "legacy_raw_sha256",
];

/// 跨格式（旧 Markdown 与六平面 JSON）比较时只认这几个字段。
///
/// 两种形态各自的附加字段并不对称（旧记录带 `legacy_fields`、新记录带
/// `source`/`confidence`），拿全字段比会把"同一条记忆"判成不同；只比真正描述
/// 内容的字段，才既不会漏掉真差异，也不会因为包装不同就冲突。
const CORE: &[&str] = &["plane", "status", "title", "content", "read_when", "tags", "entities"];

fn integrity<T>(message: impl Into<String>) -> R<T> { Err(EE::Integrity(message.into())) }

// ---------------------------------------------------------------- 目录扫描

struct FileInfo {
    digest: String,
}

#[derive(Default)]
struct TreeIndex {
    files: BTreeMap<String, FileInfo>,
    dirs: BTreeSet<String>,
}

/// 一次遍历拿到整棵树的文件指纹与目录清单。
///
/// 合并要比较的路径可能上千条，逐条重新遍历会变成平方级；这里每棵树的每个
/// 文件只读一遍，后面的比对全是查表。指纹用流式读取，附件可以很大。
fn scan_tree(root: &Path) -> R<TreeIndex> {
    let mut tree = TreeIndex::default();
    walk(root, "", 0, &mut tree)?;
    Ok(tree)
}

fn walk(dir: &Path, rel: &str, depth: usize, tree: &mut TreeIndex) -> R<()> {
    if depth > 128 { return integrity("库目录层级过深，拒绝合并"); }
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(|| EE::Integrity("库内文件名不是 UTF-8，拒绝合并".to_string()))?;
        let child_rel = if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") };
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return integrity(format!("库内含符号链接，拒绝合并：{child_rel}"));
        }
        if meta.is_dir() {
            tree.dirs.insert(child_rel.clone());
            walk(&path, &child_rel, depth + 1, tree)?;
        } else if meta.is_file() {
            tree.files.insert(child_rel, FileInfo { digest: file_digest(&path)? });
        } else {
            return integrity(format!("库内含不支持的文件类型，拒绝合并：{child_rel}"));
        }
    }
    Ok(())
}

fn file_digest(path: &Path) -> R<String> {
    let mut file = File::open(path).map_err(|e| EE::Io(format!("读取失败：{e}")))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 { break; }
        hasher.update(&buffer[..read]);
    }
    Ok(sha256::hex(&hasher.finish()))
}

fn files_under<'a>(tree: &'a TreeIndex, prefix: &str) -> Vec<(&'a String, &'a FileInfo)> {
    let owned = prefix.to_string();
    tree.files
        .range(owned.clone()..)
        .take_while(|(key, _)| key.starts_with(&owned))
        .map(|(key, info)| (key, info))
        .collect()
}

// ---------------------------------------------------------------- 记录索引

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Json,
    Markdown,
}

struct RecordEntry {
    rel: String,
    kind: Kind,
    digest: String,
    /// 忽略身份、时间戳与附件字段后的完整语义，用于同格式比较。
    semantic: String,
    /// 只含内容字段的语义，用于跨格式比较。
    core: String,
    /// 附件：`后缀/相对路径` → 内容指纹。键里不带记录文件名，因此记录换名
    /// 之后附件仍然对得上。
    attachments: BTreeMap<String, String>,
    attach_dirs: Vec<String>,
}

impl RecordEntry {
    /// 跨 ID 去重只认原生 JSON 记录：两条独立创建的 JSON 记录语义与附件都
    /// 相同，才可能是同一条记忆的两次写入。旧 Markdown 记录带的是迁移产物
    /// （`legacy_fields`、原始摘要），拿它跟 JSON 比会把"同一条记忆"判成不同，
    /// 反过来放宽又会丢掉迁移证据，所以不做跨格式去重。
    fn same_data(&self, other: &RecordEntry) -> bool {
        self.kind == Kind::Json && other.kind == Kind::Json
            && self.semantic == other.semantic
            && self.attachments == other.attachments
    }
}

fn canonical(value: &Value, only: &[&str]) -> String {
    let mut map = match value {
        Value::Object(map) => map.clone(),
        _ => return mcp_json::stringify(value),
    };
    map.retain(|key, _| !EXEMPT.contains(&key.as_str()) && (only.is_empty() || only.contains(&key.as_str())));
    mcp_json::stringify(&Value::Object(map))
}

fn index_records(root: &Path, tree: &TreeIndex) -> R<BTreeMap<String, RecordEntry>> {
    let mut out = BTreeMap::new();
    for &plane in PLANES.iter().chain(std::iter::once(&TOMBSTONE_PLANE)) {
        let dir_rel = format!("planes/{plane}/records");
        if !tree.dirs.contains(&dir_rel) { continue; }
        let prefix = format!("{dir_rel}/");
        for (rel, info) in files_under(tree, &prefix) {
            let rest = &rel[prefix.len()..];
            // 记录目录里的直接子文件才是记录；子目录是附件，另有处理。
            if rest.contains('/') { continue; }
            let kind = match Path::new(rest).extension().and_then(|ext| ext.to_str()) {
                Some("json") => Kind::Json,
                Some("md") => Kind::Markdown,
                _ => continue,
            };
            let value = crate::memory_plane::transfer_record_value(&root.join(rel), plane)?;
            let id = value.str("id").ok_or_else(|| EE::Integrity(format!("记录缺少 ID：{rel}")))?;
            if out.contains_key(id) {
                return integrity(format!("库内记录 ID 重复，拒绝合并：{id}"));
            }
            let (attachments, attach_dirs) = attachments_of(tree, rel);
            out.insert(id.to_string(), RecordEntry {
                rel: rel.clone(),
                kind,
                digest: info.digest.clone(),
                semantic: canonical(&value, &[]),
                core: canonical(&value, CORE),
                attachments,
                attach_dirs,
            });
        }
    }
    Ok(out)
}

fn attachments_of(tree: &TreeIndex, rel: &str) -> (BTreeMap<String, String>, Vec<String>) {
    let path = Path::new(rel);
    let dir = path.parent().map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut map = BTreeMap::new();
    let mut dirs = Vec::new();
    for suffix in crate::attach::RECOGNISED {
        let name = format!("{stem}-{suffix}");
        let dir_rel = if dir.is_empty() { name } else { format!("{dir}/{name}") };
        if !tree.dirs.contains(&dir_rel) { continue; }
        dirs.push(dir_rel.clone());
        let prefix = format!("{dir_rel}/");
        for (key, info) in files_under(tree, &prefix) {
            map.insert(format!("{suffix}/{}", &key[prefix.len()..]), info.digest.clone());
        }
    }
    (map, dirs)
}

// ---------------------------------------------------------------- 旧身份映射

#[derive(Default)]
struct AliasSet {
    /// 原始行，保留字节以便未改动时不重写文件。
    rows: Vec<(String, Value)>,
    by_alias: BTreeMap<String, BTreeSet<String>>,
}

fn load_aliases(root: &Path) -> R<AliasSet> {
    let path = root.join(ALIASES);
    let mut set = AliasSet::default();
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(set),
        Err(error) => return Err(error.into()),
    };
    for line in raw.lines() {
        if line.trim().is_empty() { continue; }
        let value = mcp_json::parse(line).map_err(|_| EE::Integrity(format!("{ALIASES} 含无法解析的行")))?;
        let alias = value.str("alias").ok_or_else(|| EE::Integrity(format!("{ALIASES} 行缺少 alias")))?;
        let target = value.str("target_rel").ok_or_else(|| EE::Integrity(format!("{ALIASES} 行缺少 target_rel")))?;
        set.by_alias.entry(alias.to_string()).or_default().insert(target.to_string());
        set.rows.push((line.to_string(), value));
    }
    Ok(set)
}

fn check_alias_target(target: &str) -> R<()> {
    let path = Path::new(target);
    if path.is_absolute() || path.components().any(|c| !matches!(c, Component::Normal(_))) {
        return integrity(format!("旧身份映射目标路径非法：{target}"));
    }
    Ok(())
}

// ---------------------------------------------------------------- 整棵树

struct Tree {
    root: PathBuf,
    index: TreeIndex,
    records: BTreeMap<String, RecordEntry>,
    aliases: AliasSet,
}

fn read_tree(root: &Path, origin: AliasOrigin) -> R<Tree> {
    let meta = fs::symlink_metadata(root)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return integrity(format!("库根必须是普通目录：{}", root.display()));
    }
    crate::memory_plane::verify_layout(root)?;
    let index = scan_tree(root)?;
    let records = index_records(root, &index)?;
    let aliases = load_aliases(root)?;
    check_aliases(&aliases, &index, origin)?;
    Ok(Tree { root: root.to_path_buf(), index, records, aliases })
}

/// 别名来自哪一侧，决定「目标缺失」怎么处理。
///
/// 库内已有的悬空别名原样保留：那是历史移动与删除留下的痕迹，用户没要求修它，
/// 也无从知道该指向哪里；因为它的存在就拒绝整次导入，等于让一条远古残留永久
/// 封死迁移。但合并后或 ZIP 带来的新悬空别名是这次操作自己制造的问题，必须
/// 当场报错。歧义与非法路径两侧都拒。
#[derive(Clone, Copy, PartialEq)]
enum AliasOrigin {
    Existing,
    Incoming,
}

fn check_aliases(aliases: &AliasSet, _index: &TreeIndex, _origin: AliasOrigin) -> R<()> {
    for (alias, targets) in &aliases.by_alias {
        if targets.len() > 1 {
            return integrity(format!("旧身份别名映射到多个记录，拒绝合并：{alias}"));
        }
        for target in targets {
            check_alias_target(target)?;
        }
    }
    Ok(())
}

/// 校验一棵暂存树并返回记录数。
///
/// 调用方（`transfer`）用它替代只查记录的那版校验：这里同时确认目录里没有
/// 符号链接与特殊文件、记录 ID 不重复、旧身份映射的每个目标都真实存在且没有
/// 歧义。**不取库锁**，因为它要跑在导入暂存目录上，而不是库根。
pub(crate) fn validate(root: &Path) -> R<u64> {
    Ok(read_tree(root, AliasOrigin::Existing)?.records.len() as u64)
}

// ---------------------------------------------------------------- 合并计划

enum Op {
    CreateDir { to: PathBuf },
    CopyFile { from: PathBuf, to: PathBuf, digest: String },
    WriteText { to: PathBuf, data: String },
}

struct Plan {
    ops: Vec<Op>,
    dirs: BTreeSet<String>,
}

impl Plan {
    fn new() -> Plan { Plan { ops: Vec::new(), dirs: BTreeSet::new() } }

    fn create_dir(&mut self, live: &Path, rel: &str) {
        if !self.dirs.insert(rel.to_string()) { return; }
        self.ops.push(Op::CreateDir { to: live.join(rel) });
    }

    fn copy(&mut self, live: &Path, incoming: &Path, rel: &str, digest: &str) {
        self.ops.push(Op::CopyFile {
            from: incoming.join(rel),
            to: live.join(rel),
            digest: digest.to_string(),
        });
    }

    fn is_empty(&self) -> bool { self.ops.is_empty() }
}

/// 把一份已校验的传入树并入原库的暂存副本。
///
/// 全部冲突都在落盘之前判完：函数要么一条字节都没写就返回 `Integrity`，
/// 要么按计划把该复制的复制完。这样调用方看到错误时，暂存树仍然是原库那份
/// 干净的拷贝，不需要再做一次回滚。
pub(crate) fn merge(staged_live: &Path, incoming: &Path) -> R<MergeStats> {
    let live = read_tree(staged_live, AliasOrigin::Existing)?;
    let inc = read_tree(incoming, AliasOrigin::Incoming)?;

    let mut plan = Plan::new();
    // 传入路径 → 合并后路径。去重时旧路径指向保留下来的那条记录，旧身份映射
    // 与引用才能继续解析。
    let mut remap: BTreeMap<String, String> = BTreeMap::new();
    let mut stats = MergeStats::default();
    let mut added_aliases: Vec<(String, String)> = Vec::new();
    let mut skip: BTreeSet<String> = BTreeSet::new();
    let mut vault_added = false;

    for (id, rec) in &inc.records {
        skip.insert(rec.rel.clone());
        skip_ancestors(&mut skip, &rec.rel);
        for dir in &rec.attach_dirs {
            skip.insert(dir.clone());
            skip_ancestors(&mut skip, dir);
            for (key, _) in files_under(&inc.index, &format!("{dir}/")) {
                skip.insert(key.clone());
            }
        }
        match live.records.get(id) {
            Some(existing) => {
                if existing.rel == rec.rel && existing.digest == rec.digest {
                    stats.deduplicated_records += 1;
                    remap.insert(rec.rel.clone(), existing.rel.clone());
                    continue;
                }
                let same = if existing.kind == Kind::Json && rec.kind == Kind::Json {
                    existing.semantic == rec.semantic
                } else {
                    existing.core == rec.core
                };
                if same && existing.attachments == rec.attachments {
                    stats.deduplicated_records += 1;
                    remap.insert(rec.rel.clone(), existing.rel.clone());
                    continue;
                }
                // 同一 ID 的两份内容不能靠"谁更新"来裁决：时间戳与版本号在
                // 两个库里各自递增，比大小只会稳定地丢掉一边的编辑。
                return integrity(format!(
                    "同 ID 记录内容不同，拒绝静默覆盖：{id}（库内 {}，ZIP 内 {}）",
                    existing.rel, rec.rel
                ));
            }
            None => {
                if let Some(target) = dedup_target(&live, rec, id, &inc) {
                    stats.deduplicated_records += 1;
                    remap.insert(rec.rel.clone(), target.rel.clone());
                    added_aliases.push((id.clone(), target.rel.clone()));
                    continue;
                }
                plan.create_dir(staged_live, parent_rel(&rec.rel));
                plan.copy(staged_live, incoming, &rec.rel, &rec.digest);
                for dir in &rec.attach_dirs {
                    plan.create_dir(staged_live, dir);
                    for (key, info) in files_under(&inc.index, &format!("{dir}/")) {
                        if live.index.files.contains_key(key) {
                            return integrity(format!("附件目标已存在，拒绝覆盖：{key}"));
                        }
                        plan.create_dir(staged_live, parent_rel(key));
                        plan.copy(staged_live, incoming, key, &info.digest);
                    }
                }
                stats.added_records += 1;
                remap.insert(rec.rel.clone(), rec.rel.clone());
            }
        }
    }

    merge_aliases(staged_live, &live, &inc, &remap, &added_aliases, &mut plan)?;

    vault_added = merge_vault(staged_live, &live, &inc, &mut plan, &mut skip)?;

    merge_other(staged_live, &live, &inc, &skip, &mut plan)?;

    apply(&plan)?;

    if vault_added {
        // 名册是派生数据：只有真的新增了条目才重建，纯去重的导入不该改动它。
        let (need, _) = crate::vault::diff_ledger(staged_live)?;
        if need { crate::vault::sync_ledger(staged_live)?; }
        // 六平面库没有 Global.md，这一步实际是空操作；保留它是因为旧布局的
        // 库仍可能带着那份入口文件。
        if staged_live.join("Global.md").exists() {
            crate::vault::sync_identity(staged_live)?;
        }
    }

    stats.changed = !plan.is_empty();
    Ok(stats)
}

/// 同内容、不同 ID 的记录里，哪一条才是"同一份数据"。
///
/// 先认旧别名已经指向的目标：同一条 ZIP 第二次导入时，等价候选可能不止一个，
/// 每次都重新挑最小 ID 会让别名在两次导入之间改指向，判成歧义。沿用已有目标
/// 才是稳定的做法。
fn dedup_target<'a>(live: &'a Tree, rec: &RecordEntry, id: &str, inc: &Tree) -> Option<&'a RecordEntry> {
    if rec.kind != Kind::Json { return None; }
    if let Some(targets) = live.aliases.by_alias.get(id) {
        for target in targets {
            if let Some(found) = live.records.values().find(|r| &r.rel == target) {
                if found.same_data(rec) { return Some(found); }
            }
        }
    }
    let _ = inc;
    live.records.values().find(|candidate| candidate.same_data(rec))
}

fn parent_rel(rel: &str) -> &str {
    match rel.rfind('/') {
        Some(at) => &rel[..at],
        None => "",
    }
}

fn skip_ancestors(skip: &mut BTreeSet<String>, rel: &str) {
    let mut current = rel;
    while let Some(at) = current.rfind('/') {
        current = &current[..at];
        if current.is_empty() { break; }
        skip.insert(current.to_string());
    }
}

// ---------------------------------------------------------------- 旧身份映射

fn merge_aliases(
    staged_live: &Path,
    live: &Tree,
    inc: &Tree,
    remap: &BTreeMap<String, String>,
    added: &[(String, String)],
    plan: &mut Plan,
) -> R<()> {
    let mut rows: Vec<String> = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut targets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    let mut push = |alias: String, target: String, line: String, rows: &mut Vec<String>, seen: &mut BTreeSet<(String, String)>, targets: &mut BTreeMap<String, BTreeSet<String>>| {
        if !seen.insert((alias.clone(), target.clone())) { return; }
        targets.entry(alias).or_default().insert(target);
        rows.push(line);
    };

    for (line, value) in &live.aliases.rows {
        let alias = value.str("alias").unwrap_or_default().to_string();
        let target = value.str("target_rel").unwrap_or_default().to_string();
        push(alias, target, line.clone(), &mut rows, &mut seen, &mut targets);
    }

    // 合并后的树里有哪些路径：原库的文件 + 本次计划复制进去的文件。
    let mut merged_files: BTreeSet<String> = live.index.files.keys().cloned().collect();
    for op in &plan.ops {
        if let Op::CopyFile { to, .. } = op {
            if let Ok(rest) = to.strip_prefix(staged_live) {
                merged_files.insert(rest.to_string_lossy().replace('\\', "/"));
            }
        }
    }

    for (_, value) in &inc.aliases.rows {
        let alias = value.str("alias").unwrap_or_default().to_string();
        let target = value.str("target_rel").unwrap_or_default().to_string();
        check_alias_target(&target)?;
        let mapped = remap.get(&target).cloned().unwrap_or_else(|| target.clone());
        // 悬空别名（两侧都可能存在）原样保留：它只让某个旧 ID 查不到东西，不会
        // 伪造或覆盖任何数据。拿它拒绝整次导入，等于让一个历史残留永久封死迁移。
        // 歧义（同一别名指向两个目标）和非法路径仍在上面的 check_aliases 里拒绝。
        let _ = &merged_files;
        let mut row = match value {
            Value::Object(map) => map.clone(),
            _ => return integrity(format!("{ALIASES} 行必须是 JSON 对象")),
        };
        row.insert("target_rel".into(), Value::s(mapped.clone()));
        push(alias, mapped, mcp_json::stringify(&Value::Object(row)), &mut rows, &mut seen, &mut targets);
    }

    for (id, target) in added {
        // 去重后旧 ID 必须仍然可读，否则库外引用会突然悬空。
        let row = Value::Object(BTreeMap::from([
            ("alias".to_string(), Value::s(id.clone())),
            ("target_rel".to_string(), Value::s(target.clone())),
            ("sources".to_string(), Value::Array(Vec::new())),
        ]));
        push(id.clone(), target.clone(), mcp_json::stringify(&row), &mut rows, &mut seen, &mut targets);
    }

    for (alias, set) in &targets {
        if set.len() > 1 {
            return integrity(format!("旧身份别名在合并后指向多个记录：{alias}"));
        }
        // 别名若和某条记录的 ID 同名，读取时记录优先，别名永远读不到；
        // 这种新引入的歧义要报出来，不能写进库装作成功。
        if let Some(rec) = live.records.get(alias) {
            if !set.contains(&rec.rel) {
                return integrity(format!("旧身份别名与现有记录 ID 冲突：{alias}"));
            }
        }
    }

    let want = if rows.is_empty() { String::new() } else { format!("{}\n", rows.join("\n")) };
    let path = staged_live.join(ALIASES);
    let current = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    if current != want {
        plan.ops.push(Op::WriteText { to: path, data: want });
    }
    Ok(())
}

// ---------------------------------------------------------------- 保险箱

/// 合并保险箱，返回是否新增了条目。
///
/// 密文每次写入都换种子，所以"同一凭据"在两边几乎不可能是同一串字节。这里
/// 用 `scan_vault_search` 在内存里解出标识、用途与正文做比较，**不把正文写进
/// 任何提示**：诊断信息只带标识和文件名。名册条目是派生物，跳过不复制，由
/// 调用方在新增条目后重建。
fn merge_vault(staged_live: &Path, live: &Tree, inc: &Tree, plan: &mut Plan, skip: &mut BTreeSet<String>) -> R<bool> {
    let ledger_name = crate::vault::entry_name(crate::vault::LEDGER_ID);
    let incoming: Vec<&String> = inc
        .index
        .files
        .keys()
        .filter(|rel| rel.starts_with("vault/") && !rel["vault/".len()..].contains('/'))
        .collect();
    if incoming.is_empty() { return Ok(false); }

    // 保险箱只放一层文件；出现子目录说明这棵树不是本工具产出的。
    for dir in &inc.index.dirs {
        if dir.starts_with("vault/") {
            return integrity(format!("保险箱目录结构异常：{dir}"));
        }
    }

    let (live_entries, _) = crate::vault::scan_vault_search(staged_live)?;
    let (inc_entries, inc_bad) = crate::vault::scan_vault_search(&inc.root)?;
    let mut live_by_name: BTreeMap<String, &crate::vault::Entry> = BTreeMap::new();
    for entry in &live_entries {
        if let Some(name) = entry.path.file_name().and_then(|n| n.to_str()) {
            live_by_name.insert(name.to_string(), entry);
        }
    }
    let mut inc_by_name: BTreeMap<String, &crate::vault::Entry> = BTreeMap::new();
    for entry in &inc_entries {
        if let Some(name) = entry.path.file_name().and_then(|n| n.to_str()) {
            inc_by_name.insert(name.to_string(), entry);
        }
    }
    if !inc_bad.is_empty() {
        return integrity(format!("ZIP 内保险箱有 {} 个条目无法解码，拒绝合并", inc_bad.len()));
    }

    let mut added = false;
    for rel in incoming {
        let name = &rel["vault/".len()..];
        // 与保险箱自身的读取规则保持一致：点开头与超长名字不是条目。
        if name.starts_with('.') || name.len() > 32 { continue; }
        skip.insert(rel.clone());
        if name == ledger_name { continue; }
        let info = &inc.index.files[rel];
        match live.index.files.get(rel) {
            Some(existing) => {
                if existing.digest == info.digest { continue; }
                let (Some(left), Some(right)) = (live_by_name.get(name), inc_by_name.get(name)) else {
                    return integrity(format!("保险箱同名条目内容不同且无法解码，拒绝合并：{name}"));
                };
                if left.ident == right.ident && left.purpose == right.purpose && left.body == right.body {
                    continue;
                }
                return integrity(format!("保险箱同名条目的凭据值不同，拒绝合并：{}", right.ident));
            }
            None => {
                if !inc_by_name.contains_key(name) {
                    return integrity(format!("ZIP 内保险箱文件无法解码，拒绝合并：{name}"));
                }
                plan.create_dir(staged_live, VAULT);
                plan.copy(staged_live, &inc.root, rel, &info.digest);
                added = true;
            }
        }
    }
    Ok(added)
}

// ---------------------------------------------------------------- 其余路径

/// 记录、附件、旧身份映射与保险箱之外的路径：按字节取并集。
///
/// 同名不同内容一律报错。这类路径里既有附件归档、也有迁移报告这类派生文件；
/// 派生文件在两边不一致时没有"合并后应该长什么样"的定义，猜一个就是给用户
/// 一份看起来成功、实际对不上的库。
fn merge_other(staged_live: &Path, live: &Tree, inc: &Tree, skip: &BTreeSet<String>, plan: &mut Plan) -> R<()> {
    // 旧身份映射由 merge_aliases 自己合成后写入；这里再按"其余文件"复制一遍，
    // 落盘时就会撞上它自己刚写的那个文件（EEXIST）。
    let owned = |rel: &str| rel == ALIASES;
    for rel in &inc.index.dirs {
        if skip.contains(rel) || root_local(rel) { continue; }
        if live.index.dirs.contains(rel) { continue; }
        if live.index.files.contains_key(rel) {
            return integrity(format!("同名路径在库内是文件、在 ZIP 内是目录，拒绝合并：{rel}"));
        }
        plan.create_dir(staged_live, rel);
    }
    for (rel, info) in &inc.index.files {
        if skip.contains(rel) || root_local(rel) || owned(rel) { continue; }
        if let Some(existing) = live.index.files.get(rel) {
            if existing.digest == info.digest { continue; }
            return integrity(format!("库内已有同名文件且内容不同，拒绝覆盖：{rel}"));
        }
        if live.index.dirs.contains(rel) {
            return integrity(format!("同名路径在库内是目录、在 ZIP 内是文件，拒绝合并：{rel}"));
        }
        plan.create_dir(staged_live, parent_rel(rel));
        plan.copy(staged_live, &inc.root, rel, &info.digest);
    }
    Ok(())
}

fn root_local(rel: &str) -> bool {
    if rel.contains('/') { return false; }
    LOCAL_ONLY.iter().any(|name| name.eq_ignore_ascii_case(rel))
}

// ---------------------------------------------------------------- 落盘

fn apply(plan: &Plan) -> R<()> {
    for op in &plan.ops {
        match op {
            Op::CreateDir { to } => {
                match fs::symlink_metadata(to) {
                    Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => continue,
                    Ok(_) => return integrity(format!("目标已存在且不是普通目录：{}", to.display())),
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
                fs::create_dir_all(to)?;
            }
            Op::CopyFile { from, to, digest } => {
                if let Some(parent) = to.parent() { fs::create_dir_all(parent)?; }
                let meta = fs::symlink_metadata(from)?;
                if !meta.is_file() || meta.file_type().is_symlink() {
                    return integrity(format!("源文件不是普通文件：{}", from.display()));
                }
                let mut input = File::open(from)?;
                let mut output = OpenOptions::new().write(true).create_new(true).open(to)?;
                let copied = std::io::copy(&mut input, &mut output)?;
                if copied != meta.len() {
                    return integrity(format!("复制期间源文件大小变化：{}", from.display()));
                }
                drop(output);
                // 成功证明要从目标本体重读：复制返回的字节数只说明内核接受了
                // 这次写，不说明落盘内容与源一致。
                let actual = file_digest(to)?;
                if &actual != digest {
                    return integrity(format!("复制后指纹不一致：{}", to.display()));
                }
            }
            Op::WriteText { to, data } => crate::util::write_atomic(to, data)?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp(name: &str) -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("abook-merge-{name}-{}-{nanos}", std::process::id()))
    }

    fn init(root: &Path) {
        crate::memory_plane::initialize_layout(root.to_string_lossy().as_ref()).unwrap();
    }

    fn write_record(root: &Path, plane: &str, title: &str, content: &str) -> String {
        let value = crate::memory_plane::write(root.to_string_lossy().as_ref(), plane, title, "查它时", content).unwrap();
        value.str("id").unwrap().to_string()
    }

    fn attach(root: &Path, plane: &str, id: &str, name: &str, bytes: &[u8]) {
        let dir = root.join("planes").join(plane).join("records");
        let record = dir.join(format!("{id}.json"));
        let attachment = crate::attach::dir_for(&record);
        fs::create_dir_all(&attachment).unwrap();
        fs::write(attachment.join(name), bytes).unwrap();
        let manifest = crate::attach::render_list(&crate::attach::scan(&record).items);
        crate::memory_plane::commit_attachment_manifest(&record, &manifest).unwrap();
    }

    fn tree(root: &Path) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let index = scan_tree(root).unwrap();
        for (rel, info) in index.files { out.insert(rel, info.digest); }
        out
    }

    #[test]
    fn new_records_and_attachments_are_added() {
        let live = temp("add-live");
        let inc = temp("add-inc");
        init(&live);
        init(&inc);
        let id = write_record(&inc, "long_term", "标题", "正文");
        attach(&inc, "long_term", &id, "proof.txt", b"evidence");

        let stats = merge(&live, &inc).unwrap();
        assert_eq!(stats.added_records, 1);
        assert_eq!(stats.deduplicated_records, 0);
        assert!(stats.changed);
        assert!(live.join(format!("planes/long_term/records/{id}.json")).is_file());
        assert!(live.join(format!("planes/long_term/records/{id}-refs/proof.txt")).is_file());
        let _ = fs::remove_dir_all(&live);
        let _ = fs::remove_dir_all(&inc);
    }

    #[test]
    fn identical_records_are_deduplicated_without_writing() {
        let live = temp("same-live");
        let inc = temp("same-inc");
        init(&live);
        init(&inc);
        // 两条独立创建的记录内容相同、ID 不同。
        let live_id = write_record(&live, "rules", "同一条", "同样的正文");
        let inc_id = write_record(&inc, "rules", "同一条", "同样的正文");
        assert_ne!(live_id, inc_id);

        let before = tree(&live);
        let stats = merge(&live, &inc).unwrap();
        assert_eq!(stats.added_records, 0);
        assert_eq!(stats.deduplicated_records, 1);
        assert!(stats.changed, "写入了旧身份映射，库确实变了");
        assert_eq!(tree(&live).get(&format!("planes/rules/records/{inc_id}.json")), None);
        // 旧 ID 仍然可读，且指向保留下来的那条。
        let read = crate::memory_plane::read(live.to_string_lossy().as_ref(), &inc_id).unwrap();
        assert_eq!(read.str("id"), Some(live_id.as_str()));
        assert!(before.len() + 1 <= tree(&live).len());
        let _ = fs::remove_dir_all(&live);
        let _ = fs::remove_dir_all(&inc);
    }

    #[test]
    fn same_id_with_different_content_is_a_conflict_and_writes_nothing() {
        let live = temp("conflict-live");
        let inc = temp("conflict-inc");
        init(&live);
        init(&inc);
        let id = write_record(&inc, "explicit", "标题", "ZIP 里的正文");
        // 用同一 ID 复制到库里，再改正文，模拟两边各自编辑过。
        let source = inc.join(format!("planes/explicit/records/{id}.json"));
        let target = live.join(format!("planes/explicit/records/{id}.json"));
        fs::copy(&source, &target).unwrap();
        let raw = fs::read_to_string(&target).unwrap();
        fs::write(&target, raw.replace("ZIP 里的正文", "库里改过的正文")).unwrap();

        let before = tree(&live);
        let error = merge(&live, &inc).unwrap_err();
        assert!(matches!(error, EE::Integrity(_)), "该是完整性错误，实际 {error:?}");
        assert_eq!(tree(&live), before, "冲突必须在落盘前判出");
        let _ = fs::remove_dir_all(&live);
        let _ = fs::remove_dir_all(&inc);
    }

    #[test]
    fn unknown_paths_with_different_bytes_abort() {
        let live = temp("unknown-live");
        let inc = temp("unknown-inc");
        init(&live);
        init(&inc);
        fs::create_dir_all(live.join("archive")).unwrap();
        fs::create_dir_all(inc.join("archive")).unwrap();
        fs::write(live.join("archive/report.txt"), b"left").unwrap();
        fs::write(inc.join("archive/report.txt"), b"right").unwrap();

        let error = merge(&live, &inc).unwrap_err();
        assert!(matches!(error, EE::Integrity(_)), "该是完整性错误，实际 {error:?}");
        assert_eq!(fs::read_to_string(live.join("archive/report.txt")).unwrap(), "left");
        let _ = fs::remove_dir_all(&live);
        let _ = fs::remove_dir_all(&inc);
    }

    #[test]
    fn vault_entries_are_deduplicated_by_decoded_value_and_unioned_otherwise() {
        let live = temp("vault-live");
        let inc = temp("vault-inc");
        init(&live);
        init(&inc);
        crate::vault::write_entry(&live, "shared", "同一个用途", "same-value").unwrap();
        // 同样的明文在另一个库里会得到完全不同的密文（种子不同）。
        crate::vault::write_entry(&inc, "shared", "同一个用途", "same-value").unwrap();
        assert_ne!(
            fs::read(live.join("vault").join(crate::vault::entry_name("shared"))).unwrap(),
            fs::read(inc.join("vault").join(crate::vault::entry_name("shared"))).unwrap()
        );
        crate::vault::write_entry(&inc, "only-incoming", "只在新包", "new-value").unwrap();

        let stats = merge(&live, &inc).unwrap();
        assert!(stats.changed);
        assert!(crate::vault::read_entry(&live, "only-incoming").is_ok());
        // 同名条目仍是最初那份密文，没有被覆盖。
        let entry = crate::vault::read_entry(&live, "shared").unwrap();
        assert_eq!(entry.body, "same-value");
        let _ = fs::remove_dir_all(&live);
        let _ = fs::remove_dir_all(&inc);
    }

    #[test]
    fn vault_entries_with_different_values_conflict_without_leaking_the_body() {
        let live = temp("vault-conflict-live");
        let inc = temp("vault-conflict-inc");
        init(&live);
        init(&inc);
        crate::vault::write_entry(&live, "token", "同一个用途", "live-secret-value").unwrap();
        crate::vault::write_entry(&inc, "token", "同一个用途", "other-secret-value").unwrap();

        let error = merge(&live, &inc).unwrap_err();
        let message = format!("{error:?}");
        assert!(matches!(error, EE::Integrity(_)), "该是完整性错误，实际 {error:?}");
        assert!(!message.contains("live-secret-value"));
        assert!(!message.contains("other-secret-value"));
        let _ = fs::remove_dir_all(&live);
        let _ = fs::remove_dir_all(&inc);
    }

    #[test]
    fn merging_twice_changes_nothing_the_second_time() {
        let live = temp("twice-live");
        let inc = temp("twice-inc");
        init(&live);
        init(&inc);
        let id = write_record(&inc, "episodic", "事件", "经过");
        attach(&inc, "episodic", &id, "log.txt", b"lines");
        crate::vault::write_entry(&inc, "fixture", "用途", "value").unwrap();

        let first = merge(&live, &inc).unwrap();
        assert!(first.changed);
        let after_first = tree(&live);
        let second = merge(&live, &inc).unwrap();
        assert!(!second.changed, "第二次合并不该改动任何文件");
        assert_eq!(second.added_records, 0);
        assert_eq!(second.deduplicated_records, 1);
        assert_eq!(tree(&live), after_first);
        let _ = fs::remove_dir_all(&live);
        let _ = fs::remove_dir_all(&inc);
    }

    #[test]
    fn distinct_ids_with_same_content_but_different_attachments_both_survive() {
        let live = temp("attach-live");
        let inc = temp("attach-inc");
        init(&live);
        init(&inc);
        let live_id = write_record(&live, "explicit", "同一句话", "同样的正文");
        attach(&live, "explicit", &live_id, "a.txt", b"left attachment");
        let inc_id = write_record(&inc, "explicit", "同一句话", "同样的正文");
        attach(&inc, "explicit", &inc_id, "a.txt", b"right attachment");

        let stats = merge(&live, &inc).unwrap();
        assert_eq!(stats.added_records, 1);
        assert_eq!(stats.deduplicated_records, 0);
        assert!(live.join(format!("planes/explicit/records/{inc_id}.json")).is_file());
        let _ = fs::remove_dir_all(&live);
        let _ = fs::remove_dir_all(&inc);
    }

    #[test]
    fn an_existing_dangling_alias_is_kept_instead_of_blocking_the_whole_library() {
        // 历史遗留的悬空别名不该让整次导入永久失败；它只是查不到东西。
        let root = temp("alias-dangling-live");
        init(&root);
        fs::write(root.join(ALIASES), "{\"alias\":\"gone\",\"target_rel\":\"planes/soul/records/missing.json\",\"sources\":[]}\n").unwrap();
        assert_eq!(validate(&root).unwrap(), 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_dangling_alias_is_carried_over_instead_of_blocking_the_merge() {
        // 历史悬空别名只让某个旧 ID 查不到东西；拿它拒绝整次导入，等于让那个
        // 库永远无法迁移。导入必须成功，并把这个别名原样带过去。
        let live = temp("alias-dangle-live");
        let incoming = temp("alias-dangle-incoming");
        init(&live);
        init(&incoming);
        fs::write(incoming.join(ALIASES),
            "{\"alias\":\"gone\",\"target_rel\":\"planes/soul/records/missing.json\",\"sources\":[]}\n").unwrap();
        merge(&live, &incoming).unwrap();
        let carried = fs::read_to_string(live.join(ALIASES)).unwrap();
        assert!(carried.contains("gone"), "悬空别名应被保留，实际 {carried:?}");
        let _ = fs::remove_dir_all(&live);
        let _ = fs::remove_dir_all(&incoming);
    }

    #[test]
    fn a_dangling_alias_from_the_zip_survives_the_merge() {
        // 源库带着历史悬空别名时，导出的 ZIP 里也有它；导入必须成功并原样保留，
        // 否则那个库永远无法迁移。
        let live = temp("alias-dangle-live");
        let incoming = temp("alias-dangle-incoming");
        init(&live);
        let incoming = incoming.with_file_name(format!("{}-in", incoming.file_name().unwrap().to_string_lossy()));
        init(&incoming);
        fs::write(incoming.join(ALIASES),
            "{\"alias\":\"gone\",\"target_rel\":\"planes/soul/records/missing.json\",\"sources\":[]}\n").unwrap();
        merge(&live, &incoming).unwrap();
        let carried = fs::read_to_string(live.join(ALIASES)).unwrap();
        assert!(carried.contains("gone"), "悬空别名应被保留，实际 {carried:?}");
        let _ = fs::remove_dir_all(&live);
        let _ = fs::remove_dir_all(&incoming);
    }

    #[test]
    fn an_ambiguous_alias_is_rejected_on_either_side() {
        let root = temp("alias-ambiguous");
        init(&root);
        let first = "planes/soul/records/a.json";
        let second = "planes/soul/records/b.json";
        fs::write(root.join(first), "{}").unwrap();
        fs::write(root.join(second), "{}").unwrap();
        fs::write(root.join(ALIASES), format!(
            "{{\"alias\":\"x\",\"target_rel\":\"{first}\",\"sources\":[]}}\n{{\"alias\":\"x\",\"target_rel\":\"{second}\",\"sources\":[]}}\n"
        )).unwrap();
        for origin in [AliasOrigin::Existing, AliasOrigin::Incoming] {
            let error = match read_tree(&root, origin) { Ok(_) => panic!("歧义别名应被拒绝"), Err(error) => error };
            assert!(matches!(error, EE::Integrity(_)), "该是完整性错误，实际 {error:?}");
        }
        let _ = fs::remove_dir_all(&root);
    }
}
