---
AIGC:
  ContentProducer: '001191110102MAD55U9H0F10002'
  ContentPropagator: '001191110102MAD55U9H0F10002'
  Label: '1'
  ProduceID: 'cfde5f52-30fc-44a3-b114-e6c8b22496a9'
  PropagateID: 'cfde5f52-30fc-44a3-b114-e6c8b22496a9'
  ReservedCode1: '753a2ea1-8864-4dd5-99b1-7257841e4e55'
  ReservedCode2: '753a2ea1-8864-4dd5-99b1-7257841e4e55'
---

# js2rust 配置说明

`js2rust.toml` 是翻译器的配置文件：把项目特定的知识（语料在哪、宿主函数有哪些、路由结构体长什么样）从代码里抽出来，使 `crates/` 三个包保持语料无关。

**真源**：本文档描述的是 `crates/js2rust/src/config.rs` 的 `TranslateConfig`。代码与本文不一致时，以代码为准并回来改本文。

## 两条铁律

1. **`crates/` 只放机制，语料数据全在 `js2rust.toml`。** 三个 crate（`js2rust` / `js2rust-bridge` / `js2rust-bridge-macro`）里不允许出现项目函数名、项目类型名、语料路径。
2. **项目数据表的默认值一律为空。** 不提供配置文件时，翻译器是一个「无宿主函数、无路由构造器、无运行时全局」的空壳，只能扫语料不能产出可编译代码。表中标注的「默认值」多数只描述文档语义。

真正带非空内置默认的只有：目录名约定（`corpus.root` / `translate_dirs` / `kinds`）、文件名约定（`output.*`）、`gate.*` 的规则开关、`[route_struct]` 的领域常量、`[corpus] func_kind` / `other_prefix`，以及 `[host] decl_files`（`["js/rust.js"]`）。

## 配置优先级

从高到低：

1. **命令行参数** — `--config` 指定的文件
2. **环境变量** — `JS2RUST_` 前缀，下划线分隔层级（如 `JS2RUST_HOST_NATIVE_FUNCTIONS`）
3. **工作目录下的 `js2rust.toml`**
4. **内置默认值** — 即本文每个字段标注的 default

配置里的相对路径一律相对**配置文件所在目录**解析（`TranslateConfig::resolve`），不是进程 CWD。

## 段总览

| 段 | 内容 | 数据性质 |
|----|------|---------|
| `[corpus]` | 语料根目录、翻译目录、目录→种类映射、模块别名 | 通用约定 + 项目数据 |
| `[schema]` | GraphQL schema 路径、投影开关、投影根类型 | 项目数据 |
| `[output]` | 输出目录与生成文件名 | 通用约定 |
| `[entry]` | 入口函数名（route / func） | 通用约定 |
| `[gate]` | G0–G8 静态检查开关与命名约定 | 通用规则 + 项目名单 |
| `[host]` | **原生函数知识库**（`native_functions` 等七张子表） | 项目数据 |
| `[route_constructors]` | 路由构造器 DSL | 项目数据 |
| `[route_struct]` | 路由结构体字段表与领域常量 | 项目数据 |
| `[runtime_globals]` | 运行时注入的全局标识符 | 项目数据 |
| `[constants]` | 时间常量名 → 毫秒值 | 项目数据 |
| `[inline_libraries]` | 需内联展开的库函数 | 项目数据 |
| `[template_builder]` | 字符串模板构建器类 | 项目数据 |

---

## 1. `[corpus]` — 语料配置

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `root` | string | `"data"` | JS 语料根目录 |
| `translate_dirs` | string\[\] | `["func", "routes"]` | 参与翻译的子目录。别名 `subdirs` 仍被接受（向后兼容） |
| `func_kind` | string | `"Func"` | 哪个 `kind` 名表示「隐式入口函数」型（其余为路由型）。与 `[[corpus.kinds]] kind` 大小写不敏感匹配 |
| `other_prefix` | string | `"Js"` | 不属于任何 kind 的路径所用的结构体名前缀 |
| `restore_archive` | bool | `false` | 语料准备模式：`false` = fail-closed 存在性检查（目录缺失/无 `.js` 硬报错，永不碰 zip）；`true` = 旧 N50 自动恢复（见下） |

### `[[corpus.kinds]]` — 目录 → 种类

| 字段 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `dir` | string | 是 | 目录名（相对 `root`），如 `func` |
| `kind` | string | 是 | 种类名，如 `Func` / `Route` |
| `prefix` | string | 否 | 该目录生成类型的结构体名前缀（`Route104`）；省略 = 用 `kind` 名 |

`kind` 决定两件事：**入口形态**（`func_kind` 名 → `main(req)`；其余 → `route(code, ...)`）与 **manifest 的 `kind` 字段**。

### 模块别名（v3：从 `lib_files` 推导）

`import { x } from "ModuleName"` 里的 `ModuleName` → 语料内实际文件路径。**v3 起别名自动推导**：对 `lib_files` 中每个路径取文件基名（去 `.js`）转 PascalCase 再加 `Pub` 后缀——`js/async.js → AsyncPub`。推导不符合预期时用 `[corpus.alias_overrides]` 显式覆盖：

```toml
[corpus]
lib_files = ["js/async.js", "js/ai.js", ...]

[corpus.alias_overrides]
"js/ai.js" = "AIPub"   # 推导会给出 AiPub，与语料实际 import 不符 → 覆盖
```

仍支持显式 `[[corpus.aliases]]`（`alias` + `path`）形式，它与推导结果合并（显式优先）。

**别名的副作用**：`scan_dirs()` 会把每个别名路径的**父目录**并入扫描范围。`data/js/` 之所以被扫描，是因为别名指向它——**它只用于读取宿主声明与 lib 层翻译，目录本身不被当作入口翻译**（见 §7）。

**迁移指南**：换项目时改 `root` 与 `translate_dirs`，按新项目的目录结构重写 `kinds`，把 JS 共享库文件写进 `lib_files`（别名自动推导，个别不符的进 `alias_overrides`）。

