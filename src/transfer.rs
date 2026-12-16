//! Whole-library transfer. Only the CLI can opt in; no MCP write route.
use crate::mcp_json::{self, Value};
use crate::memory_plane::{self, PLANES, TOMBSTONE_PLANE};
use crate::transfer_archive::{self, ArchiveStats};
use crate::util::{expand_tilde, resolve_root, usage, Args, LibLock, EE, R};
use std::collections::BTreeSet;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const LOCAL_NAMES: &[&str] = &["abook", "abook.exe", ".abook-manifest.json", ".git"];
const WAIT_SECS: u64 = 30;

fn error(message: impl Into<String>) -> EE { EE::Integrity(message.into()) }

fn metadata(path: &Path) -> R<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return true; }
    }
    meta.file_type().is_symlink()
}

fn root_path(requested: &Path) -> R<PathBuf> {
    let absolute = if requested.is_absolute() { requested.to_path_buf() } else { std::env::current_dir()?.join(requested) };
    if let Some(meta) = metadata(&absolute)? {
        if is_link(&meta) || !meta.is_dir() { return Err(error("库根必须是真实目录，不能是链接或文件")); }
        let actual = fs::canonicalize(absolute)?;
        if actual.parent().is_none() { return Err(error("不能把文件系统根目录作为记忆库")); }
        return Ok(actual);
    }
    let name = absolute.file_name().ok_or_else(|| error("无效库根"))?;
    let parent = absolute.parent().ok_or_else(|| error("无效库根父目录"))?;
    let parent = fs::canonicalize(parent).map_err(|e| EE::Io(format!("目标库的父目录必须已存在：{e}")))?;
    Ok(parent.join(name))
}

// The marker is scoped to the same canonical path as the shared library lock.
fn pending_path(root: &Path) -> PathBuf {
    let digest = crate::sha256::digest_hex(root.to_string_lossy().as_bytes());
    root.with_file_name(format!(".abook-import-{}.pending", &digest[..16]))
}

fn clear_pending(marker: &Path, parent: &Path) -> R<()> {
    fs::remove_file(marker)?;
    sync_dir(parent)
}

pub(crate) fn recover_interrupted(root: &Path) -> R<()> {
    let marker = pending_path(root);
    let Some(meta) = metadata(&marker)? else { return Ok(()); };
    if !meta.is_file() || is_link(&meta) || meta.len() > 256 { return Err(error("导入恢复标记异常，请检查库父目录")); }
    let parent = root.parent().ok_or_else(|| error("库根缺少父目录"))?;
    let name = fs::read_to_string(&marker)?;
    let valid_name = name.strip_prefix(".abook-import-stage-").is_some_and(|suffix| !suffix.is_empty()
        && suffix.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c) || c == b'-'));
    if !valid_name { return Err(error("导入恢复标记无效，请检查库父目录")); }
    let previous = parent.join(name).join("previous-library");
    if metadata(root)?.is_none() {
        let backup_dir = previous.parent().ok_or_else(|| error("导入备份路径无效"))?;
        if !metadata(backup_dir)?.is_some_and(|m| m.is_dir() && !is_link(&m))
            || !metadata(&previous)?.is_some_and(|m| m.is_dir() && !is_link(&m)) {
            return Err(error(format!("检测到中断导入，找不到安全的原库备份：{}", previous.display())));
        }
        fs::rename(&previous, root)?;
        sync_dir(backup_dir)?;
        sync_dir(parent)?;
    }
    clear_pending(&marker, parent)
}

