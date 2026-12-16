//! abook — the AgentsBook memory-book command line tool.
//!
//! One binary, no dependencies, every memory-book operation behind a
//! subcommand. The tool owns the mechanics; the model only needs to know the
//! commands.

mod atlas;
mod book;
mod merge;
mod parse;
mod rx;
mod search;
mod idx;
mod related;
mod num;
mod semantic;
mod paging;
mod schema;
mod selftest;
mod cmd_admin;
mod cmd_branch;
mod spec;
mod spec_text;
mod cmd_spec;
mod cmd_edit;
mod cmd_audit;
mod attach;
mod cmd_path;
mod cmd_view;
mod cmd_read;
mod cmd_skill;
mod cmd_vault;
mod cmd_write;
mod cmd_write_sync;
mod query;
mod rec;
mod splice;
mod sha256;
mod util;
mod vault;
mod selfupdate;
mod out;
mod guard;
mod mcp_json;
mod mcp;
mod mcp_registry;
mod migration;
mod memory_plane;
mod cmd_memory;
mod theme;
mod txn;
mod transfer;
mod transfer_archive;
mod transfer_merge;

use std::io::IsTerminal;

use util::*;

// Comes from build.rs, which derives it from the release tag (`v1.6.1` ->
// `1.6.1`). `CARGO_PKG_VERSION` was the old source and it lied: the field was
// never bumped across v1.0.0..v1.6.1, so every published binary claimed 1.0.0.
pub(crate) const VERSION: &str = env!("ABOOK_VERSION");

/// How long a write command waits for the library lock before giving up.
///
/// Long enough that two ordinary writes serialise instead of failing, short
/// enough that a wedged process does not hang a build script for minutes.
const LOCK_WAIT_SECS: u64 = 30;

pub(crate) fn help_text_public() -> String {
    help_text()
}

fn help_text() -> String {
    format!(
        r#"abook {VERSION} — 记忆库命令行工具（单二进制，无需另装依赖）

用法: abook [mcp] [stdio]        非交互无参数/显式 mcp 启动 MCP stdio
      abook cli <命令> [参数...] 强制走 CLI；已有 abook <命令> 保持兼容

═══ 先看这两条 ═══
  abook detect              我在什么平台、工具装好没有、该用哪个架构包
  abook help                本帮助
  abook selftest            内置自检（解析/校验/正则/模糊/搜索分级）

═══ 整库迁移 ═══
  export --zip FILE         导出整库，ZIP 内带 SHA-256 清单；不覆盖已有文件
  import --zip FILE --mode merge|replace
                            校验后融合去重或完全替换；原库保留供回退
  两个命令均支持 --root PATH 和 --json。ZIP 含保险箱，请妥善保管。

═══ 读：了解库 ═══
  init [--root PATH]        初始化一个空记忆库（含地图、名册、保险箱）
  state                     库状态：记录数、地图数、收录时刻、一致性
  stats                     分布：KIND / MATURITY / STATUS，支持 --page
  paths                     打印全部路径
  tree [--flat]             分支树：条目数 / 体积 / 行数 / 最近活跃（有 PARENT 则缩进）
  path <记录|分支>          反查：记录所属分支链；给分支名则向下展开子树
  attach <子命令> <记录>    附件（文件域）：list / add / get / rm / path / check
  budget [记录]             预载与单条读取的字节预算（对照规则上限）
  audit [--all] [--json]    全库格式审计：纠偏了多少处、有无 ERROR
  lint                      头部完整性与命名规范检查
  doctor [--fix]            健康检查
  fix | repair [记录]       修正头部可自动修的项（默认预演，--apply 才写）
  reconcile                 目录 / 地图 / 名册三方对账

═══ 找：搜索（按代价分级，默认 L1）═══
  search <词> [更多词]      多词默认 AND
      --level N             1=字面 2=正则/模糊 3=语义 4=语义+扩展 5=深度
      --regex PAT           正则（自研引擎，支持 [] () | {{n,m}} \d \w ^ $ \b）
      --fuzzy --distance N  模糊，允许 N 处编辑
      --literal             强制字面
      --raw-lines           按 KEY=value 整行匹配（如 ^ID=）
      --semantic            语义检索（BM25 + 关联扩展）
      --deep                L5 深度扩展      --no-expand  纯词频
      --field F1,F2         限定字段        --context N  片段上下文行
      --lib canonical|candidate|both       --max N
      --include-deleted  --hide-promoted   --case  区分大小写
      --page N --per-page N  --json
  recall <查询词>            分级召回：词面 → READ_WHEN → 分支摘要
  grep <文本>               逐行原文搜索，--context N
  index [关键词]            Index.md 路由
  identity [关键词]         凭据身份索引（Global.md 该节，不含任何凭据值）
  atlas [lib] [--card 分支] 地图分支与卡片字段
  recent                    最近变更
  log [--page N]            变更记录，带大小
  map [canonical|candidate] 地图概览：分支数、路径数、收录时刻

═══ 看：单条记录 ═══
  show <记录>               全字段 + 正文；--page/--per-page 分页；--json
                            --fields 显示完整字段值；--deviations 看纠偏
  get <记录> [字段]         取一个字段；不带字段名则列全部字段名与长度
  cat <记录>                只输出正文
  diff <记录A> <记录B>      字段级差异
  history [关键词]          变更记录，支持 --page
  staging [子命令]          待决暂存件；--show <名> 看全文
  staging resolve <名> --decision 结论 [--ref 记录ID]
                            结清一件：原文保留，结论追加，移入 staging/closed/
  review [关键词]           晋升记录；--show <名> 看全文
  memory <子命令>           显式六平面库：init/index/outline/context/paths/export/write/read/list/search/panel-search/update/delete/restore；panel-search 按凭据→常驻→按需顺序分页，不改变普通召回
      --plane soul|rules|profile|explicit|long_term|episodic
      --root PATH --id ID --title T --content TEXT --read-when W --query Q
      memory themes --algorithm aplus|aplusplus --input title|full --json
  theme-search --algorithm aplus|aplusplus --input title|full --query Q --limit N --json
  theme-members --algorithm aplus|aplusplus --input title|full --id ID|--cluster 簇ID --json
      句云实验只读 long_term/episodic；rules、上三层和凭据库不参加，不写回库

═══ MCP 主入口（新模型）═══
  mcp                       MCP stdio；现代客户端从 server/discover/tools/list 发现
  memory <子命令>           六平面结构化记忆：soul/rules/profile/explicit/long_term/episodic
      context/index/paths/export/write/read/list/search/update/delete/restore
  memory_batch_*             批量预览、应用、状态和回滚
  vault <子命令>             credentials 独立保险箱，不进入普通记忆 export

旧 `write`/`promote`/`demote`/`candidate`/`canonical` 入口只为历史库迁移和兼容保留，不属于新 MCP 生命周期。

═══ 写：旧 CLI 兼容改动（新 MCP 请用 memory_*）═══
  write --title T --read-when W --body-file F
      --kind --maturity --authority --summary --keys --concepts --entities
      --not-for --evidence --uncertainty --source --related --supersedes
      --branch --project --task --session --lib candidate|canonical
      --dry-run --approve
  edit <记录> --body-file F 整篇重写正文（--dry-run --approve）
  set <记录> <字段> <值>    改单个字段
  unset <记录> <字段>       删单个字段
  append <记录>             追加正文（--text / --file / stdin）
  prepend <记录>            前置正文
  patch <记录> --old A --new B [--field F] [--all]   文本替换
  update <记录> --title T ...   批量改字段
  delete <记录> [--hard]    软删（默认）/ 物理删
  commit --slug S --body-file F  写一条 canonical/commits 变更记录（--dry-run）
  restore <记录>            恢复软删
  rename <记录> <新名> [--title]   改名或改标题
  move <记录> <分支>        换分支
  copy <记录> [--to canonical|candidate]   复制
  merge <记录A> <记录B> ... [--title T] [--remove-sources]   合并成新记录（源记录标记 SUPERSEDED，仍可检索）
  split <记录> --at <文本>  在指定位置拆成两条
  promote <候选> [--branch B]    候选 → 正式（需 --approve）
  promote --all [--kind K] [--maturity M] [--q 词] [--branch B]
          把候选库里所有尚未晋升的记录一次晋升完（需 --approve）。
          已晋升的溯源副本不计入，已软删的跳过并列出。
          地图、索引、计数、变更日志各写一次，不是每条各写一次。
  demote <正式>             正式 → 候选（需 --approve）

═══ 修：格式问题 ═══
  check [记录|-]            检查一条（或 stdin），只报不改
  refs [--fix]              全库检查引用是否指得着；--fix 只修能唯一推导的
  related <ID>              从一条记录走到相邻记录（显式引用/共享键/共享硬标识符）
  num [记录]                短编号（C1/N2）与完整编号互查
  num --of <号>             反查：短号 -> 完整编号
  repair [记录] [--apply]   按校验器自动修复，默认预演
  normalize [lib] [--dry-run]   旧命名升级为新方案
  refresh [lib]             按磁盘重建地图并推进收录时刻
  sync                      同步 Global 计数与地图收录时刻

═══ 保险箱 ═══
  vault ls                  列条目（标识 + 用途）
  vault search --query Q    查标识、用途与正文，返回命中凭据；--stdin 可从标准输入读查询词
      --metadata-only       搜索正文但只返回标识和用途；--limit N --offset N 分页
  vault get <标识>          取明文；--purpose-only 只给用途
  vault put <标识> --purpose P (--body B | --body-file F | --stdin)
  vault rm <标识>           删除条目
  vault lint                名册与目录对账
  vault repair              重建名册
  vault verify              逐条解密自检
  （别名：list/ledger/names/reconcile）

═══ 迁移与事务 ═══
  migrate [--format entries] [--staging-root PATH] [--activate]  扫描旧库；可生成并激活隔离六平面迁移树
                             --verify [--staging-root PATH] [--source-root PATH] 只读核验迁移树
                             --recover 处理迁移 receipt 的崩溃恢复
                             --rollback --backup-root PATH 回滚到迁移前库
  txn preview|apply|rollback|status  批次事务操作
  recover [--dry-run|--apply]  未完成事务恢复

═══ 安装与平台 ═══
  detect                    平台识别 + 库根自检（程序是否与库同目录）
  install [--url URL]       首次安装：下载本机架构的二进制，放进库根
  upgrade [--check]         自我更新：按当前架构取最新版并替换正在运行的这个文件
                            源按序回退（GitHub → 三个镜像 → jsDelivr），
                            下来先校验 sha256 再跑自检，不过就回滚
                            --check 只查询不安装；--url 指向镜像或本地目录
  commands                  机器可读：本二进制真正分派的全部命令名（每行一条）
  describe [命令]           查询某个命令允许的参数（AI 调用前先用它核对，别猜）
  branch <列出|加|改名|删> 管理地图分支卡
  recount                   按磁盘实际重算各分支 COUNT/MAXSIZE
  leftover [--apply]        扫描中断写入残留的 .tmp 文件（--apply 才删）
  version                   版本

═══════ 通用参数 ═══
  --page N --per-page N     所有列表命令都分页（默认 200，0=不分页）
  --json                    机器可读输出
  --dry-run                 预演，不写盘
  --approve                 授权写正式库
  --root PATH               指定库根（覆盖自动定位）

═══ 库根怎么定（不依赖环境变量）═══
  程序自己所在的目录就是库根：abook 和 Global.md / Index.md 放在一起，
  谁都不用 export 什么，换 shell、换会话、换调用方式，答案都一样。
  优先级从高到低：
    1. --root 显式指定
    2. 程序所在目录（该目录含 Global.md / Index.md / canonical / candidate）
    3. ABOOK_ROOT（仅为老脚本兼容，可留空）
    4. ~/AgentsBook

═══ 环境变量（全部可留空，不设也能正常工作）═══
  ABOOK_ROOT        仅兼容老脚本；与程序所在目录冲突时以程序目录为准
  ABOOK_UTC_OFFSET  UTC 偏移秒数（默认自动探测）
  ABOOK_BASE_URL    安装下载基址

═══ 退出码 ═══
  0 成功  2 用法  3 未找到  4 需批准/受阻  5 完整性问题  6 IO

═══ 每个命令接受哪些参数 ═══
写错参数名会被直接拒绝（不会静默忽略）。下面按命令列出可用的值参数。

有 --json 的命令（输出单个可解析 JSON 文档，其余命令传了会被拒绝）：
  state stats paths tree audit list show get diff recall search grep
  index atlas recent log history budget export reconcile vault
  detect version selftest

  write      --title --read-when --not-for --body-file --lib --approve --dry-run --force
  update     --title --body --body-file --approve --dry-run
  set        --value --dry-run
  unset      --text --file --body
  append     --text --file --dry-run
  prepend    --dry-run
  patch      --old --new --field --in --all --dry-run
  rename     --title --dry-run
  move       --dry-run
  copy       --to --approve --dry-run
  merge      --title --remove-sources --approve --dry-run
             合并结果是一条新记录；--remove-sources 把源记录标成 SUPERSEDED
             （仍留在库里可检索，不等于删除）
  split      --at --dry-run
  delete     --hard --approve --dry-run
  restore    --approve --dry-run
  promote    --branch --approve --force --dry-run
  demote     --approve --dry-run

  show       --field --fields --page --per-page --deviations --json
  list       --lib --kind --status --maturity --tag --q --page --per-page
  recall     --q --limit --all --body --raw --include-promoted --json
  export     --lib --format --out --include-deleted
  index      --limit
  atlas      --card
  history    --limit
  recent     --limit
  budget     --json

  search     --field --lib --max --case
             --regex|--re|--literal|--exact   精确/模式匹配
             --fuzzy|--approx --distance N    模糊（编辑距离）
             --whole-line                     整行匹配
             --semantic|--sem --level 1..5    分级语义
             --deep --min-score N --context N 深度/阈值/上下文行
             --and --no-expand --lines --raw-lines --hide-promoted --include-deleted
  grep       --context

  vault      子命令：ls get put rm ledger export import verify rekey
                     lint（名册对账） repair（重建名册） names（只列文件名）
  skill      子命令：guide new candidate candidates read decide lint path
                     Skill 约定与候选反哺；候选落 ~/AgentSkills/<名>/candidates/
  spec       不带名字列目录；spec <名> 取回该规范全文
                     可用：plan ulw security compaction maintenance magic skill
                           attach vault stopbudget integrity ui promote curation
  detect  install  upgrade  self-update  version  selftest  migrate  txn  recover  help

═══ 参数拼写容错 ═══
  --limit / --size 会被当成 --per-page；--offset 当成 --page。
  其余拼错的名字会立刻报错并给出最接近的正确写法，不会静默当没看见。


═══ 分级搜索怎么选 ═══
代价随库增长，下表是相对量级不是固定耗时；括号内为 508 条 / 2.7MB 实测。
  L1 最省   确定记得原词          → search 词                    （约 23ms）
  L2 中     记不准 / 要模式匹配    → search 词 --fuzzy / --regex  （约 39ms）
  L3 较高   只有概念，词不确定     → search 词 --level 3          （约 95ms）
  L4 较高   想找"换个说法的同一件事" → search 词 --semantic         （约 94ms）
  L5 最高   准确定位不到，要广撒网  → search 词 --deep              （约 98ms）

L3/L4/L5 都要先建整库索引，所以三者耗时接近；差别在扩展轮次能捞到
多少前几档漏掉的东西，而不是快慢。日常用 L1/L2，找不到再往上加。
"#
    )
}