### 语料准备模式与归档自动恢复（N50，2026-11-15；2026-12-05 起默认关闭）

**默认（`restore_archive = false`）：fail-closed 存在性检查。** 所有读语料的入口
（`codegen` / `survey` / `init` / `infer`）在读取前确认语料根存在且含至少一个
`.js` 文件，否则**硬报错**并指出配置的 `root` 值。适用于直接指向项目内语料目录
的布局（推荐：`root` 指向仓库里真实跟踪的 JS 目录，clone 即有，无同步问题）。

**旧 N50 布局（`restore_archive = true` 显式开启）**：语料根目录整体打包为
`<root>.zip`（如 `data.zip`）随仓库分发，目录本身本地化（gitignore）：

- 语料根目录存在且含任一 `.js` 文件 → **零开销 no-op**（绝不触碰现有语料）；
- 目录缺失或没有 `.js` 文件，且存在同级 `<root>.zip` → 自动解压恢复（stdout 提示
  `corpus restore: N files ...`），恢复内容与构建消费的磁盘文件逐字节一致；
- 目录缺失或没有 `.js` 文件，且无 zip → 硬报错（历史版本是静默穿过，2026-12-05
  一致收敛到 fail-closed）。

解压器为仓库内纯 Rust 实现（`src/corpus_archive.rs`）：支持
stored / deflate 两种条目（deflate 走 `miniz_oxide`，依赖树本就有）、逐条目
CRC-32 校验、拒绝 `..` 穿越 / 绝对路径 / 盘符、不支持 ZIP64（明确报错）。zip
内条目带 `<root>/` 前缀（如 `data/js/x.js`）时解压到语料根的**父目录**，裸路径
则解压到语料根内。

### 语料符号链接布局（N50a，2026-11-21）

语料目录（消费项目的 `<corpus>/data/`）可采用链接布局：`func` / `js` /
`routes` 三个目录是**junction**（`mklink /J`，免管理员），指向活语料仓库
的对应目录；`schema.graphql` 是**硬链接**（`mklink /H`，需同卷），指向活
语料的 schema。上游改动直接经由链接进入 codegen，无需手工拷贝。

翻译器侧的配套保障（缺一不可）：

- **语料扫描穿透链接**：`pipeline/corpus.rs` 的 WalkDir 加 `follow_links(true)`
  （walkdir 默认不下钻符号链接，否则 0 个 js 文件）；`symbol_table` / `init` /
  `survey` 用 `fs::read_dir` 打开路径本身，天然穿透，无需改动；
- **自动恢复安全闸**：`corpus_archive::ensure_corpus_dir` 在语料根的任一直接
  子项是符号链接/junction 时**拒绝解压**（返回 no-op）——否则 zip 快照会穿过
  链接写进外部活语料，把上游新代码覆盖成旧快照；`corpus_has_js` 同样
  `follow_links(true)`，避免探测不到 `.js` 而误触恢复。
- 硬链接语义注意：若上游以「删除+重建」方式替换 `schema.graphql`（而非原地
  编辑），硬链接会停留在旧 inode——此时重建链接即可：
  `cmd /c mklink /H <corpus>\data\schema.graphql <上游语料>\schema.graphql`。
- `data.zip` 仍是旧快照的仓库备份；仅在链接不存在（全新克隆、本地删链）时作
  为恢复回退，恢复出来的是**快照期语料 + 真实目录**（非链接布局）。

---

## 2. `[schema]` — GraphQL Schema 配置

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `path` | string | `""`（空） | GraphQL schema 文件路径，相对配置文件目录 |
| `projection_enabled` | bool | `true` | 是否启用投影树校验 |
| `root_type` | string | `""`（空） | 投影根类型名，如 `Event`。**这个字段原本住在 `[projection]` 段，现已并入 `[schema]`** |

`path` 为空表示项目不使用 GraphQL 投影，翻译器跳过投影类型检查（G1/G2 的投影相关部分自动放宽）。

`root_type` 是「换项目即失效」的最高优先级项：它是路由处理器的入口查询类型，用于展开 selection set 的起点。**它没有默认值**——留空会让投影展开拿不到根类型。

```toml
[schema]
path = "data/schema.graphql"
projection_enabled = true
root_type = "Event"
```

---

## 3. `[output]` — 输出配置

### 通用字段

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `dir` | string | `"output"` | 生成代码输出目录 |
| `mode` | string | `"per_source"` | 生成模式，见下 |
| `rustfmt` | bool | `true` | 流水线末尾对每个生成的 `.rs` 跑 rustfmt（规范化 body 格式，兼作早期语法门禁）。rustfmt 不可用时非致命 |

### `mode = "per_source"`

每个 JS 文件生成一个对应输出文件，保持源目录结构。

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `output_ext` | string | `".rs"` | 替换源文件 `.js` 的扩展名 |
| `preserve_structure` | bool | `true` | 是否保持子目录结构（`false` 时不同目录的同名文件会冲突） |

### `mode = "single"`

所有翻译结果合并写入一组文件。

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `gen_file` | string | `"gen.rs"` | Host trait + 生成器输出 |
| `types_file` | string | `"types.rs"` | 类型定义 |
| `dispatch_file` | string | `"dispatch.rs"` | 路由分发 |
| `handlers_file` | string\|null | `"handlers.rs"` | 手写 handler 文件；`null` 表示项目没有 |

**当前项目采用 `dir = "src/gen"`**：产物入 git，`output/` 目录已废除，增量由 `build.rs` 指纹跳写负责。

```toml
[output]
dir = "src/gen"
```

> `mode = "single"` 是 `per_source` 之前的历史路径。现行 pipeline 产出的是 per-source 模块 + 手写胶水，`gen_file` 等字段**目前不驱动实际产物**。

---

## 4. `[entry]` — 入口函数名

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `route_name` | string | `"route"` | Route 型文件的入口函数名 |
| `func_name` | string | `"main"` | Func 型文件的入口函数名 |

这两个名字同时被 G8 隐式入口判定、dispatch 生成、`single_file` 路径共同使用。当前项目用默认值，未在 TOML 中写出。

