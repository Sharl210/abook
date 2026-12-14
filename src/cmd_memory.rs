//! Plane-aware CLI entry point backed by the same structured runtime as MCP.
use crate::memory_plane;
use crate::mcp_json;
use crate::theme::{Algorithm, Config, InputMode, Request};
use crate::util::*;

fn emit(value: mcp_json::Value) -> R<i32> {
    crate::say_line!("{}", mcp_json::stringify(&value));
    Ok(0)
}

fn root(a: &Args) -> String {
    resolve_root(a).to_string_lossy().to_string()
}

fn required<'a>(a: &'a Args, key: &str) -> R<&'a str> { a.req(key) }

fn body(a: &Args) -> R<String> {
    if let Some(path) = a.get("body-file") {
        if path == "-" {
            let mut value = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut value)?;
            return Ok(value);
        }
        return read_str(&expand_tilde(path));
    }
    if let Some(content) = a.get("content").or_else(|| a.get("body")) {
        return Ok(content.to_string());
    }
    if a.has("stdin") {
        let mut value = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut value)?;
        return Ok(value);
    }
    Err(match usage::<()>("memory write 缺少 --content / --body-file / --stdin") { Err(e) => e, Ok(()) => unreachable!() })
}

fn page_args(a: &Args) -> (usize, usize) {
    // 偏移量必须按后端实际页长算，不能让超大 --limit 跨过中间一段。
    let limit = a.num("limit").or_else(|| a.num("per-page")).unwrap_or(100).clamp(1, 500) as usize;
    let page = a.num("page").unwrap_or(1).max(1) as usize;
    let offset = a.num("offset").map(|v| v.max(0) as usize).unwrap_or_else(|| page.saturating_sub(1).saturating_mul(limit));
    (limit, offset)
}

pub(crate) fn search_page_args(a: &Args) -> R<(usize, usize)> {
    let parse = |key: &str| -> R<Option<usize>> {
        a.get(key).map(|value| value.parse().map_err(|_| EE::Usage(format!("--{key} 必须是非负整数")))).transpose()
    };
    let limit = parse("per-page")?.unwrap_or(20);
    if !(1..=500).contains(&limit) { return usage("--per-page/--limit 必须在 1 到 500 之间"); }
    let offset = if let Some(offset) = parse("offset")? { offset } else {
        parse("page")?.unwrap_or(1).saturating_sub(1).saturating_mul(limit)
    };
    Ok((limit, offset))
}

#[cfg(test)]
#[test]
fn memory_pages_handle_cli_aliases_offset_and_the_effective_limit() {
    let args = |cmd: &str, opts: &[&str]| {
        let argv: Vec<_> = ["memory", cmd].into_iter().chain(opts.iter().copied()).map(str::to_string).collect();
        Args::parse(&argv).unwrap()
    };
    for name in ["search", "recall"] {
        let a = args(name, &["--limit", "3", "--page", "2"]);
        assert_eq!(search_page_args(&a).unwrap(), (3, 3));
        let a = args(name, &["--per-page", "3", "--offset", "4", "--page", "2"]);
        assert_eq!(search_page_args(&a).unwrap(), (3, 4));
    }
    for name in ["list", "trash"] {
        let a = args(name, &["--limit", "501", "--page", "2"]);
        assert_eq!(page_args(&a), (500, 500));
    }
}

fn field_value(value: &mcp_json::Value, field: &str) -> Option<mcp_json::Value> {
    let key = match field.to_ascii_uppercase().as_str() {
        "ID" => "id", "TITLE" => "title", "BODY" | "MEMORY_BODY" => "content",
        "READ_WHEN" => "read_when", "STATUS" => "status", "REVISION" => "revision",
        "PLANE" => "plane", other => return value.get(other.to_ascii_lowercase().as_str()).cloned(),
    };
    value.get(key).cloned()
}

fn theme_algorithm(a: &Args) -> R<Algorithm> {
    match required(a, "algorithm")? {
        "aplus" => Ok(Algorithm::APlus),
        "aplusplus" => Ok(Algorithm::APlusPlus),
        value => usage(format!("未知主题算法 `{value}`；可用 aplus/aplusplus")),
    }
}

fn theme_input(a: &Args) -> R<InputMode> {
    match required(a, "input")? {
        "title" => Ok(InputMode::Title),
        "full" => Ok(InputMode::Full),
        value => usage(format!("未知主题输入模式 `{value}`；可用 title/full")),
    }
}

