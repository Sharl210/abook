//! 六个普通记忆平面的最小结构化运行时内核；credentials 仍由 vault 独立管理。
use crate::mcp_json::{self, Value};
use crate::util::{write_atomic, EE, LibLock, R};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 常驻层：不知道就会做错的平面。`index` 对这几个平面给正文，其余只给标题。
///
/// 分界不是"重要程度"，而是"能不能按话题决定要不要读"。身份与用户画像无法按话题
/// 切分——某轮没提到它不代表它不生效；而 `long_term` 里的某条协议条款，确实只有
/// 谈那个话题时才需要。
pub const RESIDENT_PLANES: &[&str] = &["soul", "explicit", "profile"];

/// 按需召回层：`index` 不给正文，只在 `outline` 里出标题。
pub const RECALL_PLANES: &[&str] = &["rules", "long_term", "episodic"];

pub const PLANES: &[&str] = &["soul", "rules", "profile", "explicit", "long_term", "episodic"];
pub const LAYOUT_MARKER: &str = "abook.memory.layout.v1";

fn err(message: impl Into<String>) -> EE { match crate::util::integrity::<()>(message) { Err(e) => e, Ok(()) => unreachable!() } }
/// 合法平面目录：六个普通平面，加上迁移器产生的墓碑目录。
///
/// `tombstones` 不是普通平面——它不参与检索、不出现在 PLANES 的枚举里，
/// 但迁移器会把软删记录写到 `planes/tombstones/records/`。如果这里不认它，
/// 含软删记录的库根本建不了迁移树，报"记录平面与目标路径不匹配"。
pub const TOMBSTONE_PLANE: &str = "tombstones";

fn plane_ok(plane: &str) -> bool { PLANES.contains(&plane) || plane == TOMBSTONE_PLANE }

pub fn verify_layout(root: &Path) -> R<()> {
    let marker = root.join(LAYOUT_MARKER);
    let meta = fs::symlink_metadata(&marker).map_err(|_| err(format!("六平面布局缺少 marker: {}", marker.display())))?;
    if meta.file_type().is_symlink() || !meta.is_file() { return Err(err("六平面布局 marker 必须是普通文件")); }
    let value = fs::read_to_string(&marker)?;
    if value.trim_end() != LAYOUT_MARKER { return Err(err("六平面布局 marker 版本无效")); }
    for legacy in ["canonical", "candidate", "Global.md", "Index.md", "Atlas.md", ".numbers"] {
        let path = root.join(legacy);
        if path.exists() { return Err(err(format!("六平面布局混入旧模型标记: {}", path.display()))); }
    }
    for plane in PLANES {
        for dir in [root.join("planes").join(plane), root.join("planes").join(plane).join("records")] {
            let meta = fs::symlink_metadata(&dir).map_err(|_| err(format!("六平面布局不完整，缺少目录: {}", dir.display())))?;
            if meta.file_type().is_symlink() || !meta.is_dir() { return Err(err(format!("六平面布局目录类型无效: {}", dir.display()))); }
        }
    }
    Ok(())
}

fn ensure_layout(root: &Path) -> R<()> {
    fs::create_dir_all(root)?;
    let marker = root.join(LAYOUT_MARKER);
    if marker.exists() { return verify_layout(root); }
    for legacy in ["canonical", "candidate", "Global.md", "Index.md", "Atlas.md", ".numbers"] {
        let path = root.join(legacy);
        if path.exists() { return Err(err(format!("旧/未完成记忆库不能直接作为六平面 memory 根: {}", path.display()))); }
    }
    if root.join("planes").exists() { return Err(err("发现 planes 目录但缺少版本 marker，拒绝猜测库格式")); }
    let planes_root = root.join("planes");
    let creation = (|| -> R<()> {
        for plane in PLANES { fs::create_dir_all(planes_root.join(plane).join("records"))?; }
        write_atomic(&marker, &format!("{LAYOUT_MARKER}\n"))?;
        verify_layout(root)
    })();
    if let Err(error) = creation {
        let _ = fs::remove_file(&marker);
        let _ = fs::remove_dir_all(&planes_root);
        return Err(error);
    }
    Ok(())
}

pub fn detect_layout(root: &Path) -> R<bool> {
    if !root.exists() { return Ok(false); }
    let metadata = fs::symlink_metadata(root)?;
    let canonical;
    let root = if metadata.file_type().is_symlink() { canonical = fs::canonicalize(root)?; canonical.as_path() } else { root };
    if !root.is_dir() { return Err(err("库根必须是目录")); }
    let marker = root.join(LAYOUT_MARKER);
    if marker.exists() { verify_layout(root)?; return Ok(true); }
    if root.join("planes").exists() { return Err(err("发现 planes 目录但缺少版本 marker，拒绝猜测库格式")); }
    Ok(false)
}

pub fn initialize_layout(root: &str) -> R<()> {
    let root = resolve_memory_path(root)?;
    let _lock = LibLock::acquire(&root, 30)?;
    ensure_layout(&root)
}

/// 解析记忆库根。
///
/// 空 `root` 不是错误：abook 二进制与记忆库同层放置，程序自己就知道库在哪，
/// 因此缺省时走与 CLI 完全相同的定位链（显式 root → 程序所在目录 →
/// `ABOOK_ROOT` → `~/AgentsBook`）。要求调用方每次传 root 是把工具的内部
/// 约定外泄给使用者——真实使用里每调一次 MCP 工具都要重复粘贴一个路径，
/// 既啰嗦又容易指错目录。
///
/// 注意不能简单用"当前工作目录"兜底：cwd 与库根无关，用错地方会静默
/// 把记录写到别处，比报错更糟。
fn resolve_memory_path(root: &str) -> R<PathBuf> {
    let args = if root.is_empty() {
        crate::util::Args { cmd: String::new(), pos: Vec::new(), kv: BTreeMap::new() }
    } else {
        crate::util::Args { cmd: String::new(), pos: Vec::new(), kv: BTreeMap::from([("root".to_string(), vec![root.to_string()])]) }
    };
    let resolved = crate::util::resolve_root(&args);
    if resolved.exists() {
        let meta = fs::symlink_metadata(&resolved)?;
        if meta.file_type().is_symlink() || !meta.is_dir() { return Err(err("memory root 必须是普通目录")); }
        Ok(fs::canonicalize(resolved)?)
    } else {
        Ok(resolved)
    }
}

fn root_path(root: &str) -> R<PathBuf> {
    let resolved = resolve_memory_path(root)?;
    if !resolved.exists() { return Err(err(format!("六平面 memory 根不存在，请先执行 memory init: {}", resolved.display()))); }
    verify_layout(&resolved)?;
    Ok(resolved)
}

fn now() -> u64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) }
fn text(value: &Value, key: &str) -> Option<String> { value.get(key).and_then(|v| match v { Value::String(s) => Some(s.clone()), Value::Number(n) => Some(n.clone()), _ => None }) }
fn text_of(v: &Value) -> String {
    match v { Value::String(s) => s.clone(), _ => String::new() }
}
fn object(mut values: Vec<(&str, Value)>) -> Value { let mut map = BTreeMap::new(); for (k, v) in values.drain(..) { map.insert(k.to_string(), v); } Value::Object(map) }
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 160 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn ensure_plane_dirs(root: &Path, plane: &str) -> R<PathBuf> {
    let p = root.join("planes").join(plane);
    let records = p.join("records");
    for dir in [root.join("planes"), p, records.clone()] {
        if dir.exists() {
            let meta = fs::symlink_metadata(&dir)?;
            if meta.file_type().is_symlink() || !meta.is_dir() { return Err(err(format!("记忆目录必须是普通目录: {}", dir.display()))); }
        }
    }
    Ok(records)
}

fn file_for(root: &Path, plane: &str, id: &str) -> R<PathBuf> {
    if !plane_ok(plane) || !valid_id(id) { return Err(err("非法 plane 或 record id")); }
    Ok(ensure_plane_dirs(root, plane)?.join(format!("{id}.json")))
}
fn legacy_value(path: &Path, plane: &str, raw: &str) -> R<Value> {
    let record = crate::rec::Record::parse_str(raw, path, crate::rec::Lib::Canonical)?;
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let legacy_id = record.get("ID");
    let id = if valid_id(&legacy_id) { legacy_id } else { stem };
    if !valid_id(&id) { return Err(err(format!("旧迁移记录文件名不是合法 ID: {}", path.display()))); }
    let title = record.get("TITLE");
    let read_when = record.get("READ_WHEN");
    let status = if record.get("STATUS").eq_ignore_ascii_case("deleted") { "deleted" } else { "active" };
    let revision = record.get("MEMORY_REVISION").parse::<u64>().unwrap_or(1);
    let relation_keys = ["RELATED_IDS", "PROMOTED_FROM", "PROMOTED_TO", "SUPERSEDES", "PREVIOUS_ID", "MERGED_INTO"];
    let mut relations = Vec::new();
    for key in relation_keys {
        let value = record.get(key);
        for part in value.split(|c: char| c == ',' || c == ';' || c.is_whitespace()).filter(|part| valid_id(part)) {
            relations.push(object(vec![("kind", Value::s(key)), ("target", Value::s(part))]));
        }
    }
    Ok(object(vec![
        ("id", Value::s(id.clone())), ("plane", Value::s(plane)), ("title", Value::s(title)),
        ("content", Value::s(record.body)), ("read_when", Value::s(read_when)),
        ("tags", Value::arr(Vec::new())), ("entities", Value::arr(Vec::new())),
        ("source", Value::s("legacy_migration")), ("confidence", Value::s("migrated")),
        ("created_at", Value::n(record.mtime.to_string())), ("updated_at", Value::n(record.mtime.to_string())),
        ("relations", Value::Array(relations)), ("legacy_ids", Value::arr(vec![Value::s(id.clone())])),
        ("legacy_fields", Value::Array(record.fields.iter().map(|(key, value)| object(vec![("key", Value::s(key)), ("value", Value::s(value))])).collect())),
        ("legacy_attach", record.attach.as_deref().map(Value::s).unwrap_or(Value::Null)),
        ("legacy_promotion", record.promotion.as_deref().map(Value::s).unwrap_or(Value::Null)),
        ("legacy_raw_sha256", Value::s(crate::sha256::digest_hex(raw.as_bytes()))),
        ("revision", Value::n(revision.to_string())), ("status", Value::s(status)),
    ]))
}
/// Read a native or migrated record for ZIP transfer without touching its files.
pub(crate) fn transfer_record_value(path: &Path, plane: &str) -> R<Value> {
    let raw = fs::read_to_string(path)?;
    let value = match path.extension().and_then(|ext| ext.to_str()) {
        Some("md") => legacy_value(path, plane, &raw)?,
        Some("json") => mcp_json::parse(&raw).map_err(|_| err(format!("记录 JSON 无效：{}", path.display())))?,
        _ => return Err(err("ZIP 记录类型不支持")),
    };
    let id_ok = value.str("id").is_some_and(valid_id);
    let logical = value.str("plane");
    let status = value.str("status");
    let plane_ok = if plane == TOMBSTONE_PLANE {
        status == Some("deleted") && logical.is_some_and(|p| PLANES.contains(&p) || p == TOMBSTONE_PLANE)
    } else { logical == Some(plane) };
    let filename_ok = path.extension().and_then(|ext| ext.to_str()) != Some("json")
        || path.file_stem().and_then(|stem| stem.to_str()) == value.str("id");
    if !id_ok || !plane_ok || !filename_ok || !matches!(status, Some("active" | "deleted"))
        || value.str("title").is_none() || value.str("content").is_none()
        || text(&value, "revision").and_then(|v| v.parse::<u64>().ok()).filter(|&v| v > 0).is_none() {
        return Err(err(format!("记录身份、平面或结构无效：{}", path.display())));
    }
    Ok(value)
}