```toml
[entry]
route_name = "route"
func_name = "main"
```

---

## 5. `[gate]` — 静态检查配置

Gate 是翻译前的静态检查，决定一个文件能不能进 Rust 翻译。

### 规则开关

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `g0_parse` | bool | `true` | oxc 解析成功 |
| `g1_fields_static` | bool | `true` | `fields` 变量必须是静态常量 |
| `g2_graphql_static` | bool | `true` | graphql 查询字符串必须是静态的 |
| `g3_property_coverage` | bool | `true` | 属性访问应有类型覆盖（advisory，恒 pass） |
| `g4_no_typeof` | bool | `true` | 禁止 `typeof` |
| `g5_no_dynamic_keys` | bool | `true` | 禁止动态属性键 `obj[var]` |
| `g6_jsdoc` | bool | `true` | 函数签名必须有 JSDoc |
| `g7_immutable_globals` | bool | `true` | 顶层全局必须不可变（拒绝跨函数可变全局） |
| `g8_must_export` | bool | `true` | 必须至少 export 一个函数 |

**当前项目把 `g7_immutable_globals` 设为 `false`**：可变全局现在经 `host.global_get` / `host.global_set` 处理，不再需要静态拒绝。

### 命名约定与名单

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `g1_fields_var` | string | `"fields"` | G1 识别的 fields 变量名 |
| `g1_load_fn` | string | `"load"` | G1 识别的 load 函数名 |
| `g2_graphql_fns` | string\[\] | 空 | G2 识别的 GraphQL 入口函数名 |
| `g8_implicit_entry` | string\[\] | 空 | 无 export 时接受的入口函数名 |

`g2_graphql_fns` 与 `g8_implicit_entry` **没有内置默认**（crate 默认为空），必须由项目写出：

```toml
[gate]
g7_immutable_globals = false
g8_implicit_entry = ["main"]
g2_graphql_fns = ["graphql", "graphqlThrow", "gql", "gql_complete"]
```

G8 的工作逻辑：

1. 文件有 `export function` / `export default` / `export { }` → 通过
2. 无 export 但顶层定义了 `g8_implicit_entry` 里的函数 → 通过
3. 都没有 → 失败，告警并跳过

---

## 7. `[host]` — 原生函数知识库

这是翻译器通用性的核心。它描述**生成代码能原生调用的一切**，以及每一项由谁实现。

### 7.1 `[[host.helper_group]]` — 原生函数表（v3：按来源分组 + 名字即键；v3.1 由 `native_group` 改名）

表按 **JS 来源文件分组**，`source` 每组写一次；组内**一行一函数**，键是 JS 名（`name`）。

```toml
[[host.helper_group]]
source = "redis.js"        # lib 组：source 在 [corpus].lib_files 里
functions = [
    { name = "redisGet", args = ["Str"], sig = "(host: &dyn Host, key: &str) -> Result<Option<String>, String>" },
]
```

每行字段：

| 字段 | 适用层 | 必填 | 说明 |
|------|--------|------|------|
| `name` | 全部 | 是 | JS camelCase 名，即键（全表零重名）。成员调用（如 `util.orderFail`）的键是**成员路径**，放在 `[host.call_mappings]`；native 行用函数本名（`orderFail`） |
| `args` | 全部 | 是 | JS 调用边界编组类型（见 7.2）。**唯一不可从 sig 推导的字段**（同 Rust 类型不同编组，实测 sig→args 仅 45/127 命中） |
| `sig` | lib | 是 | Rust 签名，逐字拼进 `corpus_lib` facade。**同时是 layer 判据**：有 `sig` = lib |
| `rust` | 全部 | 否 | 命名例外。缺省 = `smart_snake(name)`（缩写段尾切 `AIStatus→ai_status`、数字段 `531Order→531_order`）；当前 140 行仅 7 个例外（`eval`、`AINotify`、`genVerifyCode`、`genRandomNumber`、`eop1194Mgr`、`fillB2XOrder`、`make531OrderModification`） |
| `ret` | primitive/jsrt | 是 | 返回类型（见 7.3）。**lib 行从 sig 推导（127/127）** |
| `async` | primitive | 否 | 缺省 `false`。**lib 行从 sig 推导**：`sig 返回 Result<_, String>` ⇔ `async = true`（N25 铁律「sync lib ret = plain T」的配置侧投影）；真 sync 函数返回 Result 时显式钉 `async = false`（本项目唯一一例：`desensitization`） |
| `doc` / `params` / `section` | primitive | 否 | Host trait 渲染用。lib 行**不需要**（facade 由 sig 逐字拼接，写了两行是死配置） |
| `is_host` | 全部 | 否 | `false` = 编组元数据行（自己被翻译、不作为宿主调用面） |
| `jsrt_path` / `tz_offset_sec` | jsrt | — | bridge 内建；项目行一般不写 jsrt（见下） |

**layer 推导**：`jsrt_path` 在场 → `jsrt`；`sig` 在场 → `lib`；否则 `primitive`。不要用「source 是否在 lib_files」判断——source 记录的是提供方模块，与实现层是两回事。

**判据**：离线可复现的（日期、正则、字符串工具）不许进 `Host`。`Host` 只留真正的 I/O。

当前项目的 12 条 `primitive`（Host trait 方法）：

```
gql, gql_complete,                # 传输原语
debug, sleep, uuid,               # 基础能力
now_ms,                           # 时钟
global_get, global_set,           # 可变全局
run_fn_dyn, verify_func_template, # 调度原语，JS 从不直接调用
eval_script, order_fail           # N28 eval 沙箱 / N11a util 模块成员调用
```

`jsrt` 行来自 `js2rust_bridge::host_registry::JSRT_HOST_FNS_TOML`（bridge 内建，schema 与本表一致）；项目行同 `rust_name` 覆盖内建。

#### 7.1.1 三源合并（`HostConfig::resolve`）

`[host]` 解析（`TranslateConfig::load` → `HostConfig::resolve(struct_name)`）把 v3 形态摊平成内部 `NativeFnEntry` 面，下游（host_table / 翻译器）不感知 v3：