fn theme_config(a: &Args) -> R<(Config, bool)> {
    let algorithm = theme_algorithm(a)?;
    let input = theme_input(a)?;
    let mut config = Config::new(algorithm, input);
    if let Some(value) = a.get("rank") {
        config.rank = value.parse().map_err(|_| EE::Usage("--rank 必须是正整数".into()))?;
        if config.rank == 0 { return usage("--rank 必须大于 0"); }
    }
    if let Some(value) = a.get("neighbors") {
        config.neighbors = value.parse().map_err(|_| EE::Usage("--neighbors 必须是正整数".into()))?;
        if config.neighbors == 0 { return usage("--neighbors 必须大于 0"); }
    }
    if let Some(value) = a.get("similarity") {
        config.similarity = value.parse().map_err(|_| EE::Usage("--similarity 必须是 0 到 1 之间的数值".into()))?;
        if !config.similarity.is_finite() || !(0.0..=1.0).contains(&config.similarity) {
            return usage("--similarity 必须在 0 到 1 之间");
        }
    }
    if let Some(value) = a.get("lexical-weight") {
        config.lexical_weight = value.parse().map_err(|_| EE::Usage("--lexical-weight 必须是 0 到 1 之间的数值".into()))?;
        if !config.lexical_weight.is_finite() || !(0.0..=1.0).contains(&config.lexical_weight) {
            return usage("--lexical-weight 必须在 0 到 1 之间");
        }
    }
    Ok((config, a.has("profile")))
}

fn cmd_theme_request(a: &Args, sub: &str, has_sub_position: bool) -> R<i32> {
    if has_sub_position && a.pos.len() != 1 {
        return usage(format!("memory {sub} 不接受多余位置参数"));
    }
    if !has_sub_position && !a.pos.is_empty() {
        return usage(format!("{sub} 不接受位置参数；参数应使用具名选项"));
    }
    if !a.has("json") { return usage(format!("{sub} 必须显式传入 --json")); }
    let mut allowed = vec!["root", "algorithm", "input", "rank", "neighbors", "similarity", "lexical-weight", "profile", "json"];
    match sub {
        "themes" => {},
        "theme-search" => allowed.extend(["query", "limit", "per-page"]),
        "theme-members" => allowed.extend(["id", "cluster"]),
        _ => return usage(format!("未知 theme 子命令 `{sub}`；可用 themes/theme-search/theme-members")),
    }
    for key in a.kv.keys() {
        if !allowed.contains(&key.as_str()) {
            return usage(format!("{sub} 不接受 --{key}"));
        }
    }

    let (config, profile) = theme_config(a)?;
    let request = match sub {
        "themes" => Request::Themes,
        "theme-search" => {
            let query = required(a, "query")?;
            let raw_limit = required(a, "limit")?;
            let limit = raw_limit.parse::<usize>().map_err(|_| EE::Usage("--limit 必须是 1 到 100 的整数".into()))?;
            if !(1..=100).contains(&limit) { return usage("--limit 必须在 1 到 100 之间"); }
            Request::Search { query, limit }
        }
        "theme-members" => match (a.get("id"), a.get("cluster")) {
            (Some(id), None) => Request::Members { id },
            (None, Some(cluster)) => Request::ClusterMembers { cluster },
            (Some(_), Some(_)) => return usage("theme-members 只能二选一：--id 记录ID 或 --cluster 主题簇ID"),
            (None, None) => return usage_hint(
                "theme-members 需要 --id 或 --cluster",
                "记录所属主题用 --id；某个簇的成员用 --cluster，id 取自 memory themes 的 clusters[].id",
            ),
        },
        _ => unreachable!(),
    };
    let root = root(a);
    let records = memory_plane::load_theme_records(&root, config.input == InputMode::Full)?;
    emit(crate::theme::run(records, config, request, profile)?)
}

fn cmd_theme(a: &Args) -> R<i32> {
    cmd_theme_request(a, &a.pos_or(0, ""), true)
}

pub fn cmd_theme_search(a: &Args) -> R<i32> {
    cmd_theme_request(a, "theme-search", false)
}

pub fn cmd_theme_members(a: &Args) -> R<i32> {
    cmd_theme_request(a, "theme-members", false)
}