/// Architecture detection plus PATH self-check. Answers the one question the
/// calling model needs before anything else: is the tool installed and
/// reachable by bare name, and if not, which artifact does this device need?

/// The single source of truth for platform -> release artifact name.
/// `detect` and `install` both call this so they can never drift apart, and
/// the names here must match `.github/workflows/build.yml` exactly.
pub(crate) fn target_triple(os: &str, arch: &str) -> Option<&'static str> {
    Some(match (os, arch) {
        ("android", "aarch64") => "aarch64-linux-android",
        ("android", "arm") => "armv7-linux-androideabi",
        ("android", "x86_64") => "x86_64-linux-android",
        ("android", "x86") => "i686-linux-android",
        ("linux", "x86_64") => "x86_64-unknown-linux-musl",
        ("linux", "aarch64") => "aarch64-unknown-linux-musl",
        ("linux", "arm") => "armv7-unknown-linux-musleabihf",
        ("linux", "x86") => "i686-unknown-linux-musl",
        ("linux", "riscv64") => "riscv64gc-unknown-linux-gnu",
        ("linux", "loongarch64") => "loongarch64-unknown-linux-gnu",
        ("windows", "x86_64") => "x86_64-pc-windows-gnullvm",
        ("windows", "x86") => "i686-pc-windows-gnullvm",
        ("windows", "aarch64") => "aarch64-pc-windows-gnullvm",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("macos", "aarch64") => "aarch64-apple-darwin",
        _ => return None,
    })
}

/// Release artifact file name for a target. Windows keeps the `.exe` suffix.
fn artifact_name(target: &str) -> String {
    if target.contains("windows") {
        format!("abook-{target}.exe")
    } else {
        format!("abook-{target}")
    }
}