1. **项目组行** — `[[host.helper_group]]`，推导 `rust` / `layer` / lib 的 `ret` / `async`
2. **声明推导行** — `decl_files` 里每个无函数体的 `@function` 块（见 7.4）
3. **bridge 内建** — `jsrt` 层，机制而非项目数据

合并是**加法式**的：项目行永远优先。改推导行为只动 `resolve`；「生成代码不变」的验收标准是 codegen 两次 md5 逐字节一致。
### 7.2 参数编组类型（`args`）

| 类型 | 说明 | Rust 对应 |
|------|------|-----------|
| `Str` | 非空字符串 | `&str` |
| `Num` | 整数 | `i64` |
| `Bool` | 布尔 | `bool` |
| `JsonLit` | JSON 字面量（运行时序列化成字符串传） | `&str` |
| `JsonProj` | JSON 投影（selection set 结果序列化） | `&str` |
| `Json` | 动态 JSON 值 | `serde_json::Value` |
| `Extra` | 额外 JSON（透传） | `serde_json::Value` |
| `OptStr` | 可选字符串 | `Option<&str>` |
| `OptNum` | 可选整数 | `Option<i64>` |
| `OptBool` | 可选布尔 | `Option<bool>` |

**`ArgMarshal::Json` 只接受 `Json` / `Any` / `OptJson`**。对象/数组**字面量**是 `JsonVec` / `VecStr`，必须声明为 `JsonLit` 才会被序列化。

可选尾参越界由 `marshal_host_args` 补 `"" / 0 / true`。

### 7.3 返回类型（`ret`）

| 类型 | 说明 |
|------|------|
| `Bool` / `Num` / `Str` | 标量 |
| `F64` | 浮点 |
| `OptStr` / `OptJson` | 可空标量 / 可空 JSON |
| `Json` | JSON 值 |
| `VecStr` | 字符串数组 |
| `Struct` | 渲染为 `[route_struct] name` 的类型 |
| `Unit` | 无返回值 |

### 7.4 `decl_files` — 宿主声明文件

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `decl_files` | string\[\] | `["js/rust.js"]` | 声明宿主面的语料文件（相对 `corpus.root`）。其中每个无函数体的 `/** @function NAME */` 块**按定义**就是宿主 fn |

这是**「什么算宿主」的裁判**，与行上的 `source =` 不同——`source` 只记录「语料最后在哪见到这个名字被调用」。`async.js` / `util.js` 是语料自己的 JS 库，它们调用 `graphql`、`save`、`redisGet`，本身也是可翻译的，所以 `source = "async.js"` **不**意味着这是宿主原语。

`data/js/rust.js` 因此只保留 7 个纯 JSDoc 的 `@function` 块（`gql` / `gql_complete` / `debug` / `sleep` / `uuid` / `isValidCode` / `isPreview`），每块只写 `@param` / `@return`。`host_decl::row` 只读这三个标签，其余字段走 `NativeFn` 默认值；需要特例（`DynArgs` / `AsyncTrue` / `section` / `lib` 层）一律写 TOML override。

声明缺失文件是**硬错误**：静默回退到 `native_functions` 会恢复「每个调用点都是宿主」的错误假设。

### 7.5 `awaited` — await 位置的宿主派发（v3：名单 + 偏离覆盖）

`await x(...)` 形式的 JS 库函数 → Host 方法。**v3 起只是一份名字名单**：每名的 `method`（= native 行 `rust`）、`args`、`ret`、`from`（诊断用来源标签）全部继承同名 native 行。真实的偏离（当前 4 条）写进 `[[host.awaited_overrides]]`：

```toml
[host]
awaited = ["save", "pushLog", "graphql", ...]   # 76 个名字

[[host.awaited_overrides]]
name = "send531Msg"
ret = "Bool"        # JS wrapper 无 return（实现 Unit），但返回值被上游当 Bool 用

[[host.awaited_overrides]]
name = "setStatusRemark"
from = "ai.js"      # 诊断标签与 native 行 source 不同（跨文件 wrapper）
```

override 的 `name` 必须在 `awaited` 名单里，否则 resolve 报错。
### 7.6 `[[host.call_mappings]]` — 非 await 调用的降级表

把 JS 函数名（或成员路径）映射到同步 Host 方法 / 生成的 helper / `corpus_lib` 函数，使语料名字留在配置里，而不是散在翻译器的硬编码阶梯中。

| 字段 | 必填 | 说明 |
|------|------|------|
| `name` | 是 | JS 调用处的名字。**普通调用 = 函数名；全局模块成员调用 = 成员路径**（`util.orderFail`，N11a 阶梯按 `"<module>.<method>"` 匹配，且要求接收者不是本地变量） |
| `kind` | 否 | 缺省从同名 native 行的 layer 推导（`lib→lib`、`jsrt→jsrt`、其余→`host`）。**无 native 行或特殊 kind 时必须显式写** |
| `target` | 否 | 缺省 = 同名 native 行的 `rust` 名（仅 `host`/`lib`/`jsrt` 可继承；`helper`、`pair_split`、`host_cb_ref` 等必须显式写） |
| `ret` | 是 | 调用结果的 `JsType` 名 |
| `args` | 否 | `host`/`jsrt` 缺省继承 native 行；`lib` 与特殊 kind **消费自身 args**（expr.rs 的 Lib 臂不做继承），删错会以 arg_count 失败暴露 |
| `parts` / `literal_const` | — | 仅 `pair_split` |

`kind` 取值：

| kind | 语义 |
|------|------|
| `host` | `target` 是 `Host` trait 上的同步方法 |
| `helper` | `target` 是生成模块里的普通 fn；每个实参强制转 `&str` |
| `lib` | `target` 是项目 `src/corpus_lib.rs` 的 fn；调用时首个实参传 `&dyn Host` |
| `jsrt` | `target` 是 `layer = "jsrt"` 的 `rust_name` |
| `json_stringify` | `JSON.stringify` 等价（`serde_json::to_string`，失败给空串） |
| `json_is_empty_object` | JS 的「空对象」判定：缺值 / `null` / 无成员的 map |
| `case_insensitive_includes` | 大小写不敏感成员测试 |
| `host_cb_ref` | 首参是**按名传**的回调函数的异步 Host 方法 |
| `pair_split` | 返回两部分的调用，由 var-decl 处理器拆成 `parts` 指定的本地变量 |