pub fn cmd_memory(a: &Args) -> R<i32> {
    let sub = a.pos_or(0, "context");
    if sub == "themes" {
        return cmd_theme(a);
    }
    if ["algorithm", "input", "rank", "neighbors", "similarity", "lexical-weight", "profile"].iter().any(|key| a.has(key)) {
        return usage("主题实验参数只适用于 memory themes/theme-search/theme-members");
    }
    let root = root(a);
    match sub.as_str() {
        "init" => {
            memory_plane::initialize_layout(&root)?;
            emit(mcp_json::Value::obj([("layout", mcp_json::Value::s(memory_plane::LAYOUT_MARKER))].into_iter().map(|(k,v)| (k.to_string(),v)).collect()))
        }
        "index" => emit(memory_plane::index(&root)?),
        "outline" => emit(memory_plane::outline(&root)?),
        "context" => emit(memory_plane::context(&root)?),
        "paths" => emit(memory_plane::paths(&root)?),
        "export" => emit(memory_plane::export(&root, a.get("plane"))?),
        "write" | "add" => {
            let plane = required(a, "plane")?;
            let title = required(a, "title")?;
            let content = body(a)?;
            emit(memory_plane::write(&root, plane, title, a.get("read-when").unwrap_or(""), &content)?)
        }
        "read" | "show" => {
            let value = memory_plane::read(&root, required(a, "id")?)?;
            match a.get("field") {
                Some(field) => emit(field_value(&value, field).ok_or_else(|| match usage::<()>(format!("memory get 没有字段: {field}")) { Err(e) => e, Ok(()) => unreachable!() })?),
                None => emit(value),
            }
        }
        "list" | "ls" => {
            let plane = a.get("plane").unwrap_or("all");
            let (limit, offset) = page_args(a);
            let filter = memory_plane::ListFilter {
                status: a.get("status").map(str::to_string),
                kind: a.get("kind").map(str::to_string),
                include_deleted: a.has("include-deleted") || a.has("deleted"),
            };
            emit(memory_plane::list_filtered(&root, plane, limit, offset, &filter, a.has("full"))?)
        }
        "search" | "recall" => {
            let fields = match a.get("field").or_else(|| a.get("fields")) {
                Some(name) if name.eq_ignore_ascii_case("title") => memory_plane::SearchFields::Title,
                Some(name) if name.eq_ignore_ascii_case("content") || name.eq_ignore_ascii_case("body") => memory_plane::SearchFields::Content,
                Some(name) if name.eq_ignore_ascii_case("read-when") || name.eq_ignore_ascii_case("read_when") => memory_plane::SearchFields::ReadWhen,
                Some(name) if name.eq_ignore_ascii_case("all") => memory_plane::SearchFields::All,
                Some(name) => return usage(format!("未知检索字段 `{name}`；可用 all/title/content/read-when")),
                None => memory_plane::SearchFields::All,
            };
            let (limit, offset) = search_page_args(a)?;
            emit(memory_plane::search_filtered(
                &root,
                required(a, "query")?,
                a.get("plane"),
                limit,
                offset,
                fields,
                a.has("regex"),
                a.has("full"),
            )?)
        }
        "panel-search" => {
            if a.pos.len() != 1 || a.kv.keys().any(|key| !["root", "query", "per-page", "limit", "per_page", "perpage", "count", "n", "offset", "page", "p", "json"].contains(&key.as_str())) {
                return usage("memory panel-search 仅接受 --query、--per-page、--limit、--offset、--root 和 --json");
            }
            let (limit, offset) = search_page_args(a)?;
            emit(memory_plane::panel_search(&root, required(a, "query")?, limit, offset)?)
        }
        "grep" => emit(memory_plane::grep(
            &root,
            required(a, "pattern").or_else(|_| required(a, "query"))?,
            a.get("plane"),
            a.num("context").unwrap_or(0) as usize,
            a.has("regex"),
        )?),
        "trash" | "deleted" => {
            let (limit, offset) = page_args(a);
            emit(memory_plane::trash(&root, a.get("plane"), limit, offset)?)
        }
        "history" | "log" => emit(memory_plane::history(
            &root,
            required(a, "id")?,
            a.num("per-page").unwrap_or(50) as usize,
        )?),
        "merge" => emit(memory_plane::merge(
            &root,
            required(a, "id")?,
            required(a, "into")?,
            a.get("title"),
            required(a, "expect-revision")?,
            required(a, "expect-into-revision")?,
        )?),
        "split" => emit(memory_plane::split(
            &root,
            required(a, "id")?,
            required(a, "expect-revision")?,
            a.get("separator").as_deref(),
            a.get("to-plane").or_else(|| a.get("plane")).as_deref(),
        )?),
        "set" | "append" | "patch" => edit_record(a, &root, &sub),
        "update" | "edit" => {
            let content = if a.get("body-file").is_some() || a.has("stdin") {
                Some(body(a)?)
            } else {
                a.get("content").or_else(|| a.get("body")).map(str::to_string)
            };
            emit(memory_plane::update(&root, required(a, "id")?, required(a, "expect-revision")?, a.get("title"), a.get("read-when"), content.as_deref(), &parse_fields(a)?)?)
        }
        "delete" | "rm" => emit(memory_plane::delete(&root, required(a, "id")?, required(a, "expect-revision")?)?),
        "restore" => emit(memory_plane::restore(&root, required(a, "id")?, required(a, "expect-revision")?)?),
        "move-plane" | "move" => emit(memory_plane::move_plane(&root, required(a, "id")?, required(a, "to-plane")?, required(a, "expect-revision")?)?),
        _ => usage(format!("未知 memory 子命令 `{sub}`；可用 init/index/outline/context/paths/export/write/read/list/search/grep/trash/history/merge/update/delete/restore/move-plane")),
    }
}

