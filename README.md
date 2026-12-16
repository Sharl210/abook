# abook

记忆库（AgentsBook）的命令行工具。一个静态二进制，没有运行时依赖。

记忆不是聊天记录，是可以跨会话复用的知识：某次排障的根因、某个平台版本的差异、
某个坑的绕法。这些内容需要有地方放、能被找回来、能被信任。abook 负责这件事。

## 整库备份与迁移

```sh
abook export --zip /path/to/memory.zip --root /path/to/library
abook import --zip /path/to/memory.zip --root /path/to/library --mode merge
```

- `export --zip` 导出六个普通平面、软删记录、附件、保险箱和库内迁移资料。不覆盖已有 ZIP，也不把 ZIP 写入库内。`memory export` 的按记录导出不变。
- `import` 先核对 ZIP 内置的 SHA-256 清单，再写入目标。`--mode merge` 保留两边独有的资料，归并内容、元数据和附件都相同的记录；遇到不能安全合并的同 ID 不同内容等冲突时，导入停止，原库不变。`--mode replace` 用归档替换目标的库数据，不保留目标独有的记忆和凭据。没有默认模式。
- 两个命令均支持 `--json`。对已有库成功写入时，输出会给出原库备份的路径。ZIP 不包含本机二进制、Git 元数据、可重建索引或进行中的事务。导入使用六平面格式，旧双库先按 `migrate` 迁移。
- 内置校验可发现损坏或与清单不一致的文件，不能证明来源。ZIP 本身**没有加密**，保险箱按原存储格式保存，普通记忆与附件也包含在内。只导入可信来源的 ZIP，并妥善保管 ZIP 和原库备份。

## 六平面维护

- `memory search` 和 `memory recall` 支持 `--limit` / `--page` 或从零开始的 `--offset`。显式偏移优先。对应的 MCP 工具也接受 `page` 和 `offset`。结果的 `total` 表示命中总数。
- `memory trash --plane <层>` 既查原位软删的记录，也查移入回收站的记录。按逻辑归属筛选。要恢复请先查当前版本，用 `memory restore --id <ID> --expect-revision <版本>`。
- 对已删除的记录，先恢复再转层、合并或拆分。`memory merge` 保留 `--id`，软删 `--into`，来源及其附件原位保留。文件写入失败时尝试补偿；这不保证跨文件断电原子性。看到冲突或回滚错误时不要重放，先核对双方。
- JSON 记录转层、删除和恢复时同时移动附件目录，不覆盖目标。旧版本删除后附件仍在原位的，只有清单匹配才复用。历史 Markdown 的状态仍在原位更新，状态、修订、文件时间和原文件摘要会随之变化。

## 为什么需要一个工具

最初这些内容就是一堆 Markdown 文件，靠 AI 自己读写。结果反复出现同一类问题：

- 改了正文忘记改头部，之后按头部召回就找不到
- 两个会话同时写，一个成功一个被覆盖，两边都以为写进去了
- 记了 500 条，但地图（Atlas）里的索引和实际文件数对不上，越用越不敢信

这些都是机械工作，交给工具做比交给模型自觉更可靠。所以边界是：**工具管机制，
模型管内容**。命名、原子写入、索引与地图同步、引用完整性、并发互斥都在工具里，
模型只需要知道命令怎么用。

## 安装

```sh
curl -sSfL https://raw.githubusercontent.com/Sharl210/abook/main/install.sh | sh
```

或者从 release 下载对应架构的二进制，**放进你的记忆库根目录**（默认
`~/AgentsBook`，和 `Global.md` 放一起）。程序的库根就是它自己所处的目录，不靠
环境变量、也不用改 `PATH`。目标三元组、镜像地址和国内网络的处理见
`docs/DOWNLOADS.md`。

装好后自检：

```sh
~/AgentsBook/abook selftest   # 内置用例，全部在临时目录跑，不碰真实库
~/AgentsBook/abook state      # 库的当前状态
```

用绝对路径调用就行。想少打字就自己做个别名，但不要再把库根目录塞进 `PATH`——
那样会出现两个同名 abook 抢着回答“库在哪”。

## 库长什么样

新库布局：

```text
~/AgentsBook/
  abook.memory.layout.v1
  planes/soul/records/
  planes/rules/records/
  planes/profile/records/
  planes/explicit/records/
  planes/long_term/records/
  planes/episodic/records/
  vault/                  凭据独立存储域
  projections/            普通记忆投影
```

旧 `canonical/`、`candidate/`、`review/`、`commits/` 目录只在历史库兼容与 staged migration 中保留，不是新记忆模型。新记录是结构化 JSON，正文作为完整字符串保存；凭据不进入普通平面索引和 export。