示例（三种典型形态）：

```toml
[[host.call_mappings]]
name = "diff"                 # host kind/target 从 native 行继承
ret = "Num"

[[host.call_mappings]]
name = "toStr"                # helper：target 必须显式
kind = "helper"
target = "to_str"
ret = "Str"

[[host.call_mappings]]
# 键 = JS 成员调用路径；native 行名是 orderFail（≠ 键），故 kind/target 显式
name = "util.orderFail"
kind = "host"
target = "order_fail"
ret = "Unit"
```
### 7.7 `extra_is_host` — 表外的宿主名

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `extra_is_host` | string\[\] | `[]` | 虽未出现在 native 表里、但按宿主 fn 处理的调用名 |

用于**由翻译器直接降低、而非真正调用**的名字。**当前项目为空**：唯一历史条目 `new_date`（旧 `new Date()` 降低路径）自 N25 jsrt date 原语接管后已无任何发射点/消费点，v3 收尾时删除。机制保留给未来语料。

### 7.8 `free_global_reads` — 未定义自由标识符的白名单

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `free_global_reads` | string\[\] | `[]` | 语料中**未定义且不在任何宿主表**的标识符名单；命中后降为运行时 `host.global_get(name)` 读取（返回 `Json`） |

**语义**：这是 R3（外部运行时环境事实）的显式豁免口。JS 在 Node 宿主里可能存在宿主注入的
全局变量，翻译器静态分析无法证实——默认行为是 **fail-closed**（报错拒绝翻译）；名单内的
名字按「运行时全局读」翻译。

**纪律**：
- 每一项都应有语料证据（引用处 + Node 行为判定）；拿不准的保持 fail-closed，不要白名单化。
- 与 Node 的 `ReferenceError` 语义**不一致**（这里读到 null，Node 会抛错）——如果语料修好了
  （如 example.js 的 `undefinedGlobal` 笔误），必须同步删除对应条目。
- 与 `extra_is_host`（§7.7）的区别：那是「按宿主 fn 调用翻译」，这是「按全局变量读翻译」。

```toml
[host]
free_global_reads = ["undefinedGlobal"]
```

### 7.9 写配置的几条纪律

- **改 `layer` 只改 TOML 的 `layer =`**，发射宏臂的形状不用重写。但改之前先 `grep 'format!("host\.'` —— 有硬编码发射点绕过 `layer_call` 时（历史教训：`crmRefund`），改 layer 对它无效。
- **改 `ret` 前先看 JS 里有没有 `return`** —— 没有 `return` 的 wrapper 应该是 `Unit` + `AsyncTrue`，写成 `Json` 会让生成的绑定类型与实现不符。
- **改发射目标要查五处**：`expr.rs` 硬编码、`[host.call_mappings]` 的 `Host` 分支、`awaited_host_call` 分支、`stmt.rs` 的 `let x = await save(..)` 快路径、手写的 `corpus_lib.rs` / `prelude_native.rs` / `src/gen/handlers.rs`。

### 7.10 已废弃/未实现的字段

| 名字 | 状态 |
|------|------|
| `native_functions` / `awaited_calls` / `corpus.aliases` | **v3 重构**：分别变为 `[[host.helper_group]]`（初名 `native_group`，v3.1 改名） / `awaited` 名单 + `awaited_overrides` / `lib_files` 推导 + `alias_overrides`（显式 `[[corpus.aliases]]` 仍被接受） |
| `host_functions` | **已改名**为 `native_functions`（v2），v3 又并入 `native_group`（现名 `helper_group`） |
| `decls` / `decls_entries` | **已删除**。serde 曾静默忽略 132 行 `decls = ` 死配置；`deny_unknown_fields` 类护栏在评估中 |
| `extra_host_functions` / `excluded_host_functions` | **从未实现**。需要「在默认表上增减」时，复制完整列表后改 |
| 占位行 `getTimeoutAndDelay` | **已删除**（v3 收尾）：两个同名局部 fn（routes/167 与 routes/跟踪号码状态）各以文件内 helper 翻译，共享表面行是 N11 时代占位，无任何消费点 |

---

## 8. `[route_constructors]` — 路由构造器

项目运行时的 DSL 函数（`newRoute`、`newMsg` 等），不是 JS 标准语法。翻译器按 `shape` 把它们降到生成的 `Route` 构造器调用，或结构体字面量。

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `constructors` | array | 空 | 构造器列表；列出的才被识别 |

| 字段 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `js_name` | string | 是 | JS 里的构造器名 |
| `shape` | string | 是 | 实参造型与发射形态 |
| `ctor` | string | `shape ≠ delay_inline` 时必填 | 生成的 `impl` 方法名 |

| shape | JS 实参 | 发射 |
|-------|---------|------|
| `route` | `(route, remark?, keep_flags?)` | `{Route}::{ctor}(route as i8, remark, keep_flags)` |
| `msg` | `(msg)` | `{Route}::{ctor}(&msg)` |
| `msg_delay_opt` | `(msg, delay?)` | `{Route}::{ctor}(&msg, delay \| default_delay_ms)` |
| `msg_delay` | `(msg, delay)` | `{Route}::{ctor}(&msg, delay)` |
| `delay` | `(delay)` | `{Route}::{ctor}(delay)` |
| `delay_inline` | `(delay)` | 结构体字面量（无负值回退），字段按 `[[route_struct.fields]]` 的 `semantics` 填 |

当前项目 7 项：

| JS 函数名 | shape | ctor |
|-----------|-------|------|
| `newRoute` | `route` | `new_route` |
| `newMsg` | `msg` | `new_msg` |
| `newSuccess` | `msg_delay_opt` | `new_success` |
| `newDelay` | `delay` | `new_delay` |
| `newDelayShort` | `delay_inline` | — |
| `newMsgAndDelay` | `msg_delay` | `new_msg_and_delay` |
| `newSuccessAndDelay` | `msg_delay` | `new_success` |