fn zip_path(requested: &Path, root: &Path, existing: bool) -> R<PathBuf> {
    let name = requested.file_name().ok_or_else(|| error("无效 ZIP 文件名"))?;
    let parent = requested.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let path = fs::canonicalize(parent)?.join(name);
    if path.starts_with(root) { return Err(error("ZIP 文件必须在库根目录之外")); }
    if let Some(meta) = metadata(&path)? {
        if !existing { return Err(error("目标 ZIP 已存在，未覆盖")); }
        if is_link(&meta) || !meta.is_file() { return Err(error("导入 ZIP 必须是普通文件，不能是链接")); }
    } else if existing {
        return Err(EE::NotFound(format!("找不到 ZIP：{}", path.display())));
    }
    Ok(path)
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

struct Scratch { dir: PathBuf, keep: bool }
impl Scratch {
    fn new(root: &Path) -> R<Self> {
        let parent = root.parent().ok_or_else(|| error("库根缺少父目录"))?;
        let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        for attempt in 0..32 {
            let dir = parent.join(format!(".abook-import-stage-{}-{time:x}-{attempt}", std::process::id()));
            match private_dir(&dir) {
                Ok(()) => return Ok(Self { dir, keep: false }),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        Err(error("不能创建独立导入目录"))
    }
    fn dir(&self, name: &str) -> R<PathBuf> {
        let path = self.dir.join(name);
        private_dir(&path)?;
        Ok(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        if !self.keep { let _ = fs::remove_dir_all(&self.dir); }
    }
}

#[cfg(unix)]
fn sync_dir(path: &Path) -> R<()> { Ok(File::open(path)?.sync_all()?) }
#[cfg(not(unix))]
fn sync_dir(_path: &Path) -> R<()> { Ok(()) }

fn local_name(name: &str) -> bool { LOCAL_NAMES.iter().any(|item| item.eq_ignore_ascii_case(name)) }

fn copy_entry(from: &Path, to: &Path, depth: usize) -> R<()> {
    if depth > 128 { return Err(error("库目录过深，无法安全复制")); }
    let meta = fs::symlink_metadata(from)?;
    if is_link(&meta) { return Err(error(format!("不复制链接：{}", from.display()))); }
    if meta.is_dir() {
        private_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_entry(&entry.path(), &to.join(entry.file_name()), depth + 1)?;
        }
        sync_dir(to)?;
    } else if meta.is_file() {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            opts.mode(0o600 | (meta.permissions().mode() & 0o100));
        }
        let mut output = opts.open(to)?;
        let mut input = File::open(from)?;
        let n = std::io::copy(&mut input, &mut output)?;
        if n != meta.len() { return Err(error("复制期间原文件大小变化，目标库未切换")); }
        output.sync_all()?;
    } else {
        return Err(error(format!("库内含不支持的文件类型：{}", from.display())));
    }
    Ok(())
}

fn copy_live(root: &Path, stage: &Path, replace: bool) -> R<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_str().ok_or_else(|| error("现有库包含非 UTF-8 文件名"))?;
        let local = local_name(name_str);
        if !local && (replace || transfer_archive::excluded_root_name(name_str)) { continue; }
        copy_entry(&entry.path(), &stage.join(name), 0)?;
    }
    Ok(())
}

fn verify_tree(root: &Path) -> R<u64> {
    let planes = root.join("planes");
    if !metadata(&planes)?.is_some_and(|m| m.is_dir() && !is_link(&m)) { return Err(error("planes 必须为普通目录")); }
    memory_plane::verify_layout(root)?;
    let mut ids = BTreeSet::new();
    for &plane in PLANES.iter().chain(std::iter::once(&TOMBSTONE_PLANE)) {
        let plane_path = planes.join(plane);
        if let Some(meta) = metadata(&plane_path)? {
            if !meta.is_dir() || is_link(&meta) { return Err(error("平面必须为普通目录")); }
        }
        let rows = plane_path.join("records");
        let rows_dir = match metadata(&rows)? {
            Some(meta) if meta.is_dir() && !is_link(&meta) => fs::read_dir(&rows)?,
            None if plane == TOMBSTONE_PLANE => continue,
            _ => return Err(error("记录目录结构不合法")),
        };
        for entry in rows_dir {
            let entry = entry?;
            let path = entry.path();
            let ext = path.extension().and_then(|s| s.to_str());
            if !matches!(ext, Some("json" | "md")) || !entry.file_type()?.is_file() { continue; }
            let value = memory_plane::transfer_record_value(&path, plane)?;
            let id = value.str("id").ok_or_else(|| error("记录缺少 ID"))?;
            if !ids.insert(id.to_string()) { return Err(error(format!("库内记录 ID 重复：{id}"))); }
        }
    }
    if let Some(meta) = metadata(&root.join("vault"))? {
        if !meta.is_dir() || is_link(&meta) { return Err(error("vault 必须为普通目录")); }
    }
    Ok(ids.len() as u64)
}