fn legacy_update(located: &LocatedRecord, expected: &Value, title: Option<&str>, read_when: Option<&str>, content: Option<&str>, status: Option<&str>, fields: &[(String, String)]) -> R<Value> {
    let raw = &located.raw;
    let mut record = crate::rec::Record::parse_str(raw, &located.path, crate::rec::Lib::Canonical)?;
    let revision = version_of(expected).parse::<u64>().unwrap_or(1).saturating_add(1);
    record.set("MEMORY_REVISION", &revision.to_string());
    if let Some(value) = title { record.set("TITLE", value); }
    if let Some(value) = read_when { record.set("READ_WHEN", value); }
    if let Some(value) = content { record.body = value.to_string(); }
    if let Some(value) = status { record.set("STATUS", value); }
    // 任意头部字段：KIND/MATURITY/AUTHORITY/KEYS/NOT_FOR/ENTITIES 这些原本没有
    // 任何写入路径，想改只能删掉重写，那会断掉 ID 与关系链接。这里按调用方
    // 给的键值逐个写入；空值表示清除该字段。
    for (key, value) in fields {
        let upper = key.trim().to_ascii_uppercase();
        if upper.is_empty() || upper == "ID" {
            // ID 是身份，改它等于换一条记录，不在字段编辑范围内。
            return Err(err("字段编辑不接受 ID；改身份请用迁移工具"));
        }
        record.set(&upper, value);
    }
    let rendered = record.render_for_write();
    crate::util::write_atomic_cas(&located.path, &rendered, raw)?;
    legacy_value(&located.path, &located.plane, &rendered)
}
fn resolve_legacy_alias(root: &Path, alias: &str) -> R<Option<Value>> {
    let index = root.join("legacy_aliases.jsonl");
    let meta = match fs::symlink_metadata(&index) { Ok(meta) => meta, Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None), Err(e) => return Err(e.into()) };
    if meta.file_type().is_symlink() || !meta.is_file() { return Err(err("旧身份映射必须是普通文件")); }
    let mut targets = BTreeSet::new();
    for line in fs::read_to_string(&index)?.lines() {
        let value = mcp_json::parse(line).map_err(|e| err(format!("旧身份映射 JSON 无效: {e}")))?;
        if text(&value, "alias").as_deref() == Some(alias) {
            if let Some(target) = text(&value, "target_rel") { targets.insert(target); }
        }
    }
    if targets.len() > 1 { return Err(err(format!("旧身份别名映射到多个记录: {alias}"))); }
    let Some(target) = targets.into_iter().next() else { return Ok(None); };
    let rel = Path::new(&target);
    if rel.is_absolute() || rel.components().any(|c| !matches!(c, std::path::Component::Normal(_))) { return Err(err("旧身份映射目标路径非法")); }
    let path = fs::canonicalize(root.join(rel)).map_err(|e| err(format!("旧身份映射目标缺失: {e}")))?;
    if !path.starts_with(root) { return Err(err("旧身份映射目标越出库根")); }
    let plane = rel.components().nth(1).and_then(|c| c.as_os_str().to_str()).ok_or_else(|| err("旧身份映射目标缺 plane"))?;
    if !plane_ok(plane) { return Err(err(format!("旧身份映射目标 plane 非法: {plane}"))); }
    let raw = fs::read_to_string(&path)?;
    let value = match path.extension().and_then(|s| s.to_str()) {
        Some("md") => legacy_value(&path, plane, &raw)?,
        Some("json") => mcp_json::parse(&raw).map_err(|e| err(format!("旧身份目标 JSON 无效: {e}")))?,
        _ => return Err(err("旧身份映射目标记录类型不支持")),
    };
    Ok(Some(value))
}
fn records_with_status(root: &Path, plane: Option<&str>, include_deleted: bool) -> R<Vec<Value>> {
    // 要软删记录时得连墓碑平面一起扫：软删会把文件搬进 `planes/tombstones/`，
    // 只扫六个普通平面就再也读不到它们，`index` 的 deleted 计数恒为 0、
    // `memory_trash`（回收站）永远是空的。
    let planes: Vec<&str> = match plane {
        Some(p) if include_deleted && p != TOMBSTONE_PLANE => vec![p, TOMBSTONE_PLANE],
        Some(p) => vec![p],
        None if include_deleted => PLANES.iter().copied().chain(std::iter::once(TOMBSTONE_PLANE)).collect(),
        None => PLANES.to_vec(),
    };
    let mut out = Vec::new();
    for p in planes {
        if !plane_ok(p) { return Err(err(format!("未知记忆平面: {p}"))); }
        let dir = ensure_plane_dirs(root, p)?;
        if !dir.is_dir() { continue; }
        let mut files: Vec<_> = fs::read_dir(&dir)?.collect::<Result<Vec<_>, _>>()?;
        files.sort_by_key(|e| e.file_name());
        for entry in files {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() { return Err(err(format!("记忆目录含符号链接: {}", path.display()))); }
            if !meta.is_file() { continue; }
            let raw = fs::read_to_string(&path)?;
            let value = match path.extension().and_then(|s| s.to_str()) {
                Some("json") => mcp_json::parse(&raw).map_err(|e| err(format!("解析记忆记录失败 {}: {e}", path.display())))?,
                Some("md") => legacy_value(&path, p, &raw)?,
                _ => continue,
            };
            // 墓碑共用一个物理目录，限定普通平面时按记录保留的逻辑归属筛选。
            if p == TOMBSTONE_PLANE {
                if let Some(want) = plane.filter(|name| *name != TOMBSTONE_PLANE) {
                    if value.str("plane") != Some(want) { continue; }
                }
            }
            if include_deleted || text(&value, "status").as_deref() != Some("deleted") { out.push(value); }
        }
    }
    Ok(out)
}

fn records(root: &Path, plane: Option<&str>) -> R<Vec<Value>> { records_with_status(root, plane, false) }

fn theme_string_field(value: &Value, key: &str, path: &Path) -> R<String> {
    match value.get(key) {
        Some(Value::String(text)) => Ok(text.clone()),
        _ => Err(EE::Integrity(format!("主题读取记录缺少字符串字段 {key}: {}", path.display()))),
    }
}

fn theme_status(value: &str, path: &Path) -> R<bool> {
    match value {
        "active" => Ok(true),
        "deleted" => Ok(false),
        _ => Err(EE::Integrity(format!("主题读取记录 status 无效: {}", path.display()))),
    }
}

/// Read only active long_term/episodic records for the experimental theme CLI.
/// Unlike the ordinary memory listing, this deliberately does not infer a missing
/// status or identity from defaults, filenames, or another plane.
pub fn load_theme_records(root: &str, full: bool) -> R<Vec<crate::theme::ThemeRecord>> {
    let root = root_path(root)?;
    let mut seen_ids = BTreeSet::new();
    let mut output = Vec::new();
    for plane in ["long_term", "episodic"] {
        let dir = root.join("planes").join(plane).join("records");
        let mut entries: Vec<_> = fs::read_dir(&dir)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                return Err(EE::Integrity(format!("主题读取目录含符号链接: {}", path.display())));
            }
            if !meta.is_file() { continue; }
            let extension = path.extension().and_then(|value| value.to_str()).unwrap_or("");
            if extension != "json" && extension != "md" { continue; }

            let (id, title, content, active) = if extension == "json" {
                let raw = fs::read_to_string(&path)?;
                let value = mcp_json::parse(&raw).map_err(|error| EE::Integrity(format!("主题读取 JSON 无效 {}: {error}", path.display())))?;
                let id = theme_string_field(&value, "id", &path)?;
                let record_plane = theme_string_field(&value, "plane", &path)?;
                if !valid_id(&id) || path.file_stem().and_then(|stem| stem.to_str()) != Some(id.as_str()) {
                    return Err(EE::Integrity(format!("主题读取 record ID 与文件名不匹配: {}", path.display())));
                }
                if record_plane != plane {
                    return Err(EE::Integrity(format!("主题读取 record plane 与目录不匹配: {}", path.display())));
                }
                let title = theme_string_field(&value, "title", &path)?;
                let status = theme_string_field(&value, "status", &path)?;
                let active = theme_status(&status, &path)?;
                let content = if full { Some(theme_string_field(&value, "content", &path)?) } else { None };
                (id, title, content, active)
            } else {
                let raw = fs::read_to_string(&path)?;
                let record = crate::rec::Record::parse_str(&raw, &path, crate::rec::Lib::Canonical)?;
                if !record.has("ID") || !record.has("TITLE") {
                    return Err(EE::Integrity(format!(
                        "主题读取旧格式记录缺少 ID/TITLE: {}",
                        path.display()
                    )));
                }
                let id = record.get("ID");
                if !valid_id(&id) {
                    return Err(EE::Integrity(format!(
                        "主题读取旧格式 record ID 无效: {}",
                        path.display()
                    )));
                }
                if record.has("PLANE") && record.get("PLANE") != plane {
                    return Err(EE::Integrity(format!(
                        "主题读取 record plane 与目录不匹配: {}",
                        path.display()
                    )));
                }
                // Old migrated records may omit STATUS; the ordinary legacy
                // reader defines that omission as active. Preserve that
                // compatibility only in this read-only adapter.
                let active = if !record.has("STATUS") {
                    true
                } else {
                    let status = record.get("STATUS");
                    if status.eq_ignore_ascii_case("active") {
                        true
                    } else if status.eq_ignore_ascii_case("deleted") {
                        false
                    } else {
                        return Err(EE::Integrity(format!(
                            "主题读取旧格式 status 无效: {}",
                            path.display()
                        )));
                    }
                };
                let title = record.get("TITLE");
                let content = if full { Some(record.body) } else { None };
                (id, title, content, active)
            };

            if !seen_ids.insert(id.clone()) {
                return Err(EE::Integrity(format!("主题读取发现重复 record ID: {id}")));
            }
            if active {
                output.push(crate::theme::ThemeRecord { id, plane: plane.to_string(), title, content });
            }
        }
    }
    output.sort_by(|left, right| left.plane.cmp(&right.plane).then_with(|| left.id.cmp(&right.id)));
    Ok(output)
}

fn preview(content: &str, max_chars: usize) -> (String, usize, bool) {
    let total_chars = content.chars().count();
    let value: String = content.chars().take(max_chars).collect();
    (value, total_chars, total_chars > max_chars)
}

/// 预载第一步：soul/profile/explicit 三个常驻平面的全量正文。
/// 仅返回阅读所需的 plane/title/content，绝不分页，避免漏读。
pub fn index(root: &str) -> R<Value> {
    let root = root_path(root)?;
    let mut items = Vec::new();
    for plane in RESIDENT_PLANES {
        let records = records_with_status(&root, Some(*plane), false)?;
        for v in &records {
            items.push(object(vec![
                ("plane", Value::s(*plane)),
                ("title", Value::s(text(v, "title").unwrap_or_default())),
                ("content", Value::s(text(v, "content").unwrap_or_default())),
            ]));
        }
    }
    items.sort_by(|a, b| text(a, "plane").cmp(&text(b, "plane")).then_with(|| text(a, "title").cmp(&text(b, "title"))));
    Ok(Value::Array(items))
}

/// 预载第二步：rules/long_term/episodic 的标题清单，仅供建立可召回内容的初步印象。
/// 不返回正文、ID、摘要、计数或其他元信息，避免响应膨胀。
pub fn outline(root: &str) -> R<Value> {
    let root = root_path(root)?;
    let mut titles: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for p in RECALL_PLANES {
        let records = records_with_status(&root, Some(*p), false)?;
        let mut plane_titles = Vec::new();
        for v in &records {
            let title = text(v, "title").unwrap_or_default();
            if !title.is_empty() { plane_titles.push(Value::s(title)); }
        }
        plane_titles.sort_by(|a, b| text_of(a).cmp(&text_of(b)));
        if !plane_titles.is_empty() { titles.insert((*p).to_string(), plane_titles); }
    }
    Ok(Value::Object(titles.into_iter().map(|(p, v)| (p, Value::Array(v))).collect()))
}


pub fn write(root: &str, plane: &str, title: &str, read_when: &str, content: &str) -> R<Value> {
    if !PLANES.contains(&plane) { return Err(err(format!("未知普通记忆平面: {plane}"))); }
    if title.trim().is_empty() || content.is_empty() { return Err(err("memory_write 需要非空 title 和 content")); }
    let root = resolve_memory_path(root)?;
    let _lock = LibLock::acquire(&root, 30)?;
    ensure_layout(&root)?;
    let stamp = now();
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let seed = format!("{plane}\0{title}\0{content}\0{nanos}\0{}", std::process::id());
    let id = format!("M-{stamp}-{}", crate::sha256::digest_hex(seed.as_bytes()));
    let path = file_for(&root, plane, &id)?;
    if path.exists() { return Err(err("memory record ID collision，拒绝覆盖已有记录")); }
    let value = object(vec![
        ("id", Value::s(id.clone())), ("plane", Value::s(plane)), ("title", Value::s(title)),
        ("content", Value::s(content)), ("read_when", Value::s(read_when)), ("tags", Value::arr(Vec::new())),
        ("entities", Value::arr(Vec::new())), ("source", Value::s("memory_api")), ("confidence", Value::s("observed")),
        ("created_at", Value::n(stamp.to_string())), ("updated_at", Value::n(stamp.to_string())),
        ("relations", Value::arr(Vec::new())), ("legacy_ids", Value::arr(Vec::new())), ("revision", Value::n("1")), ("status", Value::s("active")),
    ]);
    write_atomic(&path, &mcp_json::stringify(&value))?;
    let actual = fs::read_to_string(&path)?;
    let parsed = mcp_json::parse(&actual).map_err(|e| err(e))?;
    if parsed != value { return Err(err("memory record 写入后读回不一致")); }
    Ok(value)
}

struct LocatedRecord { plane: String, path: PathBuf, value: Value, raw: String, legacy: bool }

// 用实际读到的原始字节比对；JSON 序列化只用于生成新的写入内容。
fn write_record_cas(located: &LocatedRecord, value: &Value) -> R<()> {
    crate::util::write_atomic_cas(&located.path, &mcp_json::stringify(value), &located.raw)
}

// 先写保留的记录，后写来源的软删标记。第二次 CAS 失败时按已写字节校验并还原
// 主记录的原始字节（包括旧 JSON 的空白和键序），不要覆盖期间的其他编辑。
fn write_record_pair(primary: &LocatedRecord, merged: &Value, secondary: &LocatedRecord, deleted: &Value) -> R<()> {
    let rendered = mcp_json::stringify(merged);
    crate::util::require_unchanged(&secondary.path, &secondary.raw)?;
    crate::util::write_atomic_cas(&primary.path, &rendered, &primary.raw)?;
    if let Err(cause) = write_record_cas(secondary, deleted) {
        if let Err(undo) = crate::util::write_atomic_cas(&primary.path, &primary.raw, &rendered) {
            return Err(err(format!("{}；主记录回滚失败，请先核对 {}，不要重复合并：{}",
                cause.msg(), primary.path.display(), undo.msg())));
        }
        return Err(cause);
    }
    Ok(())
}

// 墓碑目录是物理位置，不是逻辑归属；合并、拆分留下的已删来源也可能仍在原目录。
fn require_active(record: &LocatedRecord) -> R<()> {
    if !PLANES.contains(&record.plane.as_str()) || record.value.str("status") != Some("active") {
        return Err(err("仅能操作活动记录；已删除的记录请先用 memory restore 恢复"));
    }
    if record.value.str("plane") != Some(record.plane.as_str()) {
        return Err(err(format!("记录归属与实际位置不一致: {}", record.path.display())));
    }
    Ok(())
}