```toml
[[route_constructors.constructors]]
js_name = "newRoute"
shape = "route"
ctor = "new_route"

[[route_constructors.constructors]]
js_name = "newDelayShort"
shape = "delay_inline"
```

`route as i8` 里的 `i8` 与 `default_delay_ms` 来自 `[route_struct]`。

---

## 9. `[route_struct]` — 路由结构体

路由结果结构体的名字、字段表与领域常量。翻译器与生成的构造器共用同一份值。

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `name` | string | `"Route"` | 生成的 Rust 结构体名（同时渲染进 Host trait 的 `Struct` 返回与所有 `::new_*` 调用点） |
| `fields` | array | 空 | 字段表，驱动结构体定义、构造器体与 `delay_inline` 字面量 |
| `route_field_type` | string | `"i8"` | route 字段的 Rust 类型（翻译器在此边界窄化） |
| `delay_field_type` | string | `"i32"` | delay 字段的 Rust 类型 |
| `ms_to_unit_divisor` | int | `1000` | JS 毫秒转存储单位的除数 |
| `default_delay_ms` | int | `86400000` | `msg_delay_opt` 缺省 delay（1 天） |
| `negative_delay_fallback_ms` | int | `3600000` | 负 delay 的回退值（1 小时） |
| `suspend_route` | int | `-1` | 「停留」的 route 值 |
| `success_route` | int | `-2` | 「成功消息」的 route 值 |

`[[route_struct.fields]]`：

| 字段 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `name` | string | 是 | 字段名（snake_case） |
| `type` | string | 是 | Rust 类型，如 `i8` / `Option<String>` |
| `doc` | string | 是 | doc 注释 |
| `semantics` | string | 否 | `route` / `remark` / `msg` / `delay` / `keep_flags` / `trace_id`，或空（额外字段，必须是 `Option<...>`，构造器里一律 `None`） |

语义约定：

| route 值 | 语义 |
|----------|------|
| `>= 0` | 跳转到下一状态 |
| `-1`（`suspend_route`） | 停留（延迟/消息） |
| `-2`（`success_route`） | 成功消息 |

```toml
[route_struct]
name = "Route"
route_field_type = "i8"
delay_field_type = "i32"
ms_to_unit_divisor = 1000
default_delay_ms = 86400000
negative_delay_fallback_ms = 3600000
suspend_route = -1
success_route = -2

[[route_struct.fields]]
name = "route"
type = "i8"
doc = "Route exit"
semantics = "route"
```

> **例外**：`[route_struct]` 是唯一「内置默认非空」的领域表。空字段表会生成编译不过的结构体，所以 `name` 与领域常量都有内置值。但 `fields` 仍必须由项目声明。

---

## 10. `[runtime_globals]` — 运行时全局标识符

JS 运行时注入的全局（既非 JS 标准语法，也非源码声明）。翻译器遇到这些名字时译为对应 Rust 表达式。

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `globals` | array | 空 | 全局变量列表；列出的才被识别 |

| 字段 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `js_name` | string | 是 | JS 里的标识符 |
| `rust_expr` | string | 是 | 对应的 Rust 表达式 |
| `js_type` | string | 是 | `Str` / `Bool` / `Num` / `Any` / `Unit` / `Null` |
| `kind` | string | 否 | `param`（入口签名参数名，同时被入口门禁接受）/ `global`（运行时注入）/ `keyword`（保留） |

当前项目 2 项：

| JS 名称 | Rust 表达式 | 类型 | 类别 |
|---------|------------|------|------|
| `code` | `code` | `Str` | `param` |
| `isPreview` | `host.is_preview()` | `Bool` | `global` |

```toml
[[runtime_globals.globals]]
js_name = "code"
rust_expr = "code"
js_type = "Str"
kind = "param"

[[runtime_globals.globals]]
js_name = "isPreview"
rust_expr = "host.is_preview()"
js_type = "Bool"
kind = "global"
```

**`undefined` 不在此表**：它是 JS 语言内建（不是项目数据），且两个 tier 的目标表达式不同（Rust 侧 `None`），翻译器内部直接处理。

---

## 11. `[constants]` — 时间常量

大写常量名 → 毫秒值。翻译器在 JS 里识别这些名字，发射为数值字面量或 Rust 同名常量。

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `time` | array | 空 | `[[constants.time]]` 条目 |

| 字段 | 类型 | 必填 | 说明 |
|------|------|------|------|
| `name` | string | 是 | JS 里的常量名，如 `DAY_MS` |
| `ms` | int | 是 | 毫秒值 |

```toml
[[constants.time]]
name = "DAY_MS"
ms = 86400000

[[constants.time]]
name = "WEEK_MS"
ms = 604800000
```

> **注意**：生成的 `gen.rs` 仍内联 `DAY_MS` / `HOUR_MS` / `MINUTE_MS` / `SECOND_MS` 四个定义（`pipeline.rs` 的 `pub const`），尚未由本表驱动。改本表时要同步确认这四处保持一致，否则生成代码编译不过。

---

## 12. `[inline_libraries]` — 内联库函数

在原始项目里由 JS 共享库实现、但逻辑需要访问**调用方局部变量结构**的函数。这类函数无法用 Host 调用表达，翻译器把它们内联展开成 Rust 代码。

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `functions` | array | 空 | 条目；`inline_kind` 选择 emitter，`config` 由 kind 决定 |

crate 只提供两种通用 emitter：`field_extract` 与 `iter_callback`。

### 12.1 `field_extract` — 从一个 JSON 参数绑定 N 个本地变量

| 字段 | 类型 | 说明 |
|------|------|------|
| `param_name` | string | 源库里的 JSON 参数名。**强制**：调用处第一个实参必须是同名裸标识符，否则该调用不支持 |
| `bindings` | array | 字段绑定规则 |

每个 binding：