fn cmd_detect(a: &Args) -> R<i32> {
    let arch = std::env::consts::ARCH;
    let os = std::env::consts::OS;
    let target = match target_triple(os, arch) {
        Some(t) => t,
        None => return usage(format!("不支持的平台: {os}/{arch}")),
    };
    let exe = if os == "windows" { "abook.exe" } else { "abook" };

    // "Ready" is one question now: does this binary sit in the library folder?
    //
    // It used to be a `PATH` scan, which answered a different question — "can
    // the shell find the bare word `abook`" — and answered it differently in
    // every shell. A build directory could make it say 就绪 and the next session
    // said 需要初始化, with the library untouched either way. Where the program
    // is on disk decides where its data is, so that is what gets reported.
    let me = crate::util::self_path();
    let self_str = me
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| std::env::args().next().unwrap_or_default());
    let root = resolve_root(a);
    // 判"库有没有初始化"要同时认两种布局，否则新版库会被自己判成未初始化：
    //   - 旧 marker 布局：Global.md / Index.md；
    //   - 六平面布局：abook.memory.layout.v1 标记文件（`memory init` 的产物）。
    // 初始化好的新库只带 `planes/` 和 `abook.memory.layout.v1`，不带 Global.md，
    // 所以只看旧文件会让 `detect --root <新库>` 报 initialized:false —— 用户已经
    // 建好库却被告知"需要初始化"，这是判定错，不是库的问题。
    let initialized = root.join("Global.md").is_file()
        || root.join("Index.md").is_file()
        || root.join(crate::memory_plane::LAYOUT_MARKER).is_file()
        || root.join("planes").is_dir();
    // `in_root` 只作诊断信息，不再当就绪前提。
    //
    // 原先把就绪判成 `in_root && initialized`，等于要求二进制必须和库放在同一
    // 目录。但 MCP 服务是由客户端按配置拉起的，库根完全可以写在启动参数里
    // （`mcp stdio --root <库根>`），这时二进制放在哪里都无所谓。把 in_root
    // 当硬条件会让"配置期固定库根"这种本就该支持的用法一直报 ready=false，
    // 然后被当成环境没装好去排查。
    let in_root = me
        .as_ref()
        .and_then(|p| p.parent())
        .map(|d| d == root.as_path())
        .unwrap_or(false);

    // 截断防护的可用性。放在 detect 里而不是文档里，是因为"这台机器上到底
    // 生效没有"只有程序自己能回答；写在文档里的承诺无法被核对。
    let guard = crate::guard::support();

    if a.has("json") {
        println!(
            "{{\"os\":{},\"arch\":{},\"target\":{},\"exe\":{},\"self\":{},\"root\":{},\
\"initialized\":{},\"in_root\":{},\"ready\":{},\
\"guard\":{{\"platform\":{},\"functional\":{},\"detail\":{}}}}}",
            jstr(os),
            jstr(arch),
            jstr(target),
            jstr(exe),
            jstr(&self_str),
            jstr(&root.to_string_lossy()),
            initialized,
            in_root,
            initialized,
            jstr(guard.os),
            guard.functional,
            jstr(guard.detail)
        );
        return Ok(if initialized { 0 } else { 4 });
    }

    println!("平台        {os}/{arch}");
    println!("需要产物    abook-{target}");
    println!("已装路径    {self_str}");
    println!("库根        {}", root.display());
    println!("库状态      {}", if initialized { "已初始化" } else { "未初始化（没有 Global.md/Index.md）" });
    println!(
        "截断防护    {}",
        if guard.functional {
            format!("已启用（{}）", guard.detail)
        } else {
            format!("未启用：{}", guard.detail)
        }
    );
    if in_root && initialized {
        println!("结论        就绪（程序与库在同一目录，路径不依赖环境变量）");
        println!("调用        {}", root.join(exe).display());
        Ok(0)
    } else if in_root {
        println!("结论        程序已在库根，但库还没建起来");
        println!("下一步      abook init");
        Ok(4)
    } else {
        println!("结论        程序不在库根，把它放进 {}", root.display());
        println!("下一步      abook install（装到库根，不碰 PATH 目录）");
        Ok(4)
    }
}

/// Classify where a copy of the tool lives, for reporting only.
///
/// A build directory or an ephemeral workspace satisfies "is this a durable
/// install" never, so the distinction is still worth printing. It no longer
/// decides readiness: readiness is "am I in the library folder", which does not
/// depend on any shell's `PATH`.
pub fn install_location_kind(p: &str) -> &'static str {
    let transient = ["/target/release", "/target/debug", "/.dsh/workspaces/", "/.cargo/"];
    if transient.iter().any(|m| p.contains(m)) {
        return "transient";
    }
    if p.contains("/usr/bin/") || p.contains("/bin/") || p.contains("/.local/bin/") {
        return "stable";
    }
    // The library folder is wherever the user keeps it, so a copy beside
    // `Global.md` is durable without matching any fixed directory name.
    if let Some(dir) = std::path::Path::new(p).parent() {
        if dir.join("Global.md").is_file()
            || dir.join("Index.md").is_file()
            || dir.join("canonical").is_dir()
        {
            return "stable";
        }
    }
    "other"
}

/// Verify that downloaded bytes really are an executable for this platform.
/// An HTTP 200 is not proof: captive portals, proxies and GitHub's own 404 page
/// all return HTML with a 200/404 status. Checking magic bytes is the only
/// content-level guarantee available without a checksum.
fn looks_like_binary(bytes: &[u8], os: &str) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    if os == "windows" {
        return bytes.starts_with(b"MZ");
    }
    // ELF for linux/android, Mach-O for macOS (64/32-bit, either endianness)
    bytes.starts_with(&[0x7f, b'E', b'L', b'F'])
        || bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
        || bytes.starts_with(&[0xfe, 0xed, 0xfa, 0xcf])
        || bytes.starts_with(&[0xca, 0xfe, 0xba, 0xbe])
}