fn destination_exists(root: &Path) -> R<bool> {
    let Some(meta) = metadata(root)? else { return Ok(false); };
    if !meta.is_dir() || is_link(&meta) { return Err(error("目标库不是普通目录")); }
    // An existing empty directory is allowed; never replace a non-library folder.
    if fs::read_dir(root)?.next().transpose()?.is_some() {
        memory_plane::verify_layout(root)?;
    }
    Ok(true)
}

fn publish(root: &Path, stage: &Path, scratch: &mut Scratch, exists: bool) -> R<Option<PathBuf>> {
    sync_dir(stage)?;
    sync_dir(&scratch.dir)?;
    let parent = root.parent().ok_or_else(|| error("目标库缺少父目录"))?;
    sync_dir(parent)?;
    if !exists {
        if metadata(root)?.is_some() { return Err(error("目标库在导入期间出现，未覆盖")); }
        fs::rename(stage, root)?;
        sync_dir(parent).map_err(|e| error(format!("目标已切换，但无法同步父目录，请回读目标状态：{}", e.msg())))?;
        return Ok(None);
    }
    // On platforms without atomic directory exchange, the old tree remains intact in
    // the private sibling even if the process is killed between the two renames.
    let backup = scratch.dir.join("previous-library");
    let marker = pending_path(root);
    let name = scratch.dir.file_name().and_then(|s| s.to_str()).ok_or_else(|| error("暂存目录名无效"))?;
    crate::util::write_atomic(&marker, name)?;
    OpenOptions::new().write(true).open(&marker)?.sync_all()?;
    sync_dir(parent)?;
    if let Err(e) = fs::rename(root, &backup) {
        clear_pending(&marker, parent)?;
        return Err(e.into());
    }
    scratch.keep = true;
    let publish_result = sync_dir(&scratch.dir).and_then(|_| sync_dir(parent)).and_then(|_| fs::rename(stage, root).map_err(Into::into));
    if let Err(e) = publish_result {
        if let Err(undo) = fs::rename(&backup, root) {
            return Err(error(format!("无法切换或回滚目标库：{}；原库保留在 {}；回滚错误：{undo}", e.msg(), backup.display())));
        }
        clear_pending(&marker, parent)?;
        scratch.keep = false;
        return Err(error(format!("导入切换失败，原库已恢复：{}", e.msg())));
    }
    sync_dir(parent).and_then(|_| sync_dir(&scratch.dir)).map_err(|e| error(format!("目标已切换，但无法同步目录；原库在 {}：{}", backup.display(), e.msg())))?;
    clear_pending(&marker, parent).map_err(|e| error(format!("目标已切换，但无法移除恢复标记；原库在 {}：{}", backup.display(), e.msg())))?;
    Ok(Some(backup))
}

#[derive(PartialEq)]
enum Mode { Merge, Replace }

fn options(a: &Args, import: bool) -> R<()> {
    let allowed = if import { &["root", "zip", "mode", "json"][..] } else { &["root", "zip", "json"][..] };
    if !a.pos.is_empty() || a.kv.iter().any(|(key, args)| !allowed.contains(&key.as_str()) || args.len() != 1) {
        return usage(if import { "用法：abook import --zip FILE --mode merge|replace [--root ROOT] [--json]" }
            else { "用法：abook export --zip FILE [--root ROOT] [--json]" });
    }
    Ok(())
}