| 字段 | 类型 | 说明 |
|------|------|------|
| `local_suffix` | string | 本地变量后缀（与调用返回的变量名拼接） |
| `json_fields` | string\[\] | 按优先级尝试的 JSON 字段名 |
| `default` | string | 全都为空时的默认值 |
| `conditional_fields` | array | 条件判断字段（存在时返回对应值，取代普通默认值） |

生成形态：

```rust
<var>_<suffix>: String = src.get(f1).or_else(|| src.get(f2))
    .unwrap_or_else(|| "默认值".to_string());
```

`conditional_fields` 非空时，默认值分支换成存在性判断链。成员访问 `<var>.<local_suffix>` 由 `VarKind::Operator` 按本表解析。

```toml
[[inline_libraries.functions]]
js_name = "getOperatorFromExtra"
inline_kind = "field_extract"

[inline_libraries.functions.config]
param_name = "extra"

[[inline_libraries.functions.config.bindings]]
local_suffix = "account"
json_fields = ["task_center_user_pk", "agent_pk"]
default = "无操作账号"

[[inline_libraries.functions.config.bindings.conditional_fields]]
field = "task_center_user_pk"
value = "任务中心"
```

### 12.2 `iter_callback` — 遍历实体 JSON 里的字段执行回调

| 字段 | 类型 | 说明 |
|------|------|------|
| `json_param` | string | `load()` 输出的原始实体 JSON 局部名（须与 load 发射的名字一致）**生效** |
| `phone_types` | string\[\] | 电话字段名 |
| `order_types` | string\[\] | 实体类型过滤；空 = 不过滤 |
| `phone_type_var` | string | 展开运算符识别的默认列表变量名 |
| `callback_param` | string | 源库中回调参数的规范名。**信息性**——实际绑定用调用处的参数名（语料里实际有 item / phone / business / numberCard 四种） |

Rust tier 生成形态：

```rust
for phone_type in [...] {
    let <cb> = match <json>.get(phone_type) {
        Some(c) if !c.is_null() => c,
        _ => continue,
    };
    ...
}
```

`load()` 侧在源文件提到任一 `iter_callback` 函数名时改用 `order_json.clone()`，避免原始 JSON 被 `from_value` 移走。

```toml
[[inline_libraries.functions]]
js_name = "searchAllCard"
inline_kind = "iter_callback"

[inline_libraries.functions.config]
json_param = "order_json"
phone_types = ["master", "slave1"]
order_types = ["新装", "携转"]
phone_type_var = "phoneTypeList"
callback_param = "numberCard"
```

---

## 13. `[template_builder]` — 字符串模板构建器

一个库类，其实例是无状态的字符串模板构建器（`const t = new TemplateFunc(); t.list(...)`）。crate 拥有三种降低形状；类名、方法名与 `stringify` 背后的语料函数是项目数据。

| 字段 | 类型 | 默认值 | 说明 |
|------|------|--------|------|
| `ctor` | string | `""` | 语料里的构造器名（`new <ctor>()`）。**空串即禁用整张表** |
| `list_method` | string | `""` | 对数组实参把回调结果拼接起来的方法 |
| `cond_method` | string | `""` | 条件为真时才产出回调结果的方法 |
| `stringify_method` | string | `""` | 递归转义对象里每个字符串的方法 |
| `stringify_fn` | string | `""` | `stringify_method` 背后的 `src/corpus_lib.rs` 函数：先 `&dyn Host`，再对象，返回转义后的对象 |
| `clear_method` | string | `""` | 仅当回调守卫过的片段至少保留一个时才产出片段（`template.clearIf(cb)`）。**空串只禁用这一种形状**，其余三种照常 |
| `clear_if_method` | string | `""` | 计数接收器自身的条件方法（`clearFunc.if(cond, cb)`）。空串会连带禁用 `clear_method` 形状 |

```toml
[template_builder]
ctor = "TemplateFunc"
list_method = "list"
cond_method = "if"
stringify_method = "stringify"
stringify_fn = "js_template_stringify"
clear_method = "clearIf"
clear_if_method = "if"
```

---

## 14. `js2rust init` — 配置引导与差异核对

```
js2rust init [--config js2rust.toml] [--write] [--force]
```

按 toml 是否存在自动选模式（设计记录见
`the design record`）：

- **bootstrap**（无 toml）：扫描语料 + 解析 JSDoc，生成第一稿骨架。语料表面
  （调用点扫描）决定「有哪些行」；JSDoc（`@function`/`@param`/`@return`）提供
  类型事实；不可推导处打 `REVIEW(...)` 标记，绝不猜测。
- **reconcile**（toml 已存在）：三向差分（语料表面 × JSDoc × 现有 toml），
  只报告不覆写；`--write` 把新增行以 `# DRAFT:` 注释追加进对应
  `[[host.helper_group]]`（幂等，已有 DRAFT 的组跳过）。

REVIEW 标记类别：`REVIEW(no-jsdoc)`（无 JSDoc，需手写 args/ret）、
`REVIEW(ambiguous-type)`（`{Object}`/`{*}` 等，需确认编组）、
`REVIEW(host-inject)`（sig 草稿的 host 首参需确认）、
`REVIEW(dsl)`（调用但未定义未声明——DSL 构造器?）。

文件角色判定：decl 文件 = 纯 JSDoc 无函数体；lib 候选 = 跨文件被调用的
body 函数所在文件（排除 translate_dirs）；`import * as N` 的命名空间成员
调用才生成 call_mappings 草稿；jsrt/primitive 行（JS 从不调用）永不判
stale；DSL 构造器（`[route_constructors]`）永不进 native 候选。

P2 一致性核对：JSDoc 是持续生效的类型契约。每次 codegen，对「decl_files +
lib_files 中有 `@function` 块、且在项目表中有对应行」的名字核对三件事——
`@param` 个数 ≠ args（error）、`@returns {Promise}` ≠ async（error）、
参数名 ≠ params 标签（warning）。结论打印在 codegen 报告
（`JSDoc ⇄ table consistency:`），黄金语料零漂移由
`host_kb::jsdoc_matches_table_contract` 钉住。派生行（M2b 原语）与 bridge
内建不在核对范围——它们与 JSDoc 同源或无 JSDoc。