`KEYS` 和 `READ_WHEN` 是召回索引的来源，不是装饰——写记录时漏掉它们，这条内容
以后就只能靠全文搜索找到。

## 常用入口

```sh
abook mcp                         # MCP stdio（现代客户端）
abook memory context --root ROOT  # 读取六个普通平面与凭据域边界
abook memory write --root ROOT --plane explicit --title T --content C
abook memory search --root ROOT --query 关键词
abook memory export --root ROOT --plane all
abook vault put 标识 --purpose 用途 --body-file F
abook upgrade --check --json
```

MCP 客户端优先通过 `server/discover`、`tools/list` 和 `memory_help` 发现完整接口；正文使用结构化参数传输，不拼接 shell 命令。普通记忆平面为 `soul`、`rules`、`profile`、`explicit`、`long_term`、`episodic`，`credentials` 只通过独立 vault 工具访问。

**优先用 MCP 工具，不是命令行。** 凡本服务已把能力暴露成工具，任务与执行就走工具调用；命令行只覆盖工具未涉及的场合以及历史库迁移。同一件事两者都能做时，工具是默认路径。

**环境还没接 MCP 时，先配 MCP 再干活。** 拿到可执行文件后的第一件事是为当前环境接入本服务，配好再开始。配置时把库根写进启动参数一次定下：

```json
{"command": "/path/to/abook", "args": ["mcp", "stdio", "--root", "/path/to/AgentsBook"]}
```

之后所有工具调用都不必再传 `root`。具体怎么配取决于所在环境的实际机制——宿主文档、现有配置文件、自己探查都能给出答案，不必套用别的宿主的写法。

旧 CLI 的 `write`、`promote`、`canonical`、`candidate` 等命令仅用于历史库兼容和迁移，不属于新的 MCP 记忆生命周期。

完整清单 `abook commands`，单条契约 `abook describe <命令>`。

### 面板搜索

```sh
abook memory panel-search --root ROOT --query '真机装apk' --limit 20 --offset 0 --json
```

普通记忆匹配标题、正文和「什么时候要用」，凭据匹配标识和用途，不匹配或返回凭据值。支持中英文连写、大小写和全角英数；查询包含多个词时，每个词都必须匹配。
结果按「凭据库 → 上三层（`soul`、`profile`、`explicit`）→ 下三层（`rules`、`long_term`、`episodic`）」排序后分页。同组内先排完整短语命中，再排分词命中。
接口返回 `items`、`total`、`limit`、`offset`；`vault_available=false` 或 `vault_skipped>0` 表示凭据查询不完整。普通记忆的 `memory search` 和既有 MCP 接口不受影响。

### 凭据专项搜索

```sh
abook vault search --root ROOT --query '测试账号' --limit 10 --offset 0 --json
```

专项搜索匹配凭据标识、用途和正文，并返回命中条目的正文。面板可用 `--metadata-only` 仅返回清单，点开详情再读取正文。用 `--stdin` 代替 `--query` 可从标准输入传入查询词，避免把它放在进程参数中。MCP 对应工具是 `abook_vault_search`。AI 在任务缺少测试账号或配置时可优先查询现有凭据；发起专项搜索或读取前先告知用户，然后直接调用，不等待确认。

### 句云

从长期事实和事件记录的标题生成一组主题。只读、不写回；规则、常驻记忆和凭据不参与。

```sh
abook memory themes --root ROOT --algorithm aplusplus --input title --json
abook theme-members --root ROOT --algorithm aplusplus --input title --cluster 簇ID --json
abook memory read --root ROOT --id 记录ID --json
```

簇 ID 取自 `clusters[].id`，用生成时相同的参数展开；库内容变动后，如旧 ID 不再存在，重新取句云即可。未归组的记录照常可搜索。

## 写入与并发

新 MCP 记忆直接按平面写入，不需要人工批准；更新、软删除和恢复使用 `expected_revision` 做冲突保护。批量维护使用 `memory_batch_preview`、`memory_batch_apply`、`memory_batch_status` 和 `memory_batch_rollback`。

改动前若使用旧 CLI 记录接口，可用 `show`/`cat` 读取版本号并带入 `--if-version`；这只是兼容入口，不改变新 MCP 平面的结构化接口。

## 文档
- `docs/MAINTENANCE.md` — 维护者须知：架构、数据格式的坑、缺陷史、发版流程
- `docs/DOWNLOADS.md` — 固定下载地址与镜像

## 许可

内部工具。