fn receipt(action: &str, root: &Path, archive: &Path, stats: &ArchiveStats) -> Vec<(&'static str, Value)> {
    vec![
        ("format", Value::s("abook.library-transfer.v1")), ("action", Value::s(action)),
        ("root", Value::s(root.to_string_lossy())), ("zip", Value::s(archive.to_string_lossy())),
        ("files", Value::n(stats.files.to_string())), ("bytes", Value::n(stats.bytes.to_string())),
        ("checksum", Value::s("sha256")),
    ]
}

fn json(fields: Vec<(&str, Value)>) {
    crate::say_line!("{}", mcp_json::stringify(&Value::Object(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect())));
}

pub fn cmd_export(a: &Args) -> R<i32> {
    if !a.has("zip") { return crate::cmd_view::cmd_export(a); }
    options(a, false)?;
    let output = expand_tilde(a.req("zip")?);
    let root = root_path(&resolve_root(a))?;
    let output = zip_path(&output, &root, false)?;
    let _lock = LibLock::acquire(&root, WAIT_SECS)?;
    crate::txn::ensure_transfer_ready(&root)?;
    verify_tree(&root)?;
    let stats = transfer_archive::export(&root, &output)?;
    if a.has("json") { json(receipt("export", &root, &output, &stats)); } else {
        crate::say_line!("已导出 {} 个文件至 {}。ZIP 内含 SHA-256 清单和原库保险箱，请妥善保管。", stats.files, output.display());
    }
    Ok(0)
}

pub fn cmd_import(a: &Args) -> R<i32> {
    options(a, true)?;
    let (mode, label) = match a.get("mode") {
        Some("merge") => (Mode::Merge, "merge"),
        Some("replace") => (Mode::Replace, "replace"),
        _ => return usage("导入必须明确选择 --mode merge（融合去重）或 --mode replace（完全替换）"),
    };
    let input = expand_tilde(a.req("zip")?);
    let root = root_path(&resolve_root(a))?;
    let input = zip_path(&input, &root, true)?;
    let mut scratch = Scratch::new(&root)?;
    let incoming = scratch.dir("incoming")?;
    let stats = transfer_archive::extract(&input, &incoming)?;
    let count = verify_tree(&incoming)?;

    let _lock = LibLock::acquire(&root, WAIT_SECS)?;
    let exists = destination_exists(&root)?;
    if exists { crate::txn::ensure_transfer_ready(&root)?; }
    let (stage, added, deduplicated, changed) = if mode == Mode::Merge && exists {
        let merged = scratch.dir("merged")?;
        copy_live(&root, &merged, false)?;
        if metadata(&merged.join(memory_plane::LAYOUT_MARKER))?.is_none() {
            (incoming.clone(), count, 0, true)
        } else {
            let result = crate::transfer_merge::merge(&merged, &incoming)?;
            (merged, result.added_records, result.deduplicated_records, result.changed)
        }
    } else {
        if exists { copy_live(&root, &incoming, true)?; }
        (incoming.clone(), count, 0, true)
    };
    let backup = if changed {
        verify_tree(&stage)?;
        // Do not retain the input staging copy alongside the old library.
        if stage != incoming { fs::remove_dir_all(&incoming)?; }
        publish(&root, &stage, &mut scratch, exists)?
    } else { None };
    if a.has("json") {
        let mut fields = receipt("import", &root, &input, &stats);
        fields.extend([
            ("mode", Value::s(label)), ("verified", Value::Bool(true)), ("changed", Value::Bool(changed)),
            ("added_records", Value::n(added.to_string())), ("deduplicated_records", Value::n(deduplicated.to_string())),
            ("backup", backup.as_ref().map(|p| Value::s(p.to_string_lossy())).unwrap_or(Value::Null)),
        ]);
        json(fields);
    } else {
        if changed { crate::say_line!("ZIP 已校验，已{}导入至 {}。", if mode == Mode::Merge { "融合" } else { "完全替换" }, root.display()); }
        else { crate::say_line!("ZIP 已校验，库内已有相同数据，未修改。") }
        if let Some(path) = backup { crate::say_line!("导入前的库保留在 {}。", path.display()); }
    }
    Ok(0)
}