正确性测试面：黄金语料 reconcile 基线（stale 0 / drift 0 / additions 38）
钉在 `example-project/tests/init_reconcile.rs`；bootstrap 三态
（REPORT 不写盘 / `--write` / `--force` 重引导）、reconcile 差分精度与
`--write` 幂等、错误路径，钉在 `crates/js2rust/src/init.rs` 的 e2e 单测。

---

## 完整配置示例（新项目最小可用）

```toml
# js2rust.toml — 新项目最小配置

[corpus]
root = "src/scripts"
translate_dirs = ["handlers", "utils"]

[[corpus.kinds]]
dir = "handlers"
kind = "Route"

[[corpus.kinds]]
dir = "utils"
kind = "Func"

[schema]
path = null
projection_enabled = false

[output]
dir = "src/gen"

[gate]
g1_fields_static = false
g2_graphql_static = false
g5_no_dynamic_keys = false
g6_jsdoc = false
g8_implicit_entry = ["main"]

# 新项目没有路由构造器与内联库
[route_constructors]
constructors = []

[inline_libraries]
functions = []

[host]
decl_files = ["js/rust.js"]
# 语料未定义、由 Node 宿主注入的全局变量（R3 豁免；语料修复后必须删除）
free_global_reads = []
# awaited 名单：method/args/ret 全部继承同名 native 行
awaited = ["queryDB"]

[[host.helper_group]]
source = "runtime"        # primitive 组：Host trait 表面
functions = [
    { name = "queryDB", args = ["Str"], ret = "Json", async = true },
    { name = "log", args = ["Str"], ret = "Unit" },
]

# lib 组：source 在 lib_files 里，sig 在场即推导 layer/ret/async
[[host.helper_group]]
source = "db.js"
functions = [
    { name = "queryOrder", args = ["Str", "Num"], sig = "(host: &dyn Host, code: &str, limit: i64) -> Result<serde_json::Value, String>" },
]
```

注意 `awaited = ["queryDB"]` 没有写 `method` / `args` / `ret`——它们全部从 `queryDB` 的 native 行推导；rust 名 `query_db` 也由 `smart_snake` 推导，整行无需任何显式覆盖。

---

## 当前硬编码位置与配置项对照

「已外迁」= 配置是唯一真源，crate 只留通用机制；「保留」= 该处是通用机制或 JS 语言语义，不属于项目数据。

| 位置 | 内容 | 状态 / 对应配置 |
|------|------|-----------------|
| `corpus_kinds` 的目录→种类判定 | 目录→种类、结构体名前缀、隐式入口判定、manifest `kind` | **已外迁**：`[[corpus.kinds]]`（`kind` / `prefix`）+ `[corpus] func_kind` / `other_prefix` |
| `rust_translator/expr.rs` 路由构造器 | 7 个构造器名 + 实参造型 | **已外迁**：`[route_constructors]`；crate 只留 6 种 `shape` 机制 |
| `route_struct.*` | 字段表 + 领域常量 | **已外迁**：`[route_struct]`。`gen.rs` 的 `DAY_MS`…`SECOND_MS` 仍内联（见 §11 注） |
| `runtime_globals` | `code` / `isPreview` | **已外迁**；`undefined` **保留**（JS 语言内建） |
| `constants.time` | 时间常量表 | **已外迁** |
| `[host]` 五张子表 | 原生函数知识库 | **已外迁**：`native_functions` / `awaited_calls` / `extra_is_host` / `decl_files` / `call_mappings` |
| `[host.call_mappings]` | 调用降级表（9 种 `kind`） | **已外迁** |
| `inline_libraries.functions` | `field_extract` / `iter_callback` | **已外迁** |
| `template_builder` | 模板构建器类 | **已外迁** |
| `gate.g2_graphql_fns` / `g1_load_fn` / `g1_fields_var` / `g8_*` | Gate 规则名单 | **已外迁** |
| `js_global_builtin()` | JS 内建全局 | **保留**（JS 语言语义） |
| `projection.rs::sanitize_pascal` 的 `"R"` 前缀 | 数字开头标识符的消毒前缀 | **保留**（标识符消毒，非语料数据） |
| 生成代码中 block_on 调用 | `tokio::task::block_in_place` + `Handle::block_on` | **保留**（bridge 机制） |
| `js/rust.js` 的 7 个 `@function` 块 | 宿主声明 | **保留在语料侧**（`decl_files` 指向它；该目录从不翻译） |

**已删除的配置段**（曾存在于早期设计中，代码从未实现或后来移除）：

| 段 | 状态 |
|----|------|
| `[naming]` | **已删除**。目录→前缀由 `[[corpus.kinds]] prefix` 承载；176 项 `file_name_map` 从未被消费（文件名消毒走 `sanitize` + hash 后缀，自动完成） |
| `[codegen]` | **已删除**。`manual_handlers` 白名单从未实现 |
| `[report]` | **已删除**。报告路径不是配置项 |
| `[bridge]` | **已删除**。桥接形态现由 pipeline 固定（纯 Rust 产物），无 `dispatch_mode` 之类开关 |
| `[runtime]` | **已删除**。`block_on` 策略固定在 bridge 里（tokio `block_in_place` + `Handle::block_on`），不做运行时抽象 |
| `[projection]` | **已并入 `[schema]`**（`root_type` 字段） |

**不适配置化的项**（翻译器自身逻辑，与项目无关）：

| 位置 | 内容 | 不配置原因 |
|------|------|-----------|
| `expr.rs` AST 遍历 | oxc AST 节点匹配与递归 | JS 语法标准映射 |
| `expr.rs` 类型推断 IR | `JsType` 类型系统 | 翻译器内部 IR |
| `gate.rs` G0–G8 本体 | Gate 检查算法 | 通用 JS 翻译约束 |
| `fn_stats::entry_gate_detail` | 文件级 gate 判定 | 通用机制 |

> AI生成