/// Extract an asset id for `want` from a GitHub release JSON document.
/// The document is flat-ish (asset objects hold only scalars), so locating the
/// enclosing `{...}` for each `"name":"<want>"` is sufficient -- no full JSON
/// parser needed, which keeps the crate dependency-free.
fn asset_id_for(json: &str, want: &str) -> Option<u64> {
    // Do not hard-code the whitespace around the colon: GitHub emits
    // `"name": "..."` today but a minified or pretty-printed document may drop
    // or widen the space. Locate `"name"` then skip whatever separates it from
    // the value, so the match survives formatting differences.
    let mut from = 0usize;
    while let Some(rel) = json[from..].find("\"name\"") {
        let at = from + rel;
        let after = at + 6;
        // skip spaces, then an optional colon, then more spaces
        let rest = &json[after..];
        let trimmed = rest.trim_start();
        let trimmed = trimmed.strip_prefix(':').map(|x| x.trim_start()).unwrap_or(trimmed);
        if !trimmed.starts_with('"') {
            from = after;
            continue;
        }
        let inner = &trimmed[1..];
        let Some(close_q) = inner.find('"') else { from = after; continue };
        if &inner[..close_q] != want {
            from = after;
            continue;
        }
        // walk left to the object start
        let open = json[..at].rfind('{')?;
        // walk right to its matching close
        let mut depth = 0i32;
        let mut close = None;
        for (i, c) in json[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let obj = &json[open..close? + 1];
        // `"id"` needs the same whitespace tolerance as `"name"`.
        if let Some(p) = obj.find("\"id\"") {
            let after_id = &obj[p + 4..];
            let tail = after_id.trim_start();
            let tail = tail.strip_prefix(':').map(|x| x.trim_start()).unwrap_or(tail);
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(v) = digits.parse::<u64>() {
                return Some(v);
            }
        }
        from = after;
    }
    None
}

fn cmd_install(a: &Args) -> R<i32> {
    let arch = std::env::consts::ARCH;
    let os = std::env::consts::OS;
    let target = match target_triple(os, arch) {
        Some(t) => t,
        None => return usage(format!("不支持的平台: {os}/{arch}")),
    };
    let art = artifact_name(target);
    let exe = if os == "windows" { "abook.exe" } else { "abook" };

    // Where to look, in order. An explicit --url wins so the operator can point
    // at a mirror or a local file server; the public release URL works when the
    // repo is public; the API endpoint is the only way to reach a *private*
    // repo's asset, and it needs a token.
    let repo = std::env::var("ABOOK_REPO").unwrap_or_else(|_| "Sharl210/abook".to_string());
    let explicit = a
        .get("url")
        .map(|s| s.to_string())
        .or_else(|| std::env::var("ABOOK_BASE_URL").ok());
    let token = a
        .get("token")
        .map(|s| s.to_string())
        .or_else(|| std::env::var("GITHUB_TOKEN").ok())
        .or_else(|| std::env::var("GH_TOKEN").ok())
        .or_else(|| std::env::var("ABOOK_TOKEN").ok());

    let mut bases: Vec<String> = Vec::new();
    if let Some(b) = &explicit {
        bases.push(b.trim_end_matches('/').to_string());
    }
    bases.push(format!("https://github.com/{repo}/releases/latest/download"));

    if a.has("dry-run") || a.has("json") {
        println!(
            "{{\"os\":{},\"arch\":{},\"target\":{},\"artifact\":{},\"exe\":{},\"bases\":[{}],\"has_token\":{}}}",
            jstr(os),
            jstr(arch),
            jstr(target),
            jstr(&art),
            jstr(exe),
            bases.iter().map(|b| jstr(b)).collect::<Vec<_>>().join(","),
            token.is_some()
        );
        return Ok(0);
    }

    println!("平台 {os}/{arch} → {target}");
    // The binary goes into the library root, not into a `PATH` directory.
    //
    // A `PATH` entry is an environment fact: it differs between a login shell, a
    // service, an `ssh host cmd` and whatever the user last exported. Installing
    // there made "which abook is running" and "where does it think the library
    // is" two separate questions with two independent answers. Keeping the
    // binary beside the data collapses them into one: the folder that holds
    // `Global.md` also holds the executable, so the executable can find the
    // library by looking at itself.
    let root = resolve_root(a);
    let dest = root.join(exe);
    let dir = root.clone();
    ensure_dir(&dir)?;
    let part = dir.join(format!("{exe}.part"));

    let have_curl = std::process::Command::new("curl")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !have_curl {
        return blocked("本机没有 curl，无法下载。请手动下载对应架构产物并放入 PATH。");
    }

    // Fetch into `part`, then inspect the bytes before trusting the result.
    let fetch = |url: &str, headers: &[(&str, &str)]| -> bool {
        let mut c = std::process::Command::new("curl");
        c.args(["-fsSL", "--retry", "3", "--retry-delay", "2", "-o"])
            .arg(&part)
            .arg(url);
        for (k, v) in headers {
            c.arg("-H").arg(format!("{k}: {v}"));
        }
        c.status().map(|s| s.success()).unwrap_or(false)
    };

    // GitHub wants the scheme prefix, not a bare token. Sending the raw value
    // makes every authenticated request 404 -- which looks exactly like "the
    // asset does not exist" and sent me chasing the wrong thing once.
    let bearer = token.as_ref().map(|t| format!("Bearer {}", t.trim()));

    let mut ok = false;
    let mut used = String::new();

    // Attempt 1..n: plain base URLs.
    for base in &bases {
        let url = format!("{base}/{art}");
        println!("尝试 {url}");
        // For the public github.com endpoint a token in the header is fine too,
        // but it does not authorise private assets, hence the API fallback.
        let mut hdrs: Vec<(&str, &str)> = Vec::new();
        if let Some(b) = &bearer {
            hdrs.push(("Authorization", b.as_str()));
        }
        if fetch(&url, &hdrs) {
            if let Ok(b) = std::fs::read(&part) {
                if looks_like_binary(&b, os) {
                    ok = true;
                    used = url;
                    break;
                }
                println!("  返回的不是可执行文件（{} 字节），跳过", b.len());
            }
        } else {
            println!("  不可用");
        }
    }

    // Attempt last: GitHub API asset endpoint -- the only path that works for a
    // private repository, because github.com/releases/download does not honour
    // an Authorization header.
    if !ok {
        if let Some(b) = &bearer {
            let t = b;
            println!("尝试 GitHub API（私有仓库路径）");
            // Ask for the tag named `latest` explicitly. `releases/latest`
            // means "most recently created release", so once a version tag is
            // published the endpoint can silently start returning that one and
            // the caller gets an older build than the one on main.
            let api = format!("https://api.github.com/repos/{repo}/releases/tags/latest");
            let meta = std::process::Command::new("curl")
                .args(["-fsSL", "-H"])
                .arg(format!("Authorization: {t}"))
                .arg("-H")
                .arg("Accept: application/vnd.github+json")
                .arg(&api)
                .output();
            match meta {
                Ok(o) if o.status.success() => {
                    let txt = String::from_utf8_lossy(&o.stdout).to_string();
                    match asset_id_for(&txt, &art) {
                        Some(id) => {
                            let url = format!(
                                "https://api.github.com/repos/{repo}/releases/assets/{id}"
                            );
                            println!("  asset {id}");
                            if fetch(&url, &[("Authorization", t.as_str()), ("Accept", "application/octet-stream")]) {
                                if let Ok(b) = std::fs::read(&part) {
                                    if looks_like_binary(&b, os) {
                                        ok = true;
                                        used = url;
                                    }
                                }
                            }
                        }
                        None => println!("  该 release 里没有 {art}"),
                    }
                }
                _ => println!("  查询 release 失败（令牌无效或无权访问？）"),
            }
        } else {
            println!("未提供令牌，跳过私有仓库路径（--token 或 GITHUB_TOKEN）");
        }
    }

    if !ok {
        let _ = std::fs::remove_file(&part);
        return blocked(format!(
            "所有下载路径都失败。\n  目标产物: {art}\n  试过: {}\n可行做法:\n  1) 若是私有仓库，设置 GITHUB_TOKEN 后重试\n  2) 用 --url 指向你自己的镜像或本地目录\n  3) 手动下载 {art} 放入 {}",
            bases.join("、"),
            dir.display()
        ));
    }

    // Atomic-ish publish: only replace the live binary once bytes verified.
    if dest.exists() {
        let _ = std::fs::remove_file(&dest);
    }
    std::fs::rename(&part, &dest).map_err(|e| EE::Io(format!("无法写入 {}: {e}", dest.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
    }
    println!("已安装 {} （来源 {used}）", dest.display());

    // Self-check with the freshly installed binary rather than assuming success.
    // A release can be stale: an older build sits there with fewer commands and
    // nothing in the download path notices. Running the installed binary's own
    // selftest surfaces that immediately instead of days later.
    match std::process::Command::new(&dest).arg("version").output() {
        Ok(o) if o.status.success() => {
            let v = String::from_utf8_lossy(&o.stdout).trim().to_string();
            println!("版本: {v}");
        }
        _ => {
            println!("警告: 装好的文件跑不起来，可能架构不匹配");
            return Ok(5);
        }
    }
    match std::process::Command::new(&dest).arg("selftest").output() {
        Ok(o) if o.status.success() => {
            let last = String::from_utf8_lossy(&o.stdout)
                .lines()
                .last()
                .unwrap_or("")
                .trim()
                .to_string();
            println!("自检: {last}");
        }
        // A binary that installs but fails its own self-test is a broken
        // release, and saying so only in a warn line lets scripts (and CI) read
        // exit 0 as "installed fine". Report it the way any other failed
        // verification is reported: non-zero exit, with what to do about it.
        Ok(_) => {
            println!("警告: 装好的二进制自检未通过，release 可能有问题");
            return Ok(5);
        }
        Err(_) => {
            println!("警告: 装好的二进制没有 selftest，release 可能是旧版本");
            return Ok(5);
        }
    }

    // No `PATH` advice. The binary lives beside the library, and prints the one
    // absolute path someone needs to call it; telling people to edit their shell
    // profile was how the install used to reach outside its own folder, and it
    // made the tool's behaviour depend on which shell happened to be inherited.
    println!();
    println!("库根: {}", root.display());
    println!("直接用绝对路径调用，或把它加进别名的绝对路径即可：");
    println!("  {}", dest.display());
    Ok(0)
}

fn main() {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    // MCP stdio 必须在截断守卫、CLI 帮助和任何普通输出之前分流；stdout
    // 是协议通道，只允许逐行 JSON-RPC。
    if crate::mcp::is_requested(&argv) || crate::mcp::should_start_default_stdio(&argv) {
        let args = if argv.first().map(|x| x == "mcp").unwrap_or(false) { &argv[1..] } else { &argv[..] };
        // `--root` 是配置期参数，不是子命令：客户端在配置里写成
        // `args: ["mcp", "stdio", "--root", "/path"]`，库根就此固定，
        // 之后每次工具调用都不必再传。这里把 stdio 从参数里摘掉，其余
        // 原样交给 run_stdio 解析（未来加别的启动参数也不必再改这里）。
        let mut rest = args;
        if rest.first().map(|x| x == "stdio").unwrap_or(false) {
            rest = &rest[1..];
        }
        // 三种启动形态都进 stdio：`mcp`（无参）、`mcp stdio`、`mcp --root X`。
        // 其余形态（未知子命令）交回下面的 CLI 路由，保持既有行为。
        let stdio_form = args.is_empty()
            || args.first().map(|x| x == "stdio").unwrap_or(false)
            || args.first().map(|x| x.starts_with("--")).unwrap_or(false);
        if stdio_form {
            std::process::exit(crate::mcp::run_stdio(rest));
        }
    }
    if argv.first().map(|x| x == "cli").unwrap_or(false) {
        argv.remove(0);
    }
    // 第一件事：装上截断防护。必须早于任何 CLI 输出，否则第一行就已经被截走了。
    crate::guard::install();
    if argv.is_empty() && std::io::stdin().is_terminal() {
        std::process::exit(cmd_help(&Args::empty()).map(|c| c).unwrap_or(2));
    }
    let parsed_raw = Args::parse(&argv);
    let mut memory_mode = false;
    let parsed = match parsed_raw {
        Ok(a) if a.has("help") => Ok(a),
        Ok(a) => match memory_route_args(&a) {
            Ok(Some(routed)) => { memory_mode = true; Ok(routed) }
            Ok(None) => match a.validate_for(&spec::canonical(&a.cmd)) {
                Ok(()) => Ok(a),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        },
        Err(error) => Err(error),
    };
    // root is resolved the same way every command resolves it, so the write
    // report can print repo-relative names
    let root = parsed
        .as_ref()
        .ok()
        .map(|a| crate::util::resolve_root(a))
        .unwrap_or_default();
    // Whether the caller asked for JSON decides how the write ledger is
    // reported: printing it after the document would corrupt the very thing
    // the flag promised.
    let want_json = parsed
        .as_ref()
        .ok()
        .map(|a| a.has("json"))
        .unwrap_or(false);
    // True only when this run's prose is being collected into a document. A
    // read command emits its own JSON and must not also receive a wrapper, or
    // it prints two documents and neither parses.
    let mut captured = false;
    // Take the library-wide exclusive lock before any write command runs.
    //
    // This is not about one file being half-written -- `write_atomic` already
    // covers that. It is about read-modify-write spanning *several* files: a write
    // reads Atlas.md, adds one entry, writes it back, then does the same for
    // Index.md and Global.md. Two writers interleaving those steps each returned
    // exit 0, both records landed on disk, and the map and the counts kept only
    // one of them. Nothing noticed until a separate `state` run.
    //
    // Held for the whole process and released by `Drop` on every exit path.
    // `--dry-run` skips it: a preview writes nothing, so making it queue behind a
    // real write would only add waiting.
    let _lib_lock = match parsed.as_ref() {
        Ok(a)
            if !memory_mode
                && !root.as_os_str().is_empty()
                && !a.has("dry-run")
                && crate::util::is_write_command(&a.cmd) =>
        {
            match crate::util::LibLock::acquire(&root, LOCK_WAIT_SECS) {
                Ok(l) => Some(l),
                Err(e) => {
                    crate::out::report_error(
                        &crate::util::Args::empty(),
                        e.tag(),
                        e.msg(),
                        e.code(),
                    );
                    // No lock was taken here, so there is nothing to release.
                    std::process::exit(e.code());
                }
            }
        }
        _ => None,
    };
    // 写命令跑完后维护索引，仍在库级锁内。
    //
    // 挂在这里而不是逐个改 write/promote/set/delete：那些命令各有自己的出口，
    // 漏一个就留下一个"记录写了、索引没跟上"的缺口。统一在一处做，
    // 新加写命令时也不会忘。
    //
    // 为什么必须在锁内：索引与记录是两份需要一致的东西。锁外更新会出现
    // A 写完记录还没写索引、B 按旧索引召回读到中间态的情况。
    //
    // 为什么失败不阻断：记录是资产，索引是派生物。索引坏了标 dirty 下次重建，
    // 不能因此让记账失败。
    let index_root = root.clone();
    if std::env::var("ABOOK_DEBUG_IDX").is_ok() {
        if let Ok(a) = parsed.as_ref() {
            eprintln!("[IDX] cmd={} dry_run={} is_write={}", a.cmd, a.dry_run(), crate::util::is_write_command(&a.cmd));
        }
    }
    // 判断"这次是不是真的写了东西"，决定要不要维护索引。
    //
    // 两个条件都要看，各自对应一个自检抓到的真 bug：
    //
    //   1) 不能直接用 dry_run()。它把"没有 --apply"当成预演，而 `write`
    //      这类命令本来就不需要 --apply——写一条记录是它的本职，不是危险操作。
    //      实测 `abook write` 报 dry_run=true，于是索引永远不生成。
    //
    //   2) 不能只看 --dry-run。`refresh`/`recount`/`normalize`/`repair` 这些
    //      命令默认预演、要 --apply 才真写，漏判就会在预演时生成索引，
    //      破坏"预演不碰磁盘"的承诺。自检的"写类命令写入边界"正是抓这个。
    //
    // 所以：显式 --dry-run 一律不算写；其余命令里，"修复/重算"性质的按 --apply
    // 判定，其余写命令按本职算写。
    const NEEDS_APPLY: &[&str] = &[
        "refresh", "sync", "recount", "normalize", "repair", "fix", "refs", "doctor",
        "leftover", "branch",
    ];
    // Vault/Skill operations keep the outer library lock, but must not rebuild
    // legacy indexes or .numbers in a six-plane root.
    let six_plane_root = root.join(crate::memory_plane::LAYOUT_MARKER).exists();
    let need_index = if memory_mode || six_plane_root { false } else { match parsed.as_ref() {
        Ok(a) => {
            if a.has("dry-run") || a.has("dryrun") || matches!(a.cmd.as_str(), "migrate" | "txn" | "recover") {
                false
            } else if !crate::util::is_write_command(&a.cmd) {
                false
            } else {
                let c = crate::spec::canonical(&a.cmd);
                if NEEDS_APPLY.contains(&c.as_str()) {
                    a.has("apply") || a.has("write") || a.has("yes")
                } else {
                    true
                }
            }
        }
        Err(_) => false,
    }};

    let code = match parsed {
        Ok(ref a) if a.has("json") && needs_capture(&spec::canonical(&a.cmd))
            && !(a.cmd == "vault" && a.pos.first().is_some_and(|s| s == "search")) => {
            crate::util::begin_capture();
            captured = true;
            match dispatch(a) {
                Ok(c) => c,
                Err(e) => {
                    // Exit here rather than falling through: the tail block
                    // would print a second, contradictory document.
                    let lines = crate::util::take_capture();
                    crate::out::report_error_lines(a, e.tag(), e.msg(), e.code(), &lines);
                    // `process::exit` runs no destructors, so the library lock has
                    // to be released by hand; otherwise every JSON-path error that
                    // happened while holding it left the lock behind and locked
                    // every later write out of the library.
                    drop(_lib_lock);
                    std::process::exit(e.code());
                }
            }
        }
        Ok(a) => match if a.has("help") {
            // `abook list --help` must print help even for a command whose
            // parameter set would reject `--help` itself; validating first
            // turned a documented invocation into a usage error.
            dispatch(&a)
        } else {
            a.validate_for(&spec::canonical(&a.cmd)).and_then(|_| dispatch(&a))
        } {
            Ok(c) => c,
            Err(e) => {
                crate::out::report_error(&a, e.tag(), e.msg(), e.code());
                e.code()
            }
        },
        Err(e) => {
            // Parsing failed, so there are no `Args` to inspect for `--json`.
            // Scan the raw argv instead: a caller that asked for JSON must get
            // JSON even when the request was malformed, otherwise the very
            // errors it most needs to handle arrive as prose.
            let raw_json = argv.iter().take_while(|x| x.as_str() != "--").any(|x| x == "--json");
            if raw_json {
                let mut output = Args::empty();
                output.kv.insert("json".into(), vec!["true".into()]);
                crate::out::report_error(&output, e.tag(), e.msg(), e.code());
            } else {
                eprintln!("{}: {}", e.tag(), e.msg());
            }
            e.code()
        }
    };
    // `selftest` prints its own summary as the last line, and the harness that
    // reads it takes `tail -1`. A write performed by a self-test case therefore
    // must not leave a report queued: it lands *after* the summary and replaces
    // it, so the count silently became "写入 1 个文件" instead of "自检 112 通过".
    // Drain the report unconditionally for `selftest` and print nothing.
    // 索引维护：只在写命令且成功时做。失败/预览都不碰。
    if need_index && code == 0 && !index_root.as_os_str().is_empty() {
        let libs = [crate::rec::Lib::Canonical, crate::rec::Lib::Candidate];
        // 快路径：写命令已证明改的全是非索引字段，整块跳过。
        //
        // 一次 `save` 要重写 16 个 docs 分片 + 63 个 postings 桶 + meta，约 1.8MB；
        // `set TASK` 这种动作一个索引字节都不该动。实测单次写 400ms 几乎全在这里。
        if !crate::idx::content_changed() {
            if std::env::var("ABOOK_DEBUG_IDX").is_ok() {
                eprintln!("[IDX] 仅元数据变更，跳过索引维护");
            }
        } else {
        // 慢路径：内容确实变了，老实重建。
        //
        // 曾经的写法是先 `Index::load` 旧索引、build 完比 sig 相同就只刷 meta。
        // 它省掉的是"把某字段设成它原本的值"这种罕见情况，代价却是**每次内容
        // 变更都要额外解析 1.8MB postings**：实测 600ms → 5077ms。
        // 为罕见收益付每次的固定成本，是笔亏账，整块去掉。
        let _t0 = std::time::Instant::now();
        let idx = crate::idx::Index::build(&index_root, &libs);
        let _tb = _t0.elapsed().as_millis();
        let _t1 = std::time::Instant::now();
        if let Err(e) = idx.save(&index_root) {
            // 索引写失败不影响本次写入的结论：标脏，下次重建。
            // 但**要让人看得见**——静默吞掉会让索引没生成变成无解的谜。
            if std::env::var("ABOOK_DEBUG_IDX").is_ok() {
                eprintln!("[IDX] save 失败: {e:?}");
            }
            crate::idx::Index::mark_dirty(&index_root);
        }
        if std::env::var("ABOOK_DEBUG_IDX").is_ok() {
            eprintln!("[IDX] build={_tb}ms save={}ms docs={}", _t1.elapsed().as_millis(), idx.docs.len());
        }
        }
    }

    // 写命令跑完后维护短号分配表，仍在库级锁内。
    //
    // 必须与索引同一处、同一把锁：发号是"读表→取 next→写表"的读改写序列，
    // 锁外做就会两条并发记录拿到同一个号——而那正是短号唯一的硬约束。
    //
    // 失败不阻断：短号是派生物，记录本身已经写好了，缺号下次补齐。
    let num_root = root.clone();
    if std::env::var("ABOOK_DEBUG_NUM").is_ok() {
        eprintln!("[NUM] need_index={need_index} code={code}");
    }
    if need_index {
        let mut nums = crate::num::Numbers::load_or_build(&num_root);
        let mut changed = false;
        for lib in [crate::rec::Lib::Canonical, crate::rec::Lib::Candidate] {
            let dir = num_root.join(lib.dir());
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if !name.ends_with(".md") {
                        continue;
                    }
                    let id = name.trim_end_matches(".md").to_string();
                    if nums.num_of(&id).is_none() {
                        nums.assign(&id, lib);
                        changed = true;
                    }
                }
            }
        }
        if std::env::var("ABOOK_DEBUG_NUM").is_ok() {
            eprintln!("[NUM] changed={changed} total={}", nums.len());
        }
        if changed || nums.fresh {
            if let Err(e) = nums.save(&num_root) {
                if std::env::var("ABOOK_DEBUG_NUM").is_ok() {
                    eprintln!("[NUM] save 失败: {e:?}");
                }
            }
        }
    }

    let is_selftest = std::env::args().nth(1).as_deref() == Some("selftest");
    // The document is emitted for a non-zero exit too. `check`, `repair`,
    // `leftover` and `preflight` all exit 5 to mean "ran fine, found real
    // problems"; gating on `code == 0` dropped their whole report and returned
    // an empty stream with no explanation of why.
    if !root.as_os_str().is_empty() && !is_selftest {
        if captured {
            let names = crate::util::take_write_report(&root);
            let lines = crate::util::take_capture();
            crate::out::report_ok(&root, &names, &lines, code);
        } else if !want_json && code == 0 {
            crate::util::flush_write_report(&root);
        }
    }
    // Same reason as above: release before exiting, or the file outlives us.
    drop(_lib_lock);
    std::process::exit(code);
}


/// Levenshtein distance, used only to suggest a corrected parameter name.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

fn memory_route_args(a: &Args) -> R<Option<Args>> {
    if a.cmd == "export" && a.has("zip") { return Ok(None); }
    let supported = ["paths", "index", "list", "show", "get", "cat", "search", "recall", "export", "state", "stats", "write", "add", "update", "edit", "delete", "rm", "restore", "set", "append", "patch"];
    if !supported.contains(&a.cmd.as_str()) { return Ok(None); }
    let root = crate::util::resolve_root(a);
    if !crate::memory_plane::detect_layout(&root)? { return Ok(None); }
    if let Some(options) = spec::memory_edit_options(&a.cmd) {
        a.validate_options(&a.cmd, &options.split(',').map(str::to_owned).collect::<Vec<_>>())?;
    }
    if a.get("lib").is_some() || a.has("approve") { return usage("六平面布局不接受旧 candidate/canonical 的 --lib/--approve；请使用显式 memory 平面"); }
    let sub = match a.cmd.as_str() {
        "paths" => "paths",
        "index" => "index",
        "list" => "list",
        "show" | "get" | "cat" => "read",
        "search" => "search",
        "recall" => "recall",
        "state" | "stats" => "context",
        "write" | "add" => "write",
        "update" | "edit" => "update",
        "set" => "set",
        "append" => "append",
        "patch" => "patch",
        "delete" | "rm" => "delete",
        "restore" => "restore",
        "export" => "export",
        _ => unreachable!(),
    };
    match a.cmd.as_str() {
        "get" => {
            if a.get("id").is_some() && !a.pos.is_empty() { return usage("marker 根 get 不能同时使用 --id 与位置参数"); }
            if a.get("field").is_some() && a.pos.len() > 1 { return usage("marker 根 get 不能同时使用第二位置字段与 --field"); }
        }
        "search" | "recall" if a.get("query").is_some() && !a.pos.is_empty() => return usage("marker 根 search/recall 不能同时使用 --query 与位置查询词"),
        "update" | "edit" | "delete" | "rm" | "restore" if a.get("id").is_some() && !a.pos.is_empty() => return usage("marker 根命令不能同时使用 --id 与位置记录 ID"),
        _ => {}
    }
    let allowed_positional_count = match a.cmd.as_str() {
        "get" if a.get("id").is_none() => 2,
        "get" => 0,
        "set" => 3,
        "append" | "patch" => 1,
        "show" | "cat" | "update" | "edit" | "delete" | "rm" | "restore" if a.get("id").is_none() => 1,
        "show" | "cat" | "update" | "edit" | "delete" | "rm" | "restore" => 0,
        "search" | "recall" if a.get("query").is_none() => usize::MAX,
        _ => 0,
    };
    if a.pos.len() > allowed_positional_count { return usage(format!("marker 根 `{}` 收到多余位置参数；请按 `abook describe {}` 查看格式", a.cmd, a.cmd)); }
    let mut routed = Args { cmd: "memory".to_string(), pos: vec![sub.to_string()], kv: a.kv.clone() };
    if matches!(sub, "set" | "append" | "patch") {
        routed.pos.extend(a.pos.iter().cloned());
        return Ok(Some(routed));
    }
    if matches!(sub, "read" | "update" | "delete" | "restore") && routed.get("id").is_none() {
        if let Some(id) = a.pos.first() { routed.kv.insert("id".into(), vec![id.clone()]); }
    }
    if sub == "read" && routed.get("field").is_none() {
        if let Some(field) = a.pos.get(1) { routed.kv.insert("field".into(), vec![field.clone()]); }
    }
    if matches!(sub, "search" | "recall") && routed.get("query").is_none() && !a.pos.is_empty() {
        routed.kv.insert("query".into(), vec![a.pos.join(" ")]);
    }
    if sub == "recall" && routed.has("body") {
        // recall 的 body 是旧入口的正文展示开关，不是 memory 写入字段。
        routed.kv.insert("body".into(), vec!["true".into()]);
    }
    routed.validate_for("memory")?;
    Ok(Some(routed))
}

fn dispatch(a: &Args) -> R<i32> {
    // `--help` as a flag keeps per-command help working without a second table.
    if a.has("help") {
        print!("{}", help_text());
        return Ok(0);
    }
    if let Some(routed) = memory_route_args(a)? {
        return crate::cmd_memory::cmd_memory(&routed);
    }
    // Reject unknown parameters up front. Ignoring them was actively harmful:
    // a mistyped `--limt 5` returned the entire library and still looked fine.
    let mut unknown: Vec<String> = a
        .kv
        .keys()
        .filter(|k| !Args::known(k))
        .cloned()
        .collect();
    if !unknown.is_empty() {
        unknown.sort();
        let near = |bad: &str| -> Option<String> {
            let mut best: Option<(usize, &str)> = None;
            for k in Args::all_known() {
                let d = edit_distance(bad, k);
                if best.map(|(bd, _)| d < bd).unwrap_or(true) {
                    best = Some((d, k));
                }
            }
            best.filter(|(d, _)| *d <= 2).map(|(_, k)| k.to_string())
        };
        let mut msg = format!("无法识别的参数: {}", unknown.join("、"));
        for u in &unknown {
            if let Some(n) = near(u) {
                msg.push_str(&format!("\n  --{u} 是否想写 --{n}？"));
            }
        }
        msg.push_str("\n运行 `abook help` 查看全部命令与参数。");
        return usage(msg);
    }
    match routes().iter().find(|(n, _)| *n == a.cmd) {
        Some((_, f)) => f(a),
        None => usage(format!("未知命令: {}（运行 abook help）", a.cmd)),
    }
}

/// A command handler: takes the parsed arguments, returns an exit code.
///
/// Commands whose body is short used to be written inline inside `match`, which
/// meant the dispatch list and the advertised name list were two hand-kept
/// copies that could disagree (`leftover` sat in both while its arm was gone).
/// Every handler is a plain function now so `routes()` is the only place a name
/// exists.
type Handler = fn(&Args) -> R<i32>;

/// The single source of truth for "which names does this binary answer to".
///
/// Aliases are separate rows on purpose: an alias is a name a user can type, so
/// it has to appear in `commands`, in the help check and in the spec check.
/// Commands that report in prose and therefore capture it under `--json`.
///
/// The read commands are deliberately absent: they emit a purpose-built
/// document and must not be wrapped, or their shape changes under callers that
/// were already working. Everything else that accepts `--json` has no document
/// of its own, so its sentences become one.
pub fn needs_capture(c: &str) -> bool {
    // These already write a document of their own under `--json`. Wrapping them
    // produced two objects on stdout, which is not parseable as either.
    if matches!(c, "install" | "self-install" | "detect" | "where" | "commands" | "describe" | "selftest") {
        return false;
    }
    matches!(
        c,
        "help"
            | "write" | "add" | "update" | "edit" | "delete" | "rm" | "restore"
            | "promote" | "demote" | "set" | "unset" | "append" | "prepend"
            | "patch" | "rename" | "move" | "mv" | "copy" | "cp" | "merge" | "split"
            | "repair" | "fix" | "normalize" | "recount" | "vault" | "init"
            | "commit" | "refresh" | "sync" | "leftover"
    )
}

fn routes() -> &'static [(&'static str, Handler)] {
    &[
        // -- meta
        ("help", cmd_help),
        ("--help", cmd_help),
        ("-h", cmd_help),
        ("commands", cmd_commands),
        ("version", cmd_version),
        // -- skill
        ("skill", cmd_skill::cmd_skill),
        ("spec", cmd_spec::cmd_spec),
        ("--version", cmd_version),
        ("-V", cmd_version),
        ("describe", cmd_branch::cmd_describe),
        // -- read
        ("memory", cmd_memory::cmd_memory),
        ("theme-search", cmd_memory::cmd_theme_search),
        ("theme-members", cmd_memory::cmd_theme_members),
        ("state", cmd_read::cmd_state),
        ("stats", cmd_read::cmd_stats),
        ("recall", cmd_read::cmd_recall),
        ("index-search", cmd_read::cmd_search),
        ("show", cmd_read::cmd_show),
        ("cat", cmd_read::cmd_show),
        ("atlas", cmd_read::cmd_atlas),
        ("map", cmd_read::cmd_atlas),
        ("index", cmd_read::cmd_index),
        ("identity", cmd_read::cmd_identity),
        ("recent", cmd_read::cmd_recent),
        ("paths", cmd_read::cmd_paths),
        ("lint", cmd_read::cmd_lint),
        ("doctor", cmd_read::cmd_doctor),
        ("reconcile", cmd_read::cmd_reconcile),
        ("staging", cmd_view::cmd_staging),
        ("review", cmd_view::cmd_review),
        // -- search & views
        ("search", cmd_view::cmd_search),
        ("find", cmd_view::cmd_search),
        ("grep", cmd_view::cmd_grep),
        ("list", cmd_view::cmd_list),
        ("ls", cmd_view::cmd_list),
        ("history", cmd_view::cmd_history),
        ("log", cmd_view::cmd_history),
        ("get", cmd_view::cmd_get),
        ("diff", cmd_view::cmd_diff),
        ("tree", cmd_view::cmd_tree),
        ("path", cmd_path::cmd_path),
        ("attach", attach::cmd_attach),
        ("budget", cmd_view::cmd_budget),
        ("export", transfer::cmd_export),
        ("import", transfer::cmd_import),
        // -- write
        ("write", cmd_write::cmd_write),
        ("add", cmd_write::cmd_write),
        ("promote", cmd_write::cmd_promote),
        ("update", cmd_write::cmd_update),
        ("edit", cmd_write::cmd_update),
        ("delete", cmd_write::cmd_delete),
        ("rm", cmd_write::cmd_delete),
        ("restore", cmd_write::cmd_restore),
        // -- edit records in place
        ("set", cmd_edit::cmd_set),
        ("unset", cmd_edit::cmd_unset),
        ("append", cmd_edit::cmd_append),
        ("prepend", cmd_edit::cmd_prepend),
        ("patch", cmd_edit::cmd_patch),
        ("rename", cmd_edit::cmd_rename),
        ("move", cmd_edit::cmd_move),
        ("mv", cmd_edit::cmd_move),
        ("copy", cmd_edit::cmd_copy),
        ("cp", cmd_edit::cmd_copy),
        ("demote", cmd_edit::cmd_demote),
        ("merge", cmd_edit::cmd_merge),
        ("split", cmd_edit::cmd_split),
        // -- audit
        ("audit", cmd_audit::cmd_audit),
        ("check", cmd_audit::cmd_check),
        ("refs", cmd_audit::cmd_refs),
        ("related", related::cmd_related),
        ("num", num::cmd_num),
        ("repair", cmd_audit::cmd_repair),
        ("fix", cmd_audit::cmd_repair),
        // -- admin
        ("init", cmd_init),
        ("refresh", cmd_refresh),
        ("sync", cmd_refresh),
        ("normalize", cmd_normalize),
        ("commit", cmd_commit),
        ("branch", cmd_branch::cmd_branch),
        ("recount", cmd_branch::cmd_recount),
        ("leftover", cmd_branch::cmd_leftover),
        ("vault", cmd_vault::run),
        ("migrate", cmd_migrate),
        ("txn", cmd_txn),
        ("recover", cmd_recover),

        // -- environment
        ("selftest", selftest::cmd_selftest),
        ("detect", cmd_detect),
        ("where", cmd_detect),
        ("install", cmd_install),
        ("self-install", cmd_install),
        ("upgrade", selfupdate::cmd_upgrade),
        ("self-update", selfupdate::cmd_upgrade),
    ]
}