// 在库锁内用 rename 搬原件，绝不先创建第二个可被检索到的同 ID 文件。
// 每一步都检查目标（包括空目录）；后续失败时按相反顺序复原。锁外编辑不受库锁保护。
fn rename_to_free_path(from: &Path, to: &Path) -> R<()> {
    match fs::symlink_metadata(to) {
        Ok(_) => return Err(err(format!("移动目标已存在，拒绝覆盖: {}", to.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    fs::rename(from, to).map_err(|e| EE::Io(format!("移动 {} 到 {} 失败: {e}", from.display(), to.display())))
}

fn move_then_commit(moves: &[(PathBuf, PathBuf)], commit: impl FnOnce() -> R<()>) -> R<()> {
    let mut done = 0;
    let result = (|| {
        for (from, to) in moves {
            rename_to_free_path(from, to)?;
            done += 1;
        }
        commit()
    })();
    if let Err(cause) = result {
        let mut failures = Vec::new();
        for (from, to) in moves[..done].iter().rev() {
            if let Err(undo) = rename_to_free_path(to, from) { failures.push(undo.msg().to_string()); }
        }
        if !failures.is_empty() {
            return Err(err(format!("{}；回滚未完成，请核对原件位置：{}", cause.msg(), failures.join("；"))));
        }
        return Err(cause);
    }
    Ok(())
}

fn relocate_record(source: &LocatedRecord, dest: &Path, value: &Value) -> R<()> {
    let src = &source.path;
    if src.file_stem() != dest.file_stem() {
        return Err(err("记录文件名与 ID 不一致，拒绝自动改名以免附件失联"));
    }
    let stem = src.file_stem().and_then(|s| s.to_str()).ok_or_else(|| err("记录文件名无效"))?;
    let mut moves = Vec::new();
    let mut destination_has_dirs = false;
    let is_dir = |path: &Path| -> R<bool> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => Ok(true),
            Ok(_) => Err(err(format!("附件路径不是普通目录: {}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    };
    // 对所有可识别的后缀逐个检查。目录归属不明确时不能偷偷合并两份文件域。
    for suffix in crate::attach::RECOGNISED {
        let name = format!("{stem}-{suffix}");
        let from = src.with_file_name(&name);
        let to = dest.with_file_name(&name);
        destination_has_dirs |= is_dir(&to)?;
        if is_dir(&from)? { moves.push((from, to)); }
    }
    if !moves.is_empty() && src.with_extension("md").try_exists()? {
        return Err(err("同名旧格式记录可能共用附件，拒绝自动移动"));
    }
    if dest.try_exists()? || dest.with_extension("md").try_exists()? {
        return Err(err(format!("目标记录已存在，拒绝覆盖: {}", dest.display())));
    }
    let manifest = source.value.str("attachment_manifest").or_else(|| source.value.str("legacy_attach")).unwrap_or("");
    if destination_has_dirs {
        // 旧版只搬软删 JSON，附件仍在原处。仅在恢复时且清单逐字匹配才认领。
        if source.plane != TOMBSTONE_PLANE || !moves.is_empty() || manifest.is_empty()
            || crate::attach::render_list(&crate::attach::scan(dest).items) != manifest {
            return Err(err(format!("目标已有附件目录，拒绝覆盖或混用: {}", dest.display())));
        }
    } else if moves.is_empty() && !manifest.is_empty() {
        return Err(err("清单中的附件目录缺失，拒绝移动；请先核对附件位置"));
    }
    fs::create_dir_all(dest.parent().ok_or_else(|| err("目标记录缺少父目录"))?)?;
    let rendered = mcp_json::stringify(value);
    crate::util::require_unchanged(src, &source.raw)?;
    moves.push((src.clone(), dest.to_path_buf()));
    move_then_commit(&moves, || crate::util::write_atomic_cas(dest, &rendered, &source.raw))
}

fn locate_record(root: &Path, id: &str) -> R<Option<LocatedRecord>> {
    let mut found = Vec::new();
    // 墓碑平面也要搜：软删会把记录搬进 `planes/tombstones/`，只遍历六个普通
    // 平面就再也找不到它，`restore` 会报"没有找到记忆记录"——删得掉却恢复不了。
    let searchable: Vec<&str> = PLANES.iter().copied().chain(std::iter::once(TOMBSTONE_PLANE)).collect();
    for plane in searchable {
        let dir = ensure_plane_dirs(root, plane)?;
        if !dir.is_dir() { continue; }
        let mut entries: Vec<_> = fs::read_dir(&dir)?.collect::<Result<Vec<_>, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path(); let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() { return Err(err(format!("记忆目录含符号链接: {}", path.display()))); }
            if !meta.is_file() { continue; }
            let raw = fs::read_to_string(&path)?;
            let value = match path.extension().and_then(|s| s.to_str()) {
                Some("json") => mcp_json::parse(&raw).map_err(|e| err(format!("记忆记录 JSON 无效 {}: {e}", path.display())))?,
                Some("md") => legacy_value(&path, plane, &raw)?,
                _ => continue,
            };
            if text(&value, "id").as_deref() == Some(id) { found.push(LocatedRecord { plane: plane.to_string(), legacy: path.extension().and_then(|s| s.to_str()) == Some("md"), path, value, raw }); }
        }
    }
    match found.len() { 0 => Ok(None), 1 => Ok(found.pop()), _ => Err(err(format!("记忆 ID 跨平面歧义: {id}"))) }
}

pub fn read(root: &str, id: &str) -> R<Value> {
    if !valid_id(id) { return Err(err("非法 memory record id")); }
    let root = root_path(root)?;
    if let Some(record) = locate_record(&root, id)? { return Ok(record.value); }
    if let Some(alias) = resolve_legacy_alias(&root, id)? { return Ok(alias); }
    crate::util::notfound::<Value>(format!("没有找到记忆记录: {id}"))
}

/// 检索字段选择。
///
/// 原先只能整条模糊比对，想只搜标题或只搜 KEYS 没有出口——那会逼调用方
/// 先取全量再自己过滤，等于把检索成本转嫁出去。
#[derive(Clone, Copy, PartialEq)]
pub enum SearchFields {
    All,
    Title,
    Content,
    ReadWhen,
}

pub fn search_filtered(
    root: &str,
    query: &str,
    plane: Option<&str>,
    limit: usize,
    offset: usize,
    fields: SearchFields,
    regex: bool,
    full: bool,
) -> R<Value> {
    if query.trim().is_empty() { return Err(err("memory_search 需要非空 query")); }
    let root = root_path(root)?;
    let normalized = panel_text(query);
    let terms = panel_terms(&normalized);
    let matcher = if regex { Some(compile_lite_regex(&normalized)?) } else { None };
    let mut hits: Vec<(i32, String, Value)> = Vec::new();
    for item in records(&root, plane.filter(|p| *p != "all"))? {
        let field_values = |item: &Value| -> Vec<String> {
            match fields {
                SearchFields::All => vec![text(item, "title").unwrap_or_default(), text(item, "content").unwrap_or_default(), text(item, "read_when").unwrap_or_default()],
                SearchFields::Title => vec![text(item, "title").unwrap_or_default()],
                SearchFields::Content => vec![text(item, "content").unwrap_or_default()],
                SearchFields::ReadWhen => vec![text(item, "read_when").unwrap_or_default()],
            }
        };
        let values = field_values(&item).into_iter().map(|v| panel_text(&v)).collect::<Vec<_>>();
        if let Some(program) = &matcher {
            if values.iter().any(|v| program.is_match(v)) {
                hits.push((1, text(&item, "id").unwrap_or_default(), item));
            }
            continue;
        }
        let joined = values.join("\n");
        let exact = !normalized.is_empty() && joined.contains(&normalized);
        let matched = terms.iter().filter(|term| values.iter().any(|value| value.contains(term.as_str()))).count();
        if matched == 0 { continue; }
        if terms.len() > 1 && matched == 1 && !is_distinctive_term(terms.iter().find(|term| values.iter().any(|value| value.contains(term.as_str()))).map(String::as_str).unwrap_or("")) {
            continue;
        }
        let mut score = (matched as i32) * 100;
        if exact { score += 500; }
        if terms.len() > 1 && matched == terms.len() { score += 100; }
        if values.first().is_some_and(|title| title.contains(&normalized)) { score += 80; }
        hits.push((score, text(&item, "id").unwrap_or_default(), item));
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let total = hits.len();
    let size = limit.clamp(1, 500);
    let start = offset.min(total);
    let items = hits.into_iter().skip(start).take(size)
        .map(|(_, _, value)| if full { value } else { slim_record(&value) }).collect();
    Ok(object(vec![
        ("items", Value::Array(items)), ("total", Value::n(total.to_string())),
        ("limit", Value::n(size.to_string())), ("offset", Value::n(start.to_string())),
    ]))
}

/// 兼容入口：不带字段/正则参数的检索。
pub fn search(root: &str, query: &str, plane: Option<&str>, limit: usize) -> R<Value> {
    search_filtered(root, query, plane, limit, 0, SearchFields::All, false, false)
}

/// 面板主动搜索：凭据只匹配保险箱元数据；普通索引和 AI 召回不走此入口。
pub fn panel_search(root: &str, query: &str, limit: usize, offset: usize) -> R<Value> {
    let query = panel_text(query);
    if query.is_empty() { return Err(EE::Usage("panel-search 需要非空 query".into())); }
    let terms = panel_terms(&query);
    let rank = |fields: &[&str]| panel_relevance(&query, &terms, fields);

    let root = root_path(root)?;
    let mut hits = Vec::new();
    // 只解保险箱头部；全库搜索绝不扫描凭据正文。
    let (entries, vault_skipped, vault_available) = match crate::vault::scan_vault_headers(&root) {
        Ok((entries, unreadable)) => (entries, unreadable.len(), true),
        Err(_) => (Vec::new(), 0, false),
    };
    for entry in entries {
        if entry.ident == crate::vault::LEDGER_ID { continue; }
        if let Some(relevance) = rank(&[&entry.ident, &entry.purpose]) {
            hits.push((0, relevance, entry.ident.clone(), object(vec![
                ("kind", Value::s("vault")), ("plane", Value::s("credentials")),
                ("id", Value::s(entry.ident.clone())), ("title", Value::s(entry.ident)),
                ("preview", Value::s(entry.purpose)),
            ])));
        }
    }
    for item in records(&root, None)? {
        let get = |key| text(&item, key).unwrap_or_default();
        let title = get("title");
        let content = get("content");
        let preview: String = content.replace('\n', " ").chars().take(120).collect();
        if let Some(relevance) = rank(&[&title, &content, &get("read_when")]) {
            let plane = get("plane");
            let tier = if RESIDENT_PLANES.contains(&plane.as_str()) { 1 } else { 2 };
            let id = get("id");
            hits.push((tier, relevance, id.clone(), object(vec![
                ("kind", Value::s("memory")), ("plane", Value::s(plane)),
                ("id", Value::s(id)), ("title", Value::s(title)), ("preview", Value::s(preview)),
            ])));
        }
    }
    hits.sort_by(|a, b| (&a.0, &a.1, &a.2).cmp(&(&b.0, &b.1, &b.2)));
    let total = hits.len();
    let offset = offset.min(total);
    let limit = limit.clamp(1, 500);
    Ok(object(vec![
        ("format", Value::s("abook.memory.panel-search.v1")),
        ("items", Value::arr(hits.into_iter().skip(offset).take(limit).map(|(_, _, _, hit)| hit).collect())),
        ("total", Value::n(total.to_string())), ("limit", Value::n(limit.to_string())),
        ("offset", Value::n(offset.to_string())), ("vault_available", Value::b(vault_available)),
        ("vault_skipped", Value::n(vault_skipped.to_string())),
    ]))
}

pub(crate) fn panel_text(query: &str) -> String {
    query.trim().chars().flat_map(|c| {
        let ascii = match c {
            'Ａ'..='Ｚ' | 'ａ'..='ｚ' | '０'..='９' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            _ => c,
        };
        ascii.to_lowercase()
    }).collect()
}

fn is_distinctive_term(term: &str) -> bool {
    let cjk = term.chars().filter(|c| (*c as u32) >= 0x3400).count();
    let latin = term.chars().filter(|c| c.is_ascii_alphabetic()).count();
    cjk >= 2 || latin >= 5 || term.chars().any(|c| c.is_ascii_digit())
}

pub(crate) fn panel_relevance(query: &str, terms: &[String], fields: &[&str]) -> Option<u8> {
    let fields: Vec<String> = fields.iter().map(|s| panel_text(s)).collect();
    if fields.iter().any(|field| field.contains(query)) { return Some(0); }
    let matched: Vec<&String> = terms.iter().filter(|term| fields.iter().any(|field| field.contains(term.as_str()))).collect();
    if matched.is_empty() { return None; }
    // A single short acronym in a long model-generated query is usually noise
    // (for example, an unrelated title ending in APK). Keep one-term partial
    // matches only when the term itself is distinctive; exact/all-term matches
    // remain unaffected.
    if terms.len() > 1 && matched.len() == 1 {
        if matched.len() == 1 && !is_distinctive_term(matched[0].as_str()) { return None; }
    }
    // Keep exact/all-term matches before partial matches, but never discard a
    // useful subset when a model supplied extra context keywords.
    Some(if matched.len() == terms.len() { 1 } else { 2 + (terms.len() - matched.len()).min(8) as u8 })
}

pub(crate) fn panel_terms(query: &str) -> Vec<String> {
    fn han(c: char) -> bool {
        matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{323AF}')
    }
    fn latin(c: char) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '\u{00C0}'..='\u{024F}' | '\u{1E00}'..='\u{1EFF}') && c.is_alphabetic()
    }
    let mut split = String::new();
    let mut prior = None;
    for c in query.chars() {
        if prior.is_some_and(|p| (han(p) && latin(c)) || (latin(p) && han(c))) { split.push(' '); }
        split.push(c);
        prior = Some(c);
    }
    split.split(|c: char| c.is_whitespace() || matches!(c,
        ',' | '，' | '、' | ';' | '；' | '.' | '。' | ':' | '：' |
        '/' | '|' | '\\' | '-' | '_' | '+' | '＋' | '=' | '!' | '！' | '?' | '？' |
        '(' | ')' | '（' | '）' | '[' | ']' | '【' | '】' | '{' | '}' | '`' |
        '“' | '”' | '"' | '\''))
        .filter(|term| !term.is_empty()).map(str::to_string).collect()
}

/// 列表过滤条件。
///
/// `status` 缺省只看 active——这是原先的行为，但那时无法反过来查看软删记录，
/// 于是"回收站"在 MCP 面等于不存在：`memory_restore` 有，却没有地方先看见
/// 被删的条目。`include_deleted` 打开后即可当回收站用。
#[derive(Default, Clone)]
pub struct ListFilter {
    pub status: Option<String>,
    pub kind: Option<String>,
    pub include_deleted: bool,
}

pub fn list_filtered(
    root: &str,
    plane: &str,
    limit: usize,
    offset: usize,
    filter: &ListFilter,
    full: bool,
) -> R<Value> {
    if plane != "all" && !plane_ok(plane) { return Err(err(format!("未知记忆平面: {plane}"))); }
    let root = root_path(root)?;
    let selected = if plane == "all" { None } else { Some(plane) };
    let include_deleted = filter.include_deleted
        || filter
            .status
            .as_deref()
            .map(|s| s.eq_ignore_ascii_case("deleted"))
            .unwrap_or(false);
    let mut items = records_with_status(&root, selected, include_deleted)?;
    if let Some(want) = &filter.status {
        let want = want.to_ascii_lowercase();
        items.retain(|item| {
            text(item, "status")
                .unwrap_or_else(|| "active".to_string())
                .eq_ignore_ascii_case(&want)
        });
    }
    if let Some(want) = &filter.kind {
        let want = want.to_ascii_lowercase();
        items.retain(|item| {
            text(item, "kind")
                .map(|k| k.eq_ignore_ascii_case(&want))
                .unwrap_or(false)
        });
    }
    items.sort_by(|a,b| text(a, "plane").cmp(&text(b, "plane")).then_with(|| text(a, "id").cmp(&text(b, "id"))));
    let total = items.len();
    let start = offset.min(total);
    let size = limit.clamp(1, 500);
    let page: Vec<Value> = items.into_iter().skip(start).take(size).collect();
    let page: Vec<Value> = if full { page } else { page.iter().map(slim_record).collect() };
    Ok(object(vec![
        ("items", Value::Array(page)),
        ("total", Value::n(total.to_string())),
        ("offset", Value::n(start.to_string())),
        ("limit", Value::n(size.to_string())),
    ]))
}

pub fn list(root: &str, plane: &str, limit: usize, offset: usize) -> R<Value> {
    if plane != "all" && !plane_ok(plane) { return Err(err(format!("未知记忆平面: {plane}"))); }
    let root = root_path(root)?;
    let selected = if plane == "all" { None } else { Some(plane) };
    let mut items = records(&root, selected)?;
    items.sort_by(|a,b| text(a, "plane").cmp(&text(b, "plane")).then_with(|| text(a, "id").cmp(&text(b, "id"))));
    let total = items.len();
    let start = offset.min(total);
    let size = limit.clamp(1, 500);
    let page = items.into_iter().skip(start).take(size).collect();
    Ok(object(vec![("items", Value::Array(page)), ("planes", Value::arr(if plane == "all" { PLANES.iter().map(|p| Value::s(*p)).collect() } else { vec![Value::s(plane)] })), ("total", Value::n(total.to_string())), ("offset", Value::n(start.to_string())), ("limit", Value::n(size.to_string())), ("credentials", Value::s("vault"))]))
}
pub fn context(root: &str) -> R<Value> {
    let root = root_path(root)?;
    let mut counts = BTreeMap::new();
    for plane in PLANES { counts.insert((*plane).to_string(), Value::n(records(&root, Some(plane))?.len().to_string())); }
    Ok(object(vec![("planes", Value::Object(counts)), ("credentials", Value::s("vault")), ("total", Value::n(records(&root, None)?.len().to_string()))]))
}

pub fn paths(root: &str) -> R<Value> {
    let root = root_path(root)?;
    let marker = root.join(LAYOUT_MARKER);
    let mut planes = BTreeMap::new();
    for plane in PLANES {
        let path = root.join("planes").join(plane).join("records");
        planes.insert((*plane).to_string(), object(vec![
            ("path", Value::s(path.display().to_string())),
            ("exists", Value::b(path.is_dir())),
        ]));
    }
    let aliases = root.join("legacy_aliases.jsonl");
    let tombstones = root.join("planes/tombstones/records");
    let vault = root.join("vault");
    Ok(object(vec![
        ("format", Value::s("abook.memory.paths.v1")),
        ("root", Value::s(root.display().to_string())),
        ("marker", object(vec![("path", Value::s(marker.display().to_string())), ("exists", Value::b(marker.is_file()))])),
        ("planes", Value::Object(planes)),
        ("aliases", object(vec![("path", Value::s(aliases.display().to_string())), ("exists", Value::b(aliases.is_file()))])),
        ("tombstones", object(vec![("path", Value::s(tombstones.display().to_string())), ("exists", Value::b(tombstones.is_dir()))])),
        ("vault", object(vec![("path", Value::s(vault.display().to_string())), ("exists", Value::b(vault.is_dir()))])),
        ("credentials", Value::s("vault")),
    ]))
}
pub fn export(root: &str, plane: Option<&str>) -> R<Value> {
    let selected = match plane {
        Some("all") | None => None,
        Some(p) if plane_ok(p) => Some(p),
        Some(p) => return Err(err(format!("未知记忆平面: {p}"))),
    };
    let root = root_path(root)?;
    let items = records(&root, selected)?;
    let mut counts = BTreeMap::new();
    for p in PLANES {
        if selected.map(|selected| selected == *p).unwrap_or(true) {
            counts.insert((*p).to_string(), Value::n(records(&root, Some(p))?.len().to_string()));
        }
    }
    let total = items.len();
    Ok(object(vec![
        ("format", Value::s("abook.memory.export.v1")),
        ("planes", Value::Object(counts)),
        ("items", Value::Array(items)),
        ("total", Value::n(total.to_string())),
        ("credentials", Value::s("vault")),
    ]))
}


fn record_path(root: &Path, plane: &str, id: &str) -> R<PathBuf> {
    let path = file_for(root, plane, id)?;
    if path.exists() {
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() || !meta.is_file() { return Err(err("记忆记录必须是普通文件")); }
    }
    Ok(path)
}


pub fn resolve_attachment_record_path(root: &Path, selector: &str) -> R<PathBuf> {
    let direct = Path::new(selector);
    let path = if direct.is_absolute() { direct.to_path_buf() } else { root.join(direct) };
    if path.exists() {
        let canonical = fs::canonicalize(&path).map_err(|e| err(format!("附件记录路径无法解析: {e}")))?;
        if !canonical.starts_with(root) { return Err(err("附件记录路径越出库根")); }
        if !matches!(canonical.extension().and_then(|s| s.to_str()), Some("md" | "json")) { return Err(err("附件记录文件后缀只支持 md/json")); }
        return Ok(canonical);
    }
    if !valid_id(selector) { return Err(err("附件记录 selector 不是合法 ID 或相对路径")); }
    if let Some(located) = locate_record(root, selector)? { return Ok(located.path); }
    crate::util::notfound::<PathBuf>(format!("没有找到附件记录: {selector}"))
}

pub fn commit_attachment_manifest(path: &Path, manifest: &str) -> R<bool> {
    if path.extension().and_then(|s| s.to_str()) == Some("md") {
        let mut record = crate::rec::Record::parse(path, crate::rec::Lib::Canonical)?;
        record.attach = if manifest.trim().is_empty() { None } else { Some(manifest.to_string()) };
        let parent = path.parent().ok_or_else(|| err("附件记录缺少父目录"))?;
        let root = if parent.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()) == Some("planes") {
            parent.parent().and_then(|p| p.parent()).ok_or_else(|| err("无法解析平面库根"))?
        } else {
            parent.parent().and_then(|p| p.parent()).ok_or_else(|| err("无法解析旧库根"))?
        };
        let args = crate::util::Args { cmd: String::new(), pos: Vec::new(), kv: BTreeMap::from([("root".to_string(), vec![root.to_string_lossy().to_string()])]) };
        crate::cmd_edit::save(&crate::util::resolve_root(&args), &mut record, &crate::util::Args::empty(), "attach")?;
        return Ok(true);
    }
    let raw = fs::read_to_string(path)?;
    let mut value = mcp_json::parse(&raw).map_err(|e| err(format!("附件记录 JSON 无效: {e}")))?;
    let next_revision = text(&value, "revision").and_then(|s| s.parse::<u64>().ok()).unwrap_or(1).saturating_add(1);
    let map = match &mut value { Value::Object(map) => map, _ => return Err(err("附件记录 JSON 必须为对象")) };
    map.insert("attachment_manifest".into(), Value::s(manifest));
    map.insert("revision".into(), Value::n(next_revision.to_string()));
    map.insert("updated_at".into(), Value::n(now().to_string()));
    crate::util::write_atomic_cas(path, &mcp_json::stringify(&value), &raw)?;
    Ok(true)
}

pub fn attachment_record(path: &Path) -> R<crate::rec::Record> {
    if path.extension().and_then(|s| s.to_str()) == Some("md") {
        return crate::rec::Record::parse(path, crate::rec::Lib::Canonical);
    }
    let raw = fs::read_to_string(path)?;
    let value = mcp_json::parse(&raw).map_err(|e| err(format!("附件记录 JSON 无效: {e}")))?;
    let fields = [("ID", "id"), ("TITLE", "title"), ("READ_WHEN", "read_when")].iter().filter_map(|(field, key)| text(&value, key).map(|v| ((*field).to_string(), v))).collect();
    let attach = text(&value, "attachment_manifest").or_else(|| text(&value, "legacy_attach"));
    Ok(crate::rec::Record { path: path.to_path_buf(), lib: crate::rec::Lib::Canonical, fields, body: text(&value, "content").unwrap_or_default(), promotion: None, attach, raw, devs: Vec::new(), header_inferred: false, base: None, mtime: fs::metadata(path).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0) })
}


mod legacy_migration_tests {
    use super::*;

    fn temp_root() -> PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("abook-memory-legacy-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn panel_search_matches_seven_planes_before_paging_without_exposing_secrets() {
        let root = temp_root();
        let path = root.to_str().unwrap();
        initialize_layout(path).unwrap();
        for (plane, title, when, body) in [
            ("rules", "定位 APK 规则", "later", "text"),
            ("long_term", "Note", "later", "定位 APK 正文"),
            ("episodic", "History", "定位 APK 时", "text"),
            ("soul", "定位 APK 原则", "later", "text"),
            ("profile", "Profile", "later", "定位 APK 正文"),
            ("explicit", "Reminder", "定位 APK 时", "text"),
        ] {
            write(path, plane, title, when, body).unwrap();
        }
        let deleted = write(path, "explicit", "定位 APK deleted", "later", "text").unwrap();
        delete(path, &text(&deleted, "id").unwrap(), "1").unwrap();
        crate::vault::write_entry(&root, "fixture-APK", "定位设备时", "unique-secret-marker").unwrap();
        let first = panel_search(path, "定位ａｐｋ", 4, 0).unwrap();
        let second = panel_search(path, "定位apk", 4, 4).unwrap();
        assert_eq!(first.get("total"), Some(&Value::n("7")));
        assert_eq!(second.get("total"), first.get("total"));
        let planes = |page: &Value| match page.get("items").unwrap() {
            Value::Array(items) => items.iter().map(|item| text(item, "plane").unwrap()).collect::<BTreeSet<_>>(),
            _ => panic!("expected result array"),
        };
        assert_eq!(planes(&first), ["credentials", "soul", "profile", "explicit"].map(String::from).into());
        assert_eq!(planes(&second), ["rules", "long_term", "episodic"].map(String::from).into());
        if let Some(Value::Array(items)) = first.get("items") {
            assert_eq!(text(&items[0], "kind").as_deref(), Some("vault"));
            assert_eq!(text(&items[0], "id").as_deref(), Some("fixture-APK"));
        }
        assert!(!mcp_json::stringify(&first).contains("unique-secret-marker"));
        let secret_only = panel_search(path, "unique-secret-marker", 20, 0).unwrap();
        assert_eq!(secret_only.get("total"), Some(&Value::n("0")));
        assert_eq!(search(path, "定位 APK", None, 20).unwrap().get("total"), Some(&Value::n("6")));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn six_plane_attachment_manifest_scan_and_cas_roundtrip() {
        let root = temp_root();
        initialize_layout(root.to_string_lossy().as_ref()).unwrap();
        let record_dir = root.join("planes/explicit/records");
        let record = crate::memory_plane::write(root.to_string_lossy().as_ref(), "explicit", "附件测试", "查附件", "正文").unwrap();
        let indexed = index(root.to_string_lossy().as_ref()).unwrap();
        let records = match &indexed { Value::Array(a) => a, _ => panic!("index 必须返回数组") };
        assert_eq!(records.len(), 1);
        assert_eq!(text(&records[0], "plane").as_deref(), Some("explicit"));
        assert_eq!(text(&records[0], "content").as_deref(), Some("正文"));
        assert!(root.join(LAYOUT_MARKER).is_file());
        assert!(!root.join("canonical").exists());
        let record_path = record_dir.join(format!("{}.json", text(&record, "id").unwrap()));
        let attachment_dir = crate::attach::dir_for(&record_path);

        fs::create_dir_all(&attachment_dir).unwrap();
        fs::write(attachment_dir.join("proof.txt"), "evidence").unwrap();
        let inventory = crate::attach::scan(&record_path);
        assert_eq!(inventory.items.len(), 1);
        let manifest = crate::attach::render_list(&inventory.items);
        commit_attachment_manifest(&record_path, &manifest).unwrap();
        let readback = attachment_record(&record_path).unwrap();
        assert_eq!(readback.attach.as_deref(), Some(manifest.as_str()));
        assert_eq!(crate::attach::verify(&record_path), crate::attach::Mismatch { missing: Vec::new(), extra: Vec::new(), resized: Vec::new(), edited: Vec::new() });
        let _ = fs::remove_dir_all(root);
    }
    #[test]
    fn staged_markdown_record_and_alias_can_be_read_updated_deleted_and_restored() {
        let root = temp_root();
        initialize_layout(root.to_string_lossy().as_ref()).unwrap();
        let dir = root.join("planes/long_term/records");
        let id = "C-20261101T120000-aaaaaaaa";
        let path = dir.join("canonical-legacyhash.md");
        let raw = format!("[CANONICAL_MEMORY]\nID={id}\nTITLE=Legacy title\nREAD_WHEN=legacy lookup\nX_UNKNOWN=preserve me\n[/CANONICAL_MEMORY]\n[MEMORY_BODY]\nLegacy body\n[/MEMORY_BODY]\n");
        fs::write(&path, raw).unwrap();
        let alias = "N-20261101T120000-bbbbbbbb";
        let map = format!("{{\"alias\":{},\"target_rel\":{},\"sources\":[]}}\n", mcp_json::stringify(&Value::s(alias)), mcp_json::stringify(&Value::s("planes/long_term/records/canonical-legacyhash.md")));
        fs::write(root.join("legacy_aliases.jsonl"), map).unwrap();
        let read = read(root.to_string_lossy().as_ref(), alias).unwrap();
        assert_eq!(text(&read, "content").as_deref(), Some("Legacy body"));
        let updated = update(root.to_string_lossy().as_ref(), id, "1", None, None, Some("updated body\nwith newline"), &[]).unwrap();
        assert_eq!(text(&updated, "content").as_deref(), Some("updated body\nwith newline"));
        assert_eq!(text(&updated, "revision").as_deref(), Some("2"));
        assert!(fs::read_to_string(&path).unwrap().contains("X_UNKNOWN=preserve me"));
        let deleted = delete(root.to_string_lossy().as_ref(), id, "2").unwrap();
        assert_eq!(text(&deleted, "status").as_deref(), Some("deleted"));
        assert!(list(root.to_string_lossy().as_ref(), "long_term", 10, 0).unwrap().get("total").and_then(|v| match v { Value::Number(n) => n.parse::<u64>().ok(), _ => None }) == Some(0));
        let restored = restore(root.to_string_lossy().as_ref(), id, "3").unwrap();
        assert_eq!(text(&restored, "status").as_deref(), Some("active"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn layout_marker_and_index_report_resident_and_outline_layers() {
        let root = temp_root();
        let first = write(root.to_string_lossy().as_ref(), "explicit", "First", "index test", "explicit body").unwrap();
        let second = write(root.to_string_lossy().as_ref(), "profile", "Second", "index test", "profile body").unwrap();
        delete(root.to_string_lossy().as_ref(), &text(&first, "id").unwrap(), "1").unwrap();
        assert!(root.join(LAYOUT_MARKER).is_file());

        let indexed = index(root.to_string_lossy().as_ref()).unwrap();
        let records = match &indexed { Value::Array(a) => a, _ => panic!("index 必须返回数组") };
        assert_eq!(records.len(), 1);
        assert_eq!(text(&records[0], "plane").as_deref(), Some("profile"));
        assert_eq!(text(&records[0], "title").as_deref(), Some("Second"));
        assert_eq!(text(&records[0], "content").as_deref(), Some("profile body"));
        assert!(records[0].get("id").is_none());
        assert!(records[0].get("revision").is_none());
        assert!(records[0].get("preview").is_none());

        let long_body = "L".repeat(500);
        write(root.to_string_lossy().as_ref(), "long_term", "LongOne", "recall test", long_body.as_str()).unwrap();
        let outline_value = outline(root.to_string_lossy().as_ref()).unwrap();
        let long_titles = outline_value.get("long_term").and_then(|v| match v {
            Value::Array(a) => Some(a), _ => None
        }).unwrap();
        assert_eq!(long_titles.len(), 1);
        assert_eq!(text_of(&long_titles[0]), "LongOne");
        assert!(outline_value.get("content").is_none());
        assert!(outline_value.get("id").is_none());
        assert_eq!(text(&second, "plane").as_deref(), Some("profile"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn paths_reports_marker_and_all_six_plane_dirs() {
        let root = temp_root();
        initialize_layout(root.to_string_lossy().as_ref()).unwrap();
        let value = paths(root.to_string_lossy().as_ref()).unwrap();
        assert_eq!(text(&value, "format").as_deref(), Some("abook.memory.paths.v1"));
        assert_eq!(text(&value, "credentials").as_deref(), Some("vault"));
        let planes = value.get("planes").and_then(|v| match v { Value::Object(map) => Some(map), _ => None }).unwrap();
        assert_eq!(planes.len(), PLANES.len());
        for plane in PLANES {
            let row = planes.get(*plane).unwrap();
            assert_eq!(row.get("exists"), Some(&Value::Bool(true)));
            assert!(Path::new(&text(row, "path").unwrap()).ends_with(Path::new("planes").join(plane).join("records")));
        }
        assert!(!root.join("canonical").exists());
        assert!(!root.join("candidate").exists());
        let _ = fs::remove_dir_all(root);
    }
    #[test]
    fn refuses_to_initialize_memory_layout_on_legacy_root() {
        let root = temp_root();
        fs::create_dir_all(root.join("candidate/records")).unwrap();
        assert!(initialize_layout(root.to_string_lossy().as_ref()).is_err());
        assert!(!root.join(LAYOUT_MARKER).exists());
        let _ = fs::remove_dir_all(root);
    }
}


fn version_of(value: &Value) -> String { text(value, "revision").unwrap_or_else(|| "1".to_string()) }

pub fn update(root: &str, id: &str, expected_revision: &str, title: Option<&str>, read_when: Option<&str>, content: Option<&str>, fields: &[(String, String)]) -> R<Value> {
    edit_record(root, id, expected_revision, |_| Ok((
        title.map(str::to_owned), read_when.map(str::to_owned), content.map(str::to_owned), fields.to_vec(),
    )))
}

pub(crate) type RecordEdit = (Option<String>, Option<String>, Option<String>, Vec<(String, String)>);

pub(crate) fn edit_record(root: &str, id: &str, expected_revision: &str, edit: impl FnOnce(&Value) -> R<RecordEdit>) -> R<Value> {
    if !valid_id(id) { return crate::util::usage("非法 memory record id"); }
    let root = resolve_memory_path(root)?;
    let _lock = LibLock::acquire(&root, 30)?;
    verify_layout(&root)?;
    let Some(located) = locate_record(&root, id)? else {
        return crate::util::notfound(format!("没有找到记忆记录: {id}"));
    };
    let current = &located.value;
    if version_of(current) != expected_revision { return Err(err(format!("记忆 revision 冲突: expected={expected_revision} actual={}", version_of(current)))); }
    let (title, read_when, content, fields) = edit(current)?;
    let (title, read_when, content) = (title.as_deref(), read_when.as_deref(), content.as_deref());
    let fields = fields.as_slice();
    for (key, _) in fields { validate_edit_field(key)?; }
    if located.legacy { return legacy_update(&located, current, title, read_when, content, None, fields); }
    let mut map = match current.clone() { Value::Object(m) => m, _ => return Err(err("记忆记录必须是对象")) };
    if let Some(v) = title { map.insert("title".into(), Value::s(v)); }
    if let Some(v) = read_when { map.insert("read_when".into(), Value::s(v)); }
    if let Some(v) = content { map.insert("content".into(), Value::s(v)); }
    for (key, value) in fields {
        let normalized = key.trim().to_ascii_lowercase();
        map.insert(normalized, Value::s(value));
    }
    let next = version_of(&current).parse::<u64>().unwrap_or(1).saturating_add(1);
    map.insert("revision".into(), Value::n(next.to_string())); map.insert("updated_at".into(), Value::n(now().to_string()));
    let next = Value::Object(map);
    write_record_cas(&located, &next)?;
    Ok(next)
}

fn validate_edit_field(key: &str) -> R<()> {
    let normalized = key.trim().to_ascii_lowercase();
    if normalized.is_empty() || normalized == "id" {
        return Err(err("字段编辑不接受 id；改身份请用迁移工具"));
    }
    if matches!(normalized.as_str(), "revision" | "memory_revision" | "updated_at" | "created_at"
        | "plane" | "status" | "attachment_manifest" | "merged_from" | "merged_into" | "split_into") {
        return Err(err(format!("字段 {normalized} 由工具维护，不接受直接编辑")));
    }
    Ok(())
}

pub fn delete(root: &str, id: &str, expected_revision: &str) -> R<Value> {
    update_status(root, id, expected_revision, "deleted")
}

pub fn restore(root: &str, id: &str, expected_revision: &str) -> R<Value> {
    update_status(root, id, expected_revision, "active")
}

fn update_status(root: &str, id: &str, expected_revision: &str, status: &str) -> R<Value> {
    let root = resolve_memory_path(root)?; let _lock = LibLock::acquire(&root, 30)?; verify_layout(&root)?; let located = locate_record(&root, id)?.ok_or_else(|| err(format!("没有找到记忆记录: {id}")))?;
    let current = located.value.clone();
    if version_of(&current) != expected_revision { return Err(err("记忆 revision 冲突")); }
    if status == "deleted" {
        require_active(&located)?;
    } else if current.str("status") != Some("deleted") {
        return Err(err("只有已删除的记录可以恢复"));
    }
    let plane = text(&current, "plane").ok_or_else(|| err("记忆记录缺少 plane"))?;
    if !PLANES.contains(&plane.as_str()) { return Err(err("无法确定记录原属的普通平面，拒绝自动恢复")); }
    if located.legacy { return legacy_update(&located, &current, None, None, None, Some(status), &[]); }
    let mut map = match current.clone() { Value::Object(m) => m, _ => return Err(err("记忆记录必须是对象")) };
    let next = version_of(&current).parse::<u64>().unwrap_or(1).saturating_add(1);
    map.insert("status".into(), Value::s(status)); map.insert("revision".into(), Value::n(next.to_string())); map.insert("updated_at".into(), Value::n(now().to_string()));
    // JSON 内保留原归属；恢复原地软删的合并来源时不搬文件。
    let final_value = Value::Object(map);
    let target_plane = if status == "deleted" { TOMBSTONE_PLANE } else { plane.as_str() };
    if target_plane != located.plane {
        relocate_record(&located, &record_path(&root, target_plane, id)?, &final_value)?;
    } else {
        write_record_cas(&located, &final_value)?;
    }
    // 默认只回身份与状态：整条记录可能带几十项 legacy_fields，单条 3KB，
    // 批量删 20 条就吃掉 70KB 上下文，而调用方真正需要知道的只是"改成了什么状态、
    // 新版本号多少"。要全量再显式要。
    Ok(compact_status(&final_value))
}

/// 列表视图：只留"哪条值得打开"，不塞整条正文与迁移元数据。
///
/// 以前每项都带 `content` 全文、`legacy_fields`（整份原文字段）、
/// `legacy_raw_sha256` 和一堆空数组。实测单条 2320 字节里只有约 347 字节对
/// "我要挑哪一条"有用，其余 85% 是纯浪费——一页 20 条就是四万多字节。
/// 要看全文用 `memory_read` 按 id 取，那里才该给全文。
fn slim_record(value: &Value) -> Value {
    let mut map = std::collections::BTreeMap::new();
    map.insert("id".to_string(), Value::s(text(value, "id").unwrap_or_default()));
    map.insert("title".to_string(), Value::s(text(value, "title").unwrap_or_default()));
    map.insert("plane".to_string(), Value::s(text(value, "plane").unwrap_or_default()));
    map.insert("revision".to_string(), Value::s(version_of(value)));
    // 只补真正影响"要不要打开它"的字段，空的就不出现。
    for key in ["read_when", "status", "confidence", "kind"] {
        if let Some(v) = text(value, key) {
            if !v.is_empty() { map.insert(key.to_string(), Value::s(v)); }
        }
    }
    // 正文只给开头当引子，够判断就行。
    if let Some(content) = text(value, "content") {
        let head: String = content.replace('\n', " ").chars().take(120).collect();
        if !head.trim().is_empty() { map.insert("preview".to_string(), Value::s(head)); }
    }
    Value::Object(map)
}

fn compact_status(value: &Value) -> Value {
    object(vec![
        ("id", Value::s(text(value, "id").unwrap_or_default())),
        ("plane", Value::s(text(value, "plane").unwrap_or_default())),
        ("revision", Value::s(version_of(value))),
        ("status", Value::s(text(value, "status").unwrap_or_default())),
    ])
}

/// 拦住"会把整库写坏"的批量写入。
///
/// 背景是一个真实缺陷：`memory_batch_preview` 原本对 body 完全不校验，于是
/// 调用方把一段普通正文（比如 `标题\n正文 😀\n`）写进
/// `planes/explicit/records/x.md` 之后，这条文件既不是 JSON 也不是带字段的
/// 旧格式记录，`records()` 解析它必然报错——而 `records()` 是 list/context/
/// search/export 的共同入口，所以**一条坏文件让整个库读不了**。调用方只是想
/// "批量写个文件"，代价却是库变成不可用状态。
///
/// 因此凡是落在 `planes/<平面>/records/` 下的写入，正文必须能解析成一条记录；
/// 其他路径（配置、报告之类）不归这里管，照旧放行。
pub fn validate_record_path_and_body(root: &std::path::Path, path: &str, body: &str) -> R<()> {
    let rel = Path::new(path);
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    // 只认 `planes/<plane>/records/<file>` 这一种形状，其他路径放行。
    if parts.len() < 4 || parts[0] != "planes" || parts[2] != "records" {
        return Ok(());
    }
    if !plane_ok(&parts[1]) {
        return Err(err(format!("未知记忆平面: {}", parts[1])));
    }
    let ext = rel.extension().and_then(|s| s.to_str()).unwrap_or("");
    if ext != "md" && ext != "json" {
        return Err(err(format!(
            "记忆平面的记录必须是 .md 或 .json，不接受 .{ext}"
        )));
    }
    // 这里刻意不用 `root_path`：它要求库已初始化且布局合法，而批量/事务写入
    // 本身就可能发生在建库之前；真正的库状态由后续 stage/apply 负责判定。
    let root_abs = resolve_memory_path(root.to_string_lossy().as_ref())?;
    let full = root_abs.join(rel);
    if ext == "json" {
        mcp_json::parse(body)
            .map_err(|e| err(format!("记录内容不是合法 JSON，会使库无法读取: {e}")))?;
        return Ok(());
    }
    // .md 走与读取完全相同的解析器：能解析成记录才算通过，避免"写入放行、
    // 读取失败"这种自相矛盾的状态。
    legacy_value(&full, &parts[1], body)
        .map(|_| ())
        .map_err(|e| err(format!("记录内容无法解析为记忆记录，会使整库不可读: {}", e.msg())))
}

/// 跨平面移动一条记录。
///
/// 规范把平面归置当常规维护操作，但此前只有 delete + write 两条路可走，
/// 那样会换掉 ID、断掉 relations 与附件清单——等于把"归置"变成了"删掉重建"。
/// 这里保留 ID、revision 递增、其余字段原样搬运，只改 plane 归属。
///
/// 目标平面已有同 ID 记录时直接报错，不覆盖：那说明调用方指错了对象，
/// 静默覆盖会让一条真实记录凭空消失。
pub fn move_plane(root: &str, id: &str, to_plane: &str, expected_revision: &str) -> R<Value> {
    if !PLANES.contains(&to_plane) { return Err(err(format!("未知普通记忆平面: {to_plane}"))); }
    let root = resolve_memory_path(root)?;
    let _lock = LibLock::acquire(&root, 30)?;
    verify_layout(&root)?;
    let located = locate_record(&root, id)?.ok_or_else(|| err(format!("没有找到记忆记录: {id}")))?;
    let current = located.value.clone();
    if version_of(&current) != expected_revision {
        return Err(err(format!(
            "记忆 revision 冲突: expected={expected_revision} actual={}",
            version_of(&current)
        )));
    }
    require_active(&located)?;
    let from_plane = located.plane.clone();
    if from_plane == to_plane {
        return Err(err(format!("记录已在 {to_plane} 平面，无需移动")));
    }
    if located.legacy {
        return Err(err(
            "旧迁移记录暂不支持直接跨平面移动：它的平面信息编码在文件路径上，直接搬会破坏 legacy_ids 映射",
        ));
    }
    let mut map = match current.clone() {
        Value::Object(m) => m,
        _ => return Err(err("记忆记录必须是对象")),
    };
    let next = version_of(&current).parse::<u64>().unwrap_or(1).saturating_add(1);
    map.insert("plane".into(), Value::s(to_plane));
    map.insert("revision".into(), Value::n(next.to_string()));
    map.insert("updated_at".into(), Value::n(now().to_string()));
    let moved = Value::Object(map);

    relocate_record(&located, &record_path(&root, to_plane, id)?, &moved)?;
    Ok(object(vec![
        ("id", Value::s(id)),
        ("from_plane", Value::s(from_plane)),
        ("plane", Value::s(to_plane)),
        ("revision", Value::n(next.to_string())),
        ("status", Value::s(text(&moved, "status").unwrap_or_else(|| "active".to_string()))),
    ]))
}

/// 轻量正则引擎：支持 `.`、`*`、`+`、`?`、`^`、`$`、字符类 `[abc]`、`[a-z]`、
/// 转义 `\d \w \s \.`，以及 `|` 分支。
///
/// 为什么自己写而不引 crate：这个项目的硬约束是单二进制、零第三方依赖，
/// 引 regex crate 会让产物和构建面都变大。而检索场景真正需要的是"够用的
/// 模式匹配"，不是完整的 PCRE 语义——不支持反向引用和前瞻，遇到不支持的
/// 语法直接报错，而不是静默给出错误结果（静默错配比不支持更糟）。
pub struct LiteRegex {
    branches: Vec<Vec<(Token, Quant)>>,
}

#[derive(Clone, Debug)]
enum Token {
    Literal(char),
    Any,
    Class { negated: bool, ranges: Vec<(char, char)> },
    Digit(bool),
    Word(bool),
    Space(bool),
    Start,
    End,
}

#[derive(Clone, Copy, PartialEq)]
enum Quant {
    One,
    ZeroOrMore,
    OneOrMore,
    Optional,
}

impl LiteRegex {
    pub fn new(pattern: &str) -> R<Self> {
        let mut branches: Vec<Vec<(Token, Quant)>> = Vec::new();
        for part in split_unescaped(pattern, '|') {
            branches.push(parse_branch(&part)?);
        }
        Ok(LiteRegex { branches })
    }

    pub fn is_match(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        self.branches.iter().any(|branch| branch_matches(branch, &chars))
    }
}

fn split_unescaped(pattern: &str, separator: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut escaped = false;
    for ch in pattern.chars() {
        if escaped {
            current.push('\\');
            current.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == separator {
            out.push(std::mem::take(&mut current));
            continue;
        }
        current.push(ch);
    }
    if escaped {
        current.push('\\');
    }
    out.push(current);
    out
}

fn parse_branch(pattern: &str) -> R<Vec<(Token, Quant)>> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut tokens: Vec<(Token, Quant)> = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        let token = match ch {
            '.' => { index += 1; Token::Any }
            '^' => { index += 1; Token::Start }
            '$' => { index += 1; Token::End }
            '\\' => {
                let next = chars.get(index + 1).copied().ok_or_else(|| err("正则末尾的转义不完整"))?;
                index += 2;
                match next {
                    'd' => Token::Digit(false),
                    'D' => Token::Digit(true),
                    'w' => Token::Word(false),
                    'W' => Token::Word(true),
                    's' => Token::Space(false),
                    'S' => Token::Space(true),
                    other => Token::Literal(other),
                }
            }
            '[' => {
                let (token, consumed) = parse_class(&chars[index..])?;
                index += consumed;
                token
            }
            '*' | '+' | '?' => {
                return Err(err(format!("量词 {ch} 前面没有可重复的字符")));
            }
            // 孤立的右括号/右方括号是写错了，静默当成普通字符会让人以为
            // 正则生效了却永远匹配不到——静默错配比明确报错糟得多。
            ')' | ']' => {
                return Err(err(format!("正则里有多余的 `{ch}`")));
            }
            '{' | '}' => {
                return Err(err(format!("正则不支持 `{ch}` 计数语法；需要重复请用 * + ?")));
            }
            other => { index += 1; Token::Literal(other) }
        };
        let quant = match chars.get(index).copied() {
            Some('*') => { index += 1; Quant::ZeroOrMore }
            Some('+') => { index += 1; Quant::OneOrMore }
            Some('?') => { index += 1; Quant::Optional }
            _ => Quant::One,
        };
        tokens.push((token, quant));
    }
    Ok(tokens)
}

fn parse_class(chars: &[char]) -> R<(Token, usize)> {
    let mut index = 1;
    let negated = matches!(chars.get(index), Some('^'));
    if negated { index += 1; }
    let mut ranges = Vec::new();
    let mut first = true;
    while index < chars.len() {
        let ch = chars[index];
        if ch == ']' && !first {
            return Ok((Token::Class { negated, ranges }, index + 1));
        }
        first = false;
        let low = if ch == '\\' {
            let next = chars.get(index + 1).copied().ok_or_else(|| err("字符类里转义不完整"))?;
            index += 2;
            match next {
                'd' => { ranges.push(('0', '9')); continue; }
                'w' => { ranges.push(('a', 'z')); ranges.push(('A', 'Z')); ranges.push(('0', '9')); ranges.push(('_', '_')); continue; }
                's' => { ranges.push((' ', ' ')); ranges.push(('\t', '\t')); continue; }
                other => other,
            }
        } else {
            index += 1;
            ch
        };
        if chars.get(index) == Some(&'-') && chars.get(index + 1).map(|c| *c != ']').unwrap_or(false) {
            let high = chars[index + 1];
            ranges.push((low, high));
            index += 2;
        } else {
            ranges.push((low, low));
        }
    }
    Err(err("字符类缺少右方括号"))
}

fn token_matches(token: &Token, ch: char) -> bool {
    match token {
        Token::Literal(want) => *want == ch,
        Token::Any => ch != '\n',
        Token::Class { negated, ranges } => {
            let inside = ranges.iter().any(|(low, high)| ch >= *low && ch <= *high);
            if *negated { !inside } else { inside }
        }
        Token::Digit(negated) => ch.is_ascii_digit() != *negated,
        Token::Word(negated) => (ch.is_alphanumeric() || ch == '_') != *negated,
        Token::Space(negated) => ch.is_whitespace() != *negated,
        Token::Start | Token::End => false,
    }
}

fn branch_matches(branch: &[(Token, Quant)], text: &[char]) -> bool {
    // 从每个位置尝试：模式未以 ^ 锚定时等价于"任意起点可匹配"。
    let anchored_start = matches!(branch.first().map(|(t, _)| t), Some(Token::Start));
    let starts: Vec<usize> = if anchored_start { vec![0] } else { (0..=text.len()).collect() };
    starts.into_iter().any(|start| match_from(branch, 0, text, start))
}

fn match_from(branch: &[(Token, Quant)], token_index: usize, text: &[char], position: usize) -> bool {
    if token_index == branch.len() {
        return true;
    }
    let (token, quant) = &branch[token_index];
    match token {
        Token::Start => return position == 0 && match_from(branch, token_index + 1, text, position),
        Token::End => return position == text.len() && match_from(branch, token_index + 1, text, position),
        _ => {}
    }
    match quant {
        Quant::One => {
            position < text.len()
                && token_matches(token, text[position])
                && match_from(branch, token_index + 1, text, position + 1)
        }
        Quant::Optional => {
            (position < text.len()
                && token_matches(token, text[position])
                && match_from(branch, token_index + 1, text, position + 1))
                || match_from(branch, token_index + 1, text, position)
        }
        Quant::ZeroOrMore | Quant::OneOrMore => {
            let minimum = if *quant == Quant::OneOrMore { 1 } else { 0 };
            let mut consumed = 0;
            while position + consumed < text.len() && token_matches(token, text[position + consumed]) {
                consumed += 1;
            }
            // 贪心回溯：先试最长，不行再退一个。`consumed + 1 > minimum`
            // 与下面的 `if consumed == 0 break` 共同保证循环必然收敛——
            // 少任何一个条件，最小匹配数为 0 时会在 consumed=0 处原地打转。
            loop {
                if consumed >= minimum && match_from(branch, token_index + 1, text, position + consumed) {
                    return true;
                }
                if consumed == 0 || consumed <= minimum {
                    return false;
                }
                consumed -= 1;
            }
        }
    }
}

/// 编译失败要明确报错，不能退回子串匹配——静默降级会让调用方以为正则生效了。
pub fn compile_lite_regex(pattern: &str) -> R<LiteRegex> {
    LiteRegex::new(pattern)
}

/// grep 风格的行级检索：返回命中行与行号，而不是整条记录。
///
/// `search` 回答"哪条记录含这个词"，grep 回答"哪一行"，是不同的问题。
/// 把两者混成一个工具会让返回结构随参数变化，调用方难以稳定解析。
pub fn grep(root: &str, pattern: &str, plane: Option<&str>, context: usize, regex: bool) -> R<Value> {
    if pattern.trim().is_empty() { return Err(err("memory_grep 需要非空 pattern")); }
    let root = root_path(root)?;
    let needle = pattern.to_lowercase();
    let matcher = if regex { Some(compile_lite_regex(&needle)?) } else { None };
    let matches = |line: &str| -> bool {
        let lower = line.to_lowercase();
        match &matcher {
            Some(program) => program.is_match(&lower),
            None => lower.contains(&needle),
        }
    };
    let mut hits = Vec::new();
    for item in records(&root, plane)? {
        let content = text(&item, "content").unwrap_or_default();
        let lines: Vec<&str> = content.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            if !matches(line) { continue; }
            let low = index.saturating_sub(context);
            let high = (index + context + 1).min(lines.len());
            let window: Vec<String> = (low..high)
                .map(|i| {
                    let marker = if i == index { ":" } else { "-" };
                    // 先算出行号再插入：`{i + 1}` 里的 `+` 会被当成格式标志，
                    // 编译期直接报 "the `+` sign flag must appear after `:`"。
                    let line_no = i + 1;
                    format!("{line_no}{marker}{}", lines[i])
                })
                .collect();
            hits.push(object(vec![
                ("id", Value::s(text(&item, "id").unwrap_or_default())),
                ("plane", Value::s(text(&item, "plane").unwrap_or_default())),
                ("line", Value::n((index + 1).to_string())),
                ("lines", Value::arr(window.into_iter().map(Value::s).collect())),
            ]));
        }
    }
    let total = hits.len();
    Ok(object(vec![
        ("items", Value::Array(hits)),
        ("total", Value::n(total.to_string())),
        ("context", Value::n(context.to_string())),
    ]))
}

/// 合并两条记录：保留 primary，把 secondary 的内容并入后软删 secondary。
///
/// 规范把合并当常规维护，但 MCP 面此前只能"软删一条"，等于丢了一半信息。
/// 这里的合并策略是可解释的最小方案：
/// - 正文：primary 正文 + 分隔线 + secondary 正文（不智能去重，避免把
///   用户写下的两段相近但不同的判断悄悄消掉）；
/// - 空字段：用 secondary 补齐 primary 缺失的头部字段；
/// - 关系：两者的 relations 取并集去重；
/// - secondary 软删而不是物理删除，可回溯。
pub fn merge(
    root: &str,
    primary_id: &str,
    secondary_id: &str,
    title: Option<&str>,
    expected_primary: &str,
    expected_secondary: &str,
) -> R<Value> {
    if primary_id == secondary_id {
        return Err(err("不能把一条记录与自身合并"));
    }
    let root_path_buf = resolve_memory_path(root)?;
    let _lock = LibLock::acquire(&root_path_buf, 30)?;
    verify_layout(&root_path_buf)?;
    let primary = locate_record(&root_path_buf, primary_id)?.ok_or_else(|| err(format!("没有找到记忆记录: {primary_id}")))?;
    let secondary = locate_record(&root_path_buf, secondary_id)?.ok_or_else(|| err(format!("没有找到记忆记录: {secondary_id}")))?;
    if version_of(&primary.value) != expected_primary {
        return Err(err(format!("记忆 revision 冲突: expected={expected_primary} actual={}", version_of(&primary.value))));
    }
    if version_of(&secondary.value) != expected_secondary {
        return Err(err(format!("记忆 revision 冲突: expected={expected_secondary} actual={}", version_of(&secondary.value))));
    }
    if primary.legacy || secondary.legacy {
        return Err(err("旧迁移记录暂不支持合并：它们的字段编码与平面映射需要单独处理，强行合并会丢 legacy_ids"));
    }
    require_active(&primary)?;
    require_active(&secondary)?;
    let primary_plane = text(&primary.value, "plane").ok_or_else(|| err("记忆记录缺少 plane"))?;
    let mut map = match primary.value.clone() {
        Value::Object(m) => m,
        _ => return Err(err("记忆记录必须是对象")),
    };

    let primary_body = text(&primary.value, "content").unwrap_or_default();
    let secondary_body = text(&secondary.value, "content").unwrap_or_default();
    let merged_body = if secondary_body.trim().is_empty() {
        primary_body
    } else if primary_body.trim().is_empty() {
        secondary_body
    } else {
        format!("{primary_body}\n\n---\n\n{secondary_body}")
    };
    map.insert("content".into(), Value::s(merged_body));

    if let Some(value) = title {
        map.insert("title".into(), Value::s(value));
    }

    // 补齐 primary 缺失的头部字段：不覆盖已有值，避免把主记录的信息冲掉。
    let fill_keys = [
        "read_when", "kind", "maturity", "authority", "summary", "brief", "not_for", "source",
    ];
    for key in fill_keys {
        let has = map.get(key).map(|v| !matches!(v, Value::Null) && text(&primary.value, key).map(|s| !s.trim().is_empty()).unwrap_or(false)).unwrap_or(false);
        if has {
            continue;
        }
        if let Some(value) = text(&secondary.value, key) {
            if !value.trim().is_empty() {
                map.insert(key.to_string(), Value::s(value));
            }
        }
    }

    // 关系取并集去重
    let mut relations: Vec<Value> = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for source in [&primary.value, &secondary.value] {
        if let Some(Value::Array(items)) = source.get("relations") {
            for item in items {
                let kind = text(item, "kind").unwrap_or_default();
                let target = text(item, "target").unwrap_or_default();
                if seen.insert((kind.clone(), target.clone())) {
                    relations.push(item.clone());
                }
            }
        }
    }
    map.insert("relations".into(), Value::Array(relations));

    let mut legacy_ids: Vec<Value> = Vec::new();
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    for source in [&primary.value, &secondary.value] {
        for key in ["legacy_ids", "immutable"] {
            if let Some(Value::Array(items)) = source.get(key) {
                for item in items {
                    let id = match item {
                        Value::String(s) | Value::Number(s) => s.clone(),
                        _ => continue,
                    };
                    if id != primary_id && seen_ids.insert(id.clone()) {
                        legacy_ids.push(Value::s(id));
                    }
                }
            }
        }
        let own = text(source, "id").unwrap_or_default();
        if !own.is_empty() && own != primary_id && seen_ids.insert(own.clone()) {
            legacy_ids.push(Value::s(own));
        }
    }
    map.insert("legacy_ids".into(), Value::Array(legacy_ids));
    // Keep earlier sources when merging again, but never point back to the survivor.
    let mut merged_from = Vec::new();
    let mut seen_sources = BTreeSet::new();
    for source in [&primary.value, &secondary.value] {
        if let Some(Value::Array(items)) = source.get("merged_from") {
            for item in items {
                if let Value::String(id) = item {
                    if !id.is_empty() && id != primary_id && seen_sources.insert(id.clone()) {
                        merged_from.push(Value::s(id));
                    }
                }
            }
        }
    }
    if seen_sources.insert(secondary_id.to_string()) {
        merged_from.push(Value::s(secondary_id));
    }
    map.insert("merged_from".into(), Value::Array(merged_from));

    let next = version_of(&primary.value).parse::<u64>().unwrap_or(1).saturating_add(1);
    map.insert("revision".into(), Value::n(next.to_string()));
    map.insert("updated_at".into(), Value::n(now().to_string()));
    let merged = Value::Object(map);
    // 两份新内容都准备好再写；来源记录保留为软删，仍可回溯。
    let secondary_next = version_of(&secondary.value).parse::<u64>().unwrap_or(1).saturating_add(1);
    let mut secondary_map = match secondary.value.clone() {
        Value::Object(m) => m,
        _ => return Err(err("记忆记录必须是对象")),
    };
    secondary_map.insert("status".into(), Value::s("deleted"));
    secondary_map.insert("revision".into(), Value::n(secondary_next.to_string()));
    secondary_map.insert("updated_at".into(), Value::n(now().to_string()));
    secondary_map.insert("merged_into".into(), Value::s(primary_id));
    write_record_pair(&primary, &merged, &secondary, &Value::Object(secondary_map))?;

    Ok(object(vec![
        ("id", Value::s(primary_id)),
        ("plane", Value::s(primary_plane)),
        ("revision", Value::n(next.to_string())),
        ("merged", Value::s(secondary_id)),
        ("status", Value::s("active")),
    ]))
}

/// 单条记录的变更历史。
///
/// 记录本身只保留最新状态（`revision` + `updated_at`），演化过程写在
/// 变更记录里。此前 MCP 面看不到某条是怎么变成现在这样的，而"这条为什么
/// 被改成这样"恰恰是复查时最先要问的问题。
pub fn history(root: &str, id: &str, limit: usize) -> R<Value> {
    if !valid_id(id) { return Err(err("非法 memory record id")); }
    let root_path_buf = resolve_memory_path(root)?;
    verify_layout(&root_path_buf)?;
    let located = locate_record(&root_path_buf, id)?
        .ok_or_else(|| err(format!("没有找到记忆记录: {id}")))?;
    let current = located.value.clone();
    let mut entries: Vec<Value> = Vec::new();

    // 记录自身的当前状态永远算一条。
    entries.push(object(vec![
        ("kind", Value::s("snapshot")),
        ("revision", Value::s(version_of(&current))),
        ("updated_at", Value::s(text(&current, "updated_at").unwrap_or_default())),
        ("status", Value::s(text(&current, "status").unwrap_or_else(|| "active".to_string()))),
        ("title", Value::s(text(&current, "title").unwrap_or_default())),
    ]));

    // 提交变更记录里凡是提到这个 ID 的都算历史线索。
    let commits = root_path_buf.join("commits");
    if commits.is_dir() {
        let mut files: Vec<_> = fs::read_dir(&commits)?.collect::<Result<Vec<_>, _>>()?;
        files.sort_by_key(|e| e.file_name());
        for entry in files {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let raw = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(_) => continue,
            };
            if !raw.contains(id) {
                continue;
            }
            let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let summary = raw
                .lines()
                .find(|line| line.to_lowercase().starts_with("summary="))
                .map(|line| line.splitn(2, '=').nth(1).unwrap_or("").trim().to_string())
                .unwrap_or_default();
            entries.push(object(vec![
                ("kind", Value::s("commit")),
                ("name", Value::s(name)),
                ("summary", Value::s(summary)),
            ]));
        }
    }

    entries.reverse();
    let total = entries.len();
    let size = limit.clamp(1, 500);
    entries.truncate(size);
    Ok(object(vec![
        ("id", Value::s(id)),
        ("items", Value::Array(entries)),
        ("total", Value::n(total.to_string())),
        ("limit", Value::n(size.to_string())),
    ]))
}

/// 回收站：明确只列软删记录。
///
/// 与 `list_filtered(status=deleted)` 等价，但单独给一个入口是因为
/// "我删过什么"是一个稳定的用户问题，不该要求调用方记住过滤参数怎么拼。
pub fn trash(root: &str, plane: Option<&str>, limit: usize, offset: usize) -> R<Value> {
    let root_path_buf = resolve_memory_path(root)?;
    verify_layout(&root_path_buf)?;
    let selected = plane.filter(|p| *p != "all");
    if let Some(name) = selected {
        if !plane_ok(name) { return Err(err(format!("未知记忆平面: {name}"))); }
    }
    let mut items = records_with_status(&root_path_buf, selected, true)?;
    items.retain(|item| text(item, "status").as_deref() == Some("deleted"));
    items.sort_by_key(|item| text(item, "id").unwrap_or_default());
    let total = items.len();
    let start = offset.min(total);
    let size = limit.clamp(1, 500);
    let page: Vec<Value> = items.into_iter().skip(start).take(size).collect();
    Ok(object(vec![
        ("items", Value::Array(page)),
        ("total", Value::n(total.to_string())),
        ("offset", Value::n(start.to_string())),
        ("limit", Value::n(size.to_string())),
    ]))
}

/// 拆分：把一条记录按分隔切成多条，原记录软删并记下派生关系。
///
/// 这是 `MEMORY_RECLASSIFY_GATE` 认可的直接维护动作之一，但此前 MCP 面没有
/// 对应工具，于是规范里点名的 `memory_split` 在工具面上并不存在——读了规范
/// 去调用只会报未知工具。合并有 `memory_merge`，拆分就必须有对称的入口，
/// 否则"整理"这件事只做了一半。
///
/// 拆分规则刻意简单可解释：按 `separator`（默认 `\n\n---\n\n`，即合并时插入
/// 的那个分隔线）切段，每段成为一条新记录，标题依次加 `[1]` `[2]` 后缀。
/// 段数少于 2 时明确报错而不是产出零条——那多数是分隔符选错了。
pub fn split(
    root: &str,
    id: &str,
    expected_revision: &str,
    separator: Option<&str>,
    plane: Option<&str>,
) -> R<Value> {
    if !valid_id(id) { return Err(err("非法 memory record id")); }
    let root_path_buf = resolve_memory_path(root)?;

    // 读取与校验在锁内完成，随后立刻释放。
    //
    // 库锁是独占文件锁且不可重入：`write()` 内部会自己再加一次锁，若在这里
    // 一直持有再调 `write()`，同进程会等满 30 秒然后报超时——那不是并发，
    // 是自己把自己锁死。所以这里只取"要写什么"，落盘交给 `write()` 各自加锁。
    let (source_plane, source_path, target_plane, base_title, read_when, parts, source_snapshot, source_version) = {
        let _lock = LibLock::acquire(&root_path_buf, 30)?;
        verify_layout(&root_path_buf)?;
        let located = locate_record(&root_path_buf, id)?
            .ok_or_else(|| err(format!("没有找到记忆记录: {id}")))?;
        if version_of(&located.value) != expected_revision {
            return Err(err(format!(
                "记忆 revision 冲突: expected={expected_revision} actual={}",
                version_of(&located.value)
            )));
        }
        if located.legacy {
            return Err(err("旧迁移记录暂不支持拆分：其字段编码与平面映射需单独处理"));
        }
        require_active(&located)?;
        let source_plane = text(&located.value, "plane").ok_or_else(|| err("记忆记录缺少 plane"))?;
        let target_plane = plane.unwrap_or(&source_plane).to_string();
        if !plane_ok(&target_plane) { return Err(err(format!("未知记忆平面: {target_plane}"))); }
        if target_plane == TOMBSTONE_PLANE {
            return Err(err("不能把记录拆到墓碑平面"));
        }
        let content = text(&located.value, "content").unwrap_or_default();
        let sep = separator.unwrap_or("\n\n---\n\n");
        if sep.is_empty() { return Err(err("拆分分隔符不能为空")); }
        let parts: Vec<String> = content
            .split(sep)
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() < 2 {
            return Err(err(format!(
                "正文按该分隔符切出 {} 段，至少需要 2 段才能拆分；请确认 separator 是否正确",
                parts.len()
            )));
        }
        let base_title = text(&located.value, "title").unwrap_or_else(|| id.to_string());
        let read_when = text(&located.value, "read_when").unwrap_or_default();
        (
            source_plane,
            located.path,
            target_plane,
            base_title,
            read_when,
            parts,
            located.raw,
            version_of(&located.value),
        )
    };

    let mut created = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        let title = format!("{base_title}[{}]", index + 1);
        // 逐条走 write，复用同一套临时文件/原子改名/索引同步逻辑。
        let record = write(
            &root_path_buf.to_string_lossy(),
            &target_plane,
            &title,
            &read_when,
            part,
        )?;
        created.push(object(vec![
            ("id", Value::s(text(&record, "id").unwrap_or_default())),
            ("title", Value::s(title)),
            ("plane", Value::s(target_plane.clone())),
        ]));
    }

    // 原记录软删，让搜索不再命中它，同时留下指回派生记录的线索。
    {
        let _lock = LibLock::acquire(&root_path_buf, 30)?;
        let located = locate_record(&root_path_buf, id)?
            .ok_or_else(|| err(format!("没有找到记忆记录: {id}")))?;
        // 并发防线：这期间若别人改过它，就不再按旧快照覆盖。
        if version_of(&located.value) != source_version {
            return Err(err("拆分过程中原记录被修改，已保留新派生记录，原记录未动；请核后重试"));
        }
        let mut map = match located.value.clone() {
            Value::Object(m) => m,
            _ => return Err(err("记忆记录必须是对象")),
        };
        let next = source_version.parse::<u64>().unwrap_or(1).saturating_add(1);
        map.insert("status".into(), Value::s("deleted"));
        map.insert("revision".into(), Value::n(next.to_string()));
        map.insert("updated_at".into(), Value::n(now().to_string()));
        map.insert(
            "split_into".into(),
            Value::Array(created.iter().filter_map(|v| text(v, "id")).map(Value::s).collect()),
        );
        crate::util::write_atomic_cas(&source_path, &mcp_json::stringify(&Value::Object(map)), &source_snapshot)?;
    }

    let first_id = created.first().and_then(|v| text(v, "id")).unwrap_or_default();
    Ok(object(vec![
        ("id", Value::s(id)),
        ("plane", Value::s(source_plane)),
        ("status", Value::s("deleted")),
        ("parts", Value::n(created.len().to_string())),
        ("created", Value::Array(created)),
        ("first", Value::s(first_id)),
    ]))
}

/// 把一组"按记录"的修改翻译成事务暂存，不落盘。
///
/// 事务层原本只有文件粒度（`path` + 整篇 `body`），这对六平面记录模型不合适：
/// 调用方要批量改十条记录，就得先知道每条的存储文件名、当前完整正文，再拼出整篇
/// 记录文本——这些正是工具该替他做的事。按 ID 改才是自然的表达。
///
/// 这里只负责"算"：定位、校验 revision、套用改动、渲染成文本，然后交给
/// `stage_file` 暂存。真正的原子提交仍由事务层完成，所以批量要么全成要么全不成。
pub struct StagedRecordChange {
    pub id: String,
    pub path: String,
    pub revision: String,
    pub body: String,
}

pub fn plan_record_updates(
    root: &str,
    requests: &[crate::mcp_json::Value],
) -> R<Vec<StagedRecordChange>> {
    let root_path_buf = resolve_memory_path(root)?;
    verify_layout(&root_path_buf)?;
    if requests.is_empty() { return Err(err("批量记录改动不能为空")); }
    let _lock = LibLock::acquire(&root_path_buf, 30)?;

    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for request in requests {
        let id = text(request, "id").ok_or_else(|| err("每条批量记录都需要 id"))?;
        if !seen.insert(id.clone()) {
            return Err(err(format!("批量里同一条记录出现两次: {id}")));
        }
        let expected = text(request, "expected_revision")
            .ok_or_else(|| err(format!("记录 {id} 缺少 expected_revision")))?;
        let located = locate_record(&root_path_buf, &id)?
            .ok_or_else(|| err(format!("没有找到记忆记录: {id}")))?;
        if located.legacy {
            return Err(err(format!("记录 {id} 是旧迁移记录，暂不支持批量改动")));
        }
        let current = located.value.clone();
        if version_of(&current) != expected {
            return Err(err(format!(
                "记录 {id} 的 revision 冲突: expected={expected} actual={}",
                version_of(&current)
            )));
        }
        let mut map = match current.clone() {
            Value::Object(m) => m,
            _ => return Err(err("记忆记录必须是对象")),
        };
        if let Some(v) = text(request, "title") { map.insert("title".into(), Value::s(v)); }
        if let Some(v) = text(request, "read_when") { map.insert("read_when".into(), Value::s(v)); }
        if let Some(v) = text(request, "content") { map.insert("content".into(), Value::s(v)); }
        // 状态改动走同一条通道：批量软删/恢复是最常见的维护动作。
        if let Some(v) = text(request, "status") {
            if !matches!(v.as_str(), "active" | "deleted") {
                return Err(err(format!("记录 {id} 的 status 只能是 active 或 deleted")));
            }
            // 文件事务只更新原位内容，不会搬文件。不能把墓碑改成无人可见的
            // active，也不能在逻辑归属目录再生成一份同 ID 副本。
            if v == "active" && located.plane == TOMBSTONE_PLANE {
                return Err(err(format!("记录 {id} 位于墓碑目录，请先用 memory restore 恢复")));
            }
            map.insert("status".into(), Value::s(v));
        }
        if let Some(Value::Object(fields)) = request.get("fields") {
            for (key, value) in fields {
                validate_edit_field(key)?;
                let normalized = key.trim().to_ascii_lowercase();
                let rendered = match value {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.clone(),
                    Value::Bool(b) => b.to_string(),
                    _ => return Err(err(format!("字段 {normalized} 只接受字符串或数字"))),
                };
                map.insert(normalized, Value::s(rendered));
            }
        }
        let next = version_of(&current).parse::<u64>().unwrap_or(1).saturating_add(1);
        map.insert("revision".into(), Value::n(next.to_string()));
        map.insert("updated_at".into(), Value::n(now().to_string()));
        let next_value = Value::Object(map);
        let rel = located.path
            .strip_prefix(&root_path_buf)
            .map_err(|_| err("记录路径越出库根"))?
            .to_string_lossy()
            .to_string();
        out.push(StagedRecordChange {
            id,
            path: rel,
            revision: next.to_string(),
            body: mcp_json::stringify(&next_value),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod edit_tests {
    use super::*;

    struct Book(PathBuf);
    impl Book {
        fn new() -> Self {
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let root = std::env::temp_dir().join(format!("abook-edit-{}-{nanos}", std::process::id()));
            fs::create_dir(&root).unwrap();
            let book = Self(fs::canonicalize(root).unwrap());
            initialize_layout(book.name()).unwrap();
            assert_eq!(root_path(book.name()).unwrap(), book.0);
            assert_eq!(context(book.name()).unwrap().get("total"), Some(&Value::n("0")));
            book
        }
        fn name(&self) -> &str { self.0.to_str().unwrap() }
        fn add(&self, plane: &str, title: &str) -> String {
            text(&write(self.name(), plane, title, "", "fixture body").unwrap(), "id").unwrap()
        }
        fn path(&self, plane: &str, id: &str) -> PathBuf { file_for(&self.0, plane, id).unwrap() }
    }
    impl Drop for Book {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    fn ids(page: &Value) -> Vec<String> {
        let Some(Value::Array(rows)) = page.get("items") else { panic!("missing items") };
        rows.iter().map(|row| text(row, "id").unwrap()).collect()
    }

    #[test]
    fn deleted_records_are_scoped_by_logical_plane_and_cannot_be_moved_or_merged() {
        let db = Book::new();
        let book = db.name();
        let a = db.add("explicit", "discarded");
        let b = db.add("rules", "survivor");
        let c = db.add("rules", "discarded too");
        assert!(write(book, TOMBSTONE_PLANE, "bad", "", "body").is_err());
        assert!(move_plane(book, &b, TOMBSTONE_PLANE, "1").is_err());
        delete(book, &a, "1").unwrap();
        delete(book, &c, "1").unwrap();
        let before = fs::read(db.path(TOMBSTONE_PLANE, &a)).unwrap();
        assert!(move_plane(book, &a, "rules", "2").is_err());
        assert!(merge(book, &a, &b, None, "2", "1").is_err());
        assert!(merge(book, &b, &a, None, "1", "2").is_err());
        assert!(split(book, &a, "2", Some(" "), None).is_err());
        assert_eq!(fs::read(db.path(TOMBSTONE_PLANE, &a)).unwrap(), before);
        assert_eq!(read(book, &b).unwrap().str("status"), Some("active"));
        assert_eq!(version_of(&read(book, &b).unwrap()), "1");
        assert_eq!(ids(&trash(book, None, 10, 0).unwrap()).len(), 2);
        assert_eq!(ids(&trash(book, Some("explicit"), 10, 0).unwrap()), [a.as_str()]);
        let filter = ListFilter { status: Some("deleted".into()), kind: None, include_deleted: false };
        assert_eq!(ids(&list_filtered(book, "rules", 10, 0, &filter, false).unwrap()), [c.as_str()]);
        let filter = ListFilter { status: None, kind: None, include_deleted: true };
        let both = ids(&list_filtered(book, "rules", 10, 0, &filter, false).unwrap());
        assert_eq!(both.len(), 2);
        assert!(both.contains(&b) && both.contains(&c));
        let req = object(vec![("id", Value::s(&a)), ("expected_revision", Value::n("2")), ("title", Value::s("new"))]);
        let plan = plan_record_updates(book, &[req]).unwrap();
        assert_eq!(db.0.join(&plan[0].path), db.path(TOMBSTONE_PLANE, &a));
        let req = object(vec![("id", Value::s(&a)), ("expected_revision", Value::n("2")), ("status", Value::s("active"))]);
        assert!(plan_record_updates(book, &[req]).is_err());
        assert!(update(book, &a, "2", None, None, None, &[("STATUS".into(), "active".into())]).is_err());
        restore(book, &a, "2").unwrap();
        assert_eq!(read(book, &a).unwrap().str("status"), Some("active"));
        assert_eq!(ids(&trash(book, None, 10, 0).unwrap()), [c]);
    }

    #[test]
    fn noncanonical_filename_is_not_copied_or_replaced_during_move() {
        let db = Book::new();
        let id = db.add("explicit", "renamed");
        let src = db.path("explicit", &id);
        let renamed = src.with_file_name("other.json");
        let before = fs::read(&src).unwrap();
        fs::rename(src, &renamed).unwrap();
        assert!(move_plane(db.name(), &id, "rules", "1").is_err());
        assert_eq!(fs::read(renamed).unwrap(), before);
        assert!(!db.path("rules", &id).exists());
        assert_eq!(version_of(&read(db.name(), &id).unwrap()), "1");
    }

    #[test]
    fn successful_merge_keeps_both_records_and_their_own_attachments_recoverable() {
        let db = Book::new();
        let book = db.name();
        let a = db.add("rules", "survivor");
        let b = db.add("explicit", "source");
        let paths = [db.path("rules", &a), db.path("explicit", &b)];
        for (i, path) in paths.iter().enumerate() {
            let dir = crate::attach::dir_for(path);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("proof.txt"), i.to_string()).unwrap();
            commit_attachment_manifest(path, &crate::attach::render_list(&crate::attach::scan(path).items)).unwrap();
        }
        merge(book, &a, &b, None, "2", "2").unwrap();
        assert_eq!(read(book, &a).unwrap().get("merged_from"), Some(&Value::arr(vec![Value::s(&b)])));
        assert_eq!(read(book, &b).unwrap().str("merged_into"), Some(a.as_str()));
        assert_eq!(ids(&trash(book, Some("explicit"), 10, 0).unwrap()), [b.as_str()]);
        assert!(merge(book, &a, &b, None, "3", "3").is_err());
        assert_eq!(version_of(&read(book, &a).unwrap()), "3");
        restore(book, &b, "3").unwrap();
        for (i, path) in paths.iter().enumerate() {
            let dir = crate::attach::dir_for(path);
            assert_eq!(fs::read_to_string(dir.join("proof.txt")).unwrap(), i.to_string());
            assert_eq!(attachment_record(path).unwrap().attach.unwrap(), crate::attach::render_list(&crate::attach::scan(path).items));
        }
    }

    #[test]
    fn attachments_follow_move_delete_and_restore_without_overwriting_existing_dirs() {
        let db = Book::new();
        let book = db.name();
        let id = db.add("explicit", "multi-folder");
        let old = db.path("explicit", &id);
        let new = db.path("profile", &id);
        let tomb = db.path(TOMBSTONE_PLANE, &id);
        for suffix in crate::attach::RECOGNISED {
            let dir = old.with_file_name(format!("{id}-{suffix}"));
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("proof.txt"), suffix.as_bytes()).unwrap();
        }
        let manifest = crate::attach::render_list(&crate::attach::scan(&old).items);
        commit_attachment_manifest(&old, &manifest).unwrap();
        let verify = |path: &Path| {
            assert_eq!(crate::attach::render_list(&crate::attach::scan(path).items), manifest);
            assert_eq!(attachment_record(path).unwrap().attach.as_deref(), Some(manifest.as_str()));
        };
        let blocked = crate::attach::dir_for(&new);
        fs::create_dir(&blocked).unwrap();
        fs::write(blocked.join("proof.txt"), "unrelated").unwrap();
        assert!(move_plane(book, &id, "profile", "2").is_err());
        assert_eq!(fs::read_to_string(blocked.join("proof.txt")).unwrap(), "unrelated");
        assert!(!new.exists());
        verify(&old);
        fs::rename(blocked, db.0.join("unrelated")).unwrap();
        move_plane(book, &id, "profile", "2").unwrap();
        assert!(!old.exists() && crate::attach::all_dirs(&old).is_empty());
        verify(&new);
        delete(book, &id, "3").unwrap();
        assert!(!new.exists() && crate::attach::all_dirs(&new).is_empty());
        verify(&tomb);
        restore(book, &id, "4").unwrap();
        assert!(!tomb.exists() && crate::attach::all_dirs(&tomb).is_empty());
        verify(&new);
        // 兼容旧版：它曾只移动 JSON，把所有附件遗留在原目录。
        delete(book, &id, "5").unwrap();
        for dir in crate::attach::all_dirs(&tomb) {
            fs::rename(&dir, new.with_file_name(dir.file_name().unwrap())).unwrap();
        }
        restore(book, &id, "6").unwrap();
        verify(&new);
        assert_eq!(version_of(&read(book, &id).unwrap()), "7");
    }

    #[test]
    fn failed_commit_puts_record_and_attachments_back_without_duplicate() {
        let db = Book::new();
        let id = db.add("soul", "rollback");
        let src = db.path("soul", &id);
        let dst = db.path("rules", &id);
        let before = fs::read(&src).unwrap();
        let refs = crate::attach::dir_for(&src);
        let target_refs = crate::attach::dir_for(&dst);
        fs::create_dir(&refs).unwrap();
        fs::write(refs.join("proof"), "evidence").unwrap();
        let moves = [(refs.clone(), target_refs.clone()), (src.clone(), dst.clone())];
        let failure = move_then_commit(&moves, || {
            assert!(dst.is_file() && !src.exists() && target_refs.is_dir());
            crate::util::write_atomic_cas(&dst, "new", "stale snapshot")
        }).unwrap_err();
        assert!(failure.msg().contains("文件在读取之后被改过"));
        assert_eq!(fs::read(src).unwrap(), before);
        assert_eq!(fs::read_to_string(refs.join("proof")).unwrap(), "evidence");
        assert!(!dst.exists() && !target_refs.exists());
        assert_eq!(read(db.name(), &id).unwrap().str("plane"), Some("soul"));
    }

    #[test]
    fn second_cas_failure_restores_first_record_exactly() {
        let db = Book::new();
        let id = db.add("rules", "before");
        let path = db.path("rules", &id);
        let raw = format!("  {}\n", fs::read_to_string(&path).unwrap());
        fs::write(&path, &raw).unwrap();
        let entry = locate_record(&db.0, &id).unwrap().unwrap();
        // 用同一路径制造确定的二次 CAS 失败：预检通过，第一写使第二份快照过时。
        let failure = write_record_pair(&entry, &entry.value, &entry, &entry.value).unwrap_err();
        assert!(failure.msg().contains("文件在读取之后被改过"));
        assert_eq!(fs::read_to_string(path).unwrap(), raw);
    }

    #[test]
    fn search_pages_slice_the_ranked_filtered_results() {
        let db = Book::new();
        let first = db.add("rules", "fixture body");
        let second = db.add("rules", "content only");
        db.add("explicit", "fixture body");
        let page = |offset, full| search_filtered(db.name(), "fixture", Some("rules"), 1, offset, SearchFields::All, false, full).unwrap();
        assert_eq!(ids(&page(0, false)), [first]);
        let last = page(1, true);
        assert_eq!(ids(&last), [second]);
        assert_eq!(last.get("total"), Some(&Value::n("2")));
        assert_eq!(last.get("offset"), Some(&Value::n("1")));
        assert!(ids(&page(usize::MAX, false)).is_empty());
        let regex = |limit, offset| search_filtered(db.name(), "^fixture", Some("all"), limit, offset, SearchFields::Content, true, true).unwrap();
        let all = ids(&regex(3, 0));
        assert_eq!(all.len(), 3);
        assert_eq!(ids(&regex(1, 1)), &all[1..2]);
    }

    #[test]
    fn edit_detects_external_write_even_without_revision_change() {
        let fixture = Book::new();
        let book = fixture.name();
        let value = write(book, "explicit", "before", "", "old body").unwrap();
        let id = text(&value, "id").unwrap();
        let path = fixture.path("explicit", &id);
        let mut external = value;
        let Value::Object(map) = &mut external else { panic!("record is not an object"); };
        map.insert("content".into(), Value::s("external write"));
        let bytes = mcp_json::stringify(&external);
        let failure = edit_record(book, &id, "1", |_| {
            write_atomic(&path, &bytes)?;
            Ok((None, None, Some("must not land".into()), Vec::new()))
        }).unwrap_err();
        assert!(failure.msg().contains("文件在读取之后被改过"));
        assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
    }
}