fn edit_record(a: &Args, root: &str, sub: &str) -> R<i32> {
    use mcp_json::Value;
    fn edit_field(field: &str) -> R<String> {
        let key = field.trim().to_ascii_lowercase().replace('-', "_");
        let key = match key.as_str() { "body" | "memory_body" => "content".into(), _ => key };
        if key.is_empty() || matches!(key.as_str(), "id" | "revision" | "plane" | "status" | "format"
            | "created_at" | "updated_at" | "memory_revision" | "legacy_ids" | "immutable"
            | "merged_from" | "merged_into" | "relations" | "tags" | "entities") {
            return usage(format!("字段 {field} 不用于文本编辑"));
        }
        Ok(key)
    }
    let id = a.need_pos(1, "记录 ID")?;
    let expected = required(a, "expect-revision")?;
    let max = if sub == "set" { 4 } else { 2 };
    if a.pos.len() > max { return usage(format!("{sub} 收到多余位置参数")); }
    let key = match sub {
        "set" => edit_field(a.need_pos(2, "字段名")?)?,
        "patch" => match a.get("in") {
            Some("body") => "content".into(),
            Some("field") => edit_field(required(a, "field")?)?,
            Some(_) => return usage("--in 只接受 body 或 field"),
            None => a.get("field").map(edit_field).transpose()?.unwrap_or_else(|| "content".into()),
        },
        _ => "content".into(),
    };
    let payload = if sub == "append" {
        let payload = crate::cmd_edit::read_payload(a)?;
        if payload.trim().is_empty() { return usage("没有要追加的内容"); }
        payload
    } else { String::new() };
    let value = memory_plane::edit_record(root, id, expected, |record| {
        let (old, legacy) = (record.get(&key), record.get("legacy_fields"));
        let old = match old {
            Some(Value::String(value)) => value.as_str(),
            Some(Value::Null) | None => {
                // Migrated Markdown can store its custom headers in legacy_fields.
                match legacy {
                    Some(Value::Array(fields)) => fields.iter().find_map(|field| match (field.get("key"), field.get("value")) {
                        (Some(Value::String(name)), Some(Value::String(v))) if name.eq_ignore_ascii_case(&key) => Some(v.as_str()),
                        _ => None,
                    }).unwrap_or(""),
                    _ => "",
                }
            }
            _ => return usage("只能编辑文本字段"),
        };
        let value = match sub {
            "set" => {
                if a.pos.get(3).is_some() && a.get("value").is_some() { return usage("值只能用位置参数或 --value 指定一次"); }
                a.pos.get(3).map(String::as_str).or_else(|| a.get("value"))
                    .ok_or_else(|| EE::Usage("缺少字段值；清空请显式传入空字符串".into()))?.to_owned()
            }
            "append" => {
                let newline = if old.is_empty() || old.ends_with('\n') { "" } else { "\n" };
                format!("{old}{newline}{}", payload.trim_end())
            }
            "patch" => {
                let needle = required(a, "old")?;
                if needle.is_empty() { return usage("--old 不能为空"); }
                let hits = old.matches(needle).count();
                if hits == 0 { return notfound(format!("字段 {key} 中未找到要替换的文本")); }
                if hits > 1 && !a.has("all") { return usage(format!("命中 {hits} 处，确认全部替换请加 --all")); }
                old.replace(needle, a.get("new").unwrap_or(""))
            }
            _ => unreachable!(),
        };
        Ok(match key.as_str() {
            "title" => (Some(value), None, None, Vec::new()),
            "read_when" => (None, Some(value), None, Vec::new()),
            "content" => (None, None, Some(value), Vec::new()),
            _ => (None, None, None, vec![(key, value)]),
        })
    })?;
    emit(value)
}

/// 解析 `--field KEY=VALUE`，可重复。
///
/// 头部字段（KIND/MATURITY/AUTHORITY/KEYS/NOT_FOR/ENTITIES 等）此前没有任何
/// 写入路径，想改只能删掉整条重写——那会断掉 ID、关系链接和附件清单。
/// 用可重复的 `--field` 而不是给每个字段开一个专用 flag：头部字段是开放集合，
/// 每加一个就改一次参数面不现实。
fn parse_fields(a: &Args) -> R<Vec<(String, String)>> {
    let mut out = Vec::new();
    for raw in a.kv.get("field").map(|v| v.as_slice()).unwrap_or(&[]) {
        let (key, value) = match raw.split_once('=') {
            Some((k, v)) => (k.trim(), v),
            None => return usage(format!("--field 需要 KEY=VALUE 形式，收到: {raw}")),
        };
        if key.is_empty() {
            return usage(format!("--field 的键不能为空: {raw}"));
        }
        out.push((key.to_string(), value.to_string()));
    }
    Ok(out)
}