/// Every name this binary answers to, sorted and de-duplicated.
///
/// Derived from `routes()` rather than written out again, so a name can never
/// be advertised here while its dispatch arm is missing.
pub fn known_commands() -> &'static [&'static str] {
    static NAMES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
    NAMES.get_or_init(|| {
        let mut v: Vec<&'static str> = routes().iter().map(|(n, _)| *n).collect();
        v.sort_unstable();
        v.dedup();
        v
    })
}

fn cmd_help(_a: &Args) -> R<i32> {
    // Routed through the output layer so `--json` returns one document instead
    // of a screen of prose. A `print!` here bypassed it entirely and the flag
    // was accepted, then ignored -- the exact shape this work exists to remove.
    for line in help_text().lines() {
        crate::say_line!("{line}");
    }
    Ok(0)
}

/// Machine-readable: the authoritative list of names this binary dispatches.
/// Tools and CI read this instead of scraping help text, where a `--fix` flag
/// looks exactly like a `fix` command.
fn cmd_commands(a: &Args) -> R<i32> {
    // `-h` / `--version` are dispatchable names but not commands, and the
    // documented contract for this output is "每条命令一行". Filtering here
    // keeps that output byte-stable for the docs checker while `routes()`
    // still knows about every name a user can type.
    let rows: Vec<String> = known_commands()
        .iter()
        .filter(|n| !n.starts_with('-'))
        .map(|n| n.to_string())
        .collect();
    // Machine-readable form. `commands` is the inventory every script starts
    // from: without this branch a caller parsing `--json` got the usage error
    // text and an empty stream, and the docs checker read four real commands as
    // nonexistent because it asked for JSON.
    if a.has("json") {
        let items: Vec<String> = rows
            .iter()
            .map(|n| format!("{{\"command\":{}}}", jstr(n)))
            .collect();
        let total = items.len();
        let (shown, pg) = crate::paging::page_json(a, items);
        let body = shown.join(",");
        println!(
            "{{\"count\":{},\"total\":{total},{pg},\"commands\":[{body}]}}",
            shown.len()
        );
        return Ok(0);
    }
    let (shown, footer) = crate::paging::page_rows(a, rows);
    for r in &shown {
        println!("{r}");
    }
    if !footer.is_empty() {
        println!("{footer}");
    }
    Ok(0)
}

/// Fingerprint of the sources this binary was compiled from, injected by
/// `build.rs`. Reported by `version` so a stale binary can be detected by
/// content instead of by mtime; see `tools/preflight.sh` step 3.
pub(crate) const SRC_FP: &str = env!("ABOOK_SRC_FP");

fn cmd_version(a: &Args) -> R<i32> {
    if a.has("json") {
        println!(
            "{{\"name\":\"abook\",\"version\":{},\"os\":{},\"arch\":{},\"src_fp\":{}}}",
            jstr(VERSION),
            jstr(std::env::consts::OS),
            jstr(std::env::consts::ARCH),
            jstr(SRC_FP)
        );
    } else {
        println!(
            "abook {VERSION} ({}/{}) src={SRC_FP}",
            std::env::consts::OS,
            std::env::consts::ARCH
        );
    }
    Ok(0)
}

fn cmd_init(a: &Args) -> R<i32> {
    let root = resolve_root(a);
    let made = cmd_admin::init_book(&root)?;
    if made.is_empty() {
        crate::say_line!("已存在，无需初始化: {}", root.display());
    } else {
        crate::say_line!("初始化 {}: {}", root.display(), made.join(", "));
    }
    Ok(0)
}

fn cmd_refresh(a: &Args) -> R<i32> {
    let root = resolve_root(a);
    let libs = libs_from(a);
    let mut parts: Vec<String> = Vec::new();
    for lib in libs {
        let n = cmd_admin::refresh_atlas(&root, lib, a.dry_run())?;
        if a.has("json") {
            let gone = n
                .dropped
                .iter()
                .map(|(b, p)| format!("{{\"branch\":{},\"path\":{}}}", jstr(b), jstr(p)))
                .collect::<Vec<_>>()
                .join(",");
            parts.push(format!(
                "{{\"atlas\":{},\"paths\":{},\"dropped\":[{}],\"dry_run\":{}}}",
                jstr(lib.atlas()),
                n.mapped,
                gone,
                a.dry_run()
            ));
        } else {
            // 报"现在地图里一共几条"，不是"这次新增几条"。
            //
            // `mapped` 是本次新映射的条数，地图已经完整时它恒为 0，于是
            // `refresh --apply` 在健康的库上永远打印 `0 条路径`——看起来像什么都
            // 没做，实际可能是刚把几十条路径补齐。总条数才是判据：它是"刷新后
            // 地图覆盖了多少"，和 `state` 里那个数字对得上。
            let total = crate::atlas::Atlas::load(&root.join(lib.atlas()))
                .map(|at| at.total_count())
                .unwrap_or(0);
            crate::say_line!(
                "{}: 本次新增 {} 条，地图现有 {} 条路径",
                lib.atlas(),
                n.mapped,
                total
            );
            report_dropped(&n.dropped);
        }
    }
    if a.has("json") {
        crate::say_line!("{{\"libs\":[{}]}}", parts.join(","));
    }
    Ok(0)
}

/// Say what a rebuild removed, item by item.
///
/// Dropping a `PATH=` entry is a claim that a record no longer exists. Doing it
/// silently is how a whole branch can go from 15 records to 0 with the only
/// visible signal being a smaller number in a summary line. Silent removal also
/// erases the evidence needed to notice the cause -- here, a rename that left
/// the map pointing at old filenames.
fn report_dropped(dropped: &[(String, String)]) {
    if dropped.is_empty() {
        return;
    }
    // A handful of dangling entries is ordinary: someone deleted a record by
    // hand. A flood is not -- it means the map and the directory disagree about
    // *every* name, which is a rename or a wrong root, not a deletion. Say so
    // differently, because the fix is different.
    let flood = dropped.len() >= 10;
    if flood {
        crate::say_line!(
            "  ⚠ {} 条路径在磁盘上找不到对应文件。这个数量不像是手工删除，\
更像是地图与目录整体脱节（改名后未同步，或 --root 指错了库）。",
            dropped.len()
        );
        crate::say_line!("    这些条目已从地图移除；如果确属改名，用 `abook normalize` 会把地图一起改。");
    } else {
        crate::say_line!("  移除 {} 条指向不存在文件的路径:", dropped.len());
    }
    let show = if flood { 5 } else { dropped.len() };
    for (branch, path) in dropped.iter().take(show) {
        crate::say_line!("    {branch}: {path}");
    }
    if dropped.len() > show {
        crate::say_line!("    …还有 {} 条", dropped.len() - show);
    }
}

fn cmd_normalize(a: &Args) -> R<i32> {
    let root = resolve_root(a);
    let libs = libs_from(a);
    let mut total = 0;
    for lib in libs {
        let ch = cmd_admin::normalize_names(&root, lib, a.dry_run())?;
        for (o, n) in &ch {
            crate::say_line!("{o} -> {n}");
        }
        total += ch.len();
    }
    crate::say_line!("{} 条{}", total, if a.dry_run() { "（预演，加 --apply 才写盘）" } else { "已改名" });
    Ok(0)
}

fn cmd_migrate(a: &Args) -> R<i32> {
    let root = resolve_root(a);
    if a.has("leftover") || a.has("leftovers") {
        let items = migration::migration_write::leftover(&root)?;
        let removable = items.iter().filter(|i| i.removable).count();
        let pending = items.len() - removable;
        if a.has("json") {
            let rendered: Vec<String> = items
                .iter()
                .map(|i| {
                    let mut map = crate::mcp_json::Value::object();
                    map.insert("path".into(), crate::mcp_json::Value::s(i.path.clone()));
                    map.insert("kind".into(), crate::mcp_json::Value::s(i.kind.clone()));
                    map.insert("reason".into(), crate::mcp_json::Value::s(i.reason.clone()));
                    map.insert("removable".into(), crate::mcp_json::Value::b(i.removable));
                    crate::mcp_json::stringify(&crate::mcp_json::Value::Object(map))
                })
                .collect();
            crate::say_line!("[{}]", rendered.join(","));
        } else {
            crate::say_line!("迁移残留：可安全删除 {} 项，需人工确认 {} 项", removable, pending);
            for item in &items {
                let tag = if item.removable { "可删" } else { "待确认" };
                crate::say_line!("  [{}] {} — {}", tag, item.path, item.reason);
            }
        }
        return Ok(0);
    }
    if a.has("recover") {
        let receipt = migration::migration_write::recover_activation(&root)?;
        if a.has("json") {
            crate::say_line!("{{\"id\":{},\"phase\":{},\"live_root\":{},\"backup_root\":{}}}", jstr(&receipt.id), jstr(&receipt.phase), jstr(&receipt.live_root.display().to_string()), jstr(&receipt.backup_root.display().to_string()));
        } else {
            crate::say_line!("迁移恢复: {} phase={} live={} backup={}", receipt.id, receipt.phase, receipt.live_root.display(), receipt.backup_root.display());
        }
        return Ok(0);
    }
    if a.has("rollback") {
        let backup = a.get("backup-root").ok_or_else(|| EE::Usage("migrate --rollback 需要 --backup-root PATH".into()))?;
        let abandoned = migration::migration_write::rollback_activation(&root, std::path::Path::new(backup))?;
        if a.has("json") {
            crate::say_line!("{{\"live_root\":{},\"backup_root\":{},\"abandoned_root\":{}}}", jstr(&root.display().to_string()), jstr(backup), jstr(&abandoned.display().to_string()));
        } else {
            crate::say_line!("迁移已回滚: live={} backup={} 原新库保留在 {}", root.display(), backup, abandoned.display());
        }
        return Ok(0);
    }
    if a.has("verify") {
        let verify_root = a.get("staging-root").map(std::path::PathBuf::from).unwrap_or_else(|| root.clone());
        let source_root = a.get("source-root").map(std::path::PathBuf::from);
        let (records, planes, aliases, relations, attachments, archives) = migration::migration_write::verify_tree(&verify_root, source_root.as_deref())?;
        let plane_json = planes.iter().map(|(k, v)| format!("{}:{}", jstr(k), v)).collect::<Vec<_>>().join(",");
        if a.has("json") {
            crate::say_line!("{{\"root\":{},\"strict\":{},\"records\":{},\"planes\":{{{}}},\"aliases\":{},\"relations\":{},\"attachments\":{},\"archives\":{},\"status\":\"PASS\"}}", jstr(&verify_root.display().to_string()), source_root.is_some(), records, plane_json, aliases, relations, attachments, archives);
        } else {
            crate::say_line!("迁移核验通过: root={} strict={} records={} aliases={} relations={} attachments={} archives={}", verify_root.display(), source_root.is_some(), records, aliases, relations, attachments, archives);
        }
        return Ok(0);
    }
    let manifest = migration::scan(&root)?;
    if let Some(staging) = a.get("staging-root") {
        let staged = migration::migration_write::build_staged(&manifest, std::path::Path::new(staging))?;
        if a.has("activate") {
            let receipt = migration::migration_write::activate_staged(&staged)?;
            if a.has("json") {
                crate::say_line!("{{\"id\":{},\"phase\":{},\"live_root\":{},\"staging_root\":{},\"backup_root\":{},\"records\":{},\"aliases\":{}}}", jstr(&receipt.id), jstr(&receipt.phase), jstr(&receipt.live_root.display().to_string()), jstr(&receipt.staging_root.display().to_string()), jstr(&receipt.backup_root.display().to_string()), staged.records.len(), staged.aliases.len());
            } else {
                crate::say_line!("迁移已激活: {}", receipt.id);
                crate::say_line!("live: {}", receipt.live_root.display());
                crate::say_line!("backup: {}", receipt.backup_root.display());
                crate::say_line!("records: {} aliases: {}", staged.records.len(), staged.aliases.len());
            }
        } else if a.has("json") {
            crate::say_line!("{{\"staging_root\":{},\"records\":{},\"aliases\":{},\"archives\":{}}}", jstr(&staged.staging_root.display().to_string()), staged.records.len(), staged.aliases.len(), staged.archives.values().map(Vec::len).sum::<usize>());
        } else {
            crate::say_line!("staged root: {}", staged.staging_root.display());
            crate::say_line!("records: {} aliases: {} archive entries: {}", staged.records.len(), staged.aliases.len(), staged.archives.values().map(Vec::len).sum::<usize>());
        }
        return Ok(0);
    }
    if a.has("activate") { return usage("migrate --activate 需要显式 --staging-root PATH"); }
    if a.has("stage") { return usage("migrate --stage 需要显式 --staging-root PATH"); }
    if a.has("json") {
        let report = manifest.render_report();
        crate::say_line!("{{\"report\":{},\"entries\":{}}}", jstr(&report), manifest.entries.len());
    } else if a.get("format") == Some("entries") {
        for line in manifest.render_entries().lines() { crate::say_line!("{}", line); }
    } else {
        for line in manifest.render_report().lines() { crate::say_line!("{}", line); }
    }
    Ok(0)
}

fn cmd_recover(a: &Args) -> R<i32> {
    let root = resolve_root(a);
    let apply = a.has("apply");
    let reports = txn::recover(&root, apply)?;
    if a.has("json") {
        let mut rows = Vec::new();
        for r in &reports {
            rows.push(format!("{{\"transaction\":{},\"phase\":{},\"applied\":{},\"pending\":{},\"conflicts\":{},\"action\":{}}}", jstr(&r.transaction), jstr(r.phase.as_str()), r.applied.len(), r.pending.len(), r.conflicts.len(), jstr(&format!("{:?}", r.action))));
        }
        crate::say_line!("[{}]", rows.join(","));
    } else if reports.is_empty() {
        crate::say_line!("没有发现需要恢复的事务");
    } else {
        for r in reports { crate::say_line!("{} {} applied={} pending={} conflicts={}", r.transaction, r.phase.as_str(), r.applied.len(), r.pending.len(), r.conflicts.len()); }
    }
    Ok(0)
}

fn cmd_txn(a: &Args) -> R<i32> {
    let root = resolve_root(a);
    let sub = a.pos.get(0).map(String::as_str).unwrap_or("status");
    match sub {
        "preview" => {
            let mut tx = txn::Transaction::prepare(&root)?;
            let path = match a.get("path") { Some(v) => v, None => return usage("txn preview 需要 --path") };
            let body = if let Some(file) = a.get("body-file") { read_str(&expand_tilde(file))? } else { return usage("txn preview 需要 --body-file（支持多行正文）"); };
            // 与 MCP 批量工具同一道闸：写进 `planes/<平面>/records/` 的内容必须
            // 能被解析回记录，否则一条坏文件会让 list/context/search/export 全挂。
            // 这道校验放在 CLI 层，是因为 `abook_txn_preview` 在 MCP 侧走的就是
            // 通用路由——只堵 MCP 批量入口会留下同一个洞的另一个出口。
            crate::memory_plane::validate_record_path_and_body(&root, path, &body)?;
            tx.stage_file(txn::Selector::new(path), &body)?;
            let token = tx.token().to_string();
            crate::say_line!("{}", if a.has("json") { format!("{{\"token\":{},\"revision\":{}}}", jstr(&token), tx.revision) } else { token });
        }
        "apply" => {
            let token = match a.get("preview-token") { Some(v) => v, None => return usage("txn apply 需要 --preview-token") };
            let rev = txn::read_library_revision(&root)?;
            if let Some(expect) = a.num("expect-revision") { if expect != rev { return Err(EE::Integrity(format!("expected revision={}，当前={}", expect, rev))); } }
            let next = txn::apply_token(&root, token)?;
            crate::say_line!("{}", if a.has("json") { format!("{{\"revision\":{next}}}") } else { format!("revision={next}") });
        }
        "rollback" => {
            let token = match a.get("preview-token") { Some(v) => v, None => return usage("txn rollback 需要 --preview-token") };
            let report = txn::rollback(&root, token)?;
            crate::say_line!("{}", if a.has("json") { format!("{{\"transaction\":{},\"restored\":{},\"already_before\":{}}}", jstr(&report.transaction), report.restored.len(), report.already_before.len()) } else { format!("{} restored={} already_before={}", report.transaction, report.restored.len(), report.already_before.len()) });
        }
        "status" => {
            let reports = txn::recover_dry_run(&root)?;
            crate::say_line!("{}", if reports.is_empty() { "clean".to_string() } else { format!("{} transaction(s) require review", reports.len()) });
        }
        other => return usage(format!("未知 txn 子命令：{other}")),
    }
    Ok(0)
}

fn cmd_commit(a: &Args) -> R<i32> {
    let root = resolve_root(a);
    let slug = a.get("slug").unwrap_or("maintenance").to_string();
    let body = if let Some(f) = a.get("body-file") {
        read_str(&expand_tilde(f))?
    } else {
        a.get("body").unwrap_or("").to_string()
    };
    if body.trim().is_empty() {
        return usage("commit 需要 --body 或 --body-file");
    }
    if a.has("dry-run") {
        crate::say_line!("[dry-run] 将写入变更记录: {slug}");
        return Ok(0);
    }
    let op = a.get("operation").unwrap_or("PATCH").to_uppercase();
    let library = a.get("library").unwrap_or("NONE").to_uppercase();
    let summary = a.get("summary").unwrap_or(&slug);
    let target = a.get("target").unwrap_or("-");
    let p = cmd_admin::write_commit(
        &root,
        &cmd_admin::CommitInfo {
            slug: &slug,
            operation: &op,
            library: &library,
            summary: &summary,
            target: &target,
            scope: a.get("scope").unwrap_or("按 --target 指定范围"),
            body: &body,
        },
    )?;
    if a.has("json") {
        crate::say_line!(
            "{{\"path\":{},\"slug\":{},\"bytes\":{}}}",
            jstr(&rel(&root, &p)),
            jstr(&slug),
            body.len()
        );
    } else {
        crate::say_line!("{}", p.display());
    }
    Ok(0)
}

/// Public wrapper so `describe` and the parser share one table.
pub fn command_spec(c: &str) -> Option<(String, String, String)> {
    spec::spec_for(c)
}
pub fn command_takes_json(c: &str) -> bool {
    spec::takes_json(c)
}
