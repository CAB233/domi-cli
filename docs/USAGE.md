# domi-cli 完整使用文档

本文档详细介绍 `domi-cli` 的配置文件规则、依赖编排机制、CLI 参数、下载缓存策略以及辅助子命令用法。

---

## 一、配置文件详解

配置文件采用 TOML 格式，由一个可选的全局段 `[__config__]` 和若干规则条目段 `[<entry>]` 组成。未知字段会被严格拒绝，避免拼写错误被静默忽略。

### 完整示例

```toml
[__config__]
url = "https://github.com/v2fly/domain-list-community/releases/latest/download/dlc.dat"
input = "dlc.dat"
version = 2

["geolocation-!cn"]
bases = ["geolocation-!cn"]
attr_filters = ["lacks:cn", "lacks:ads"]
internal = true

["microsoft@cn"]
bases = ["microsoft"]
attr_filters = ["has:cn"]
internal = true

# 带自身 bases 的合并条目
["another-!cn"]
depends = ["geolocation-!cn", "microsoft@cn"]
bases = ["google"]
output = "out/geolocation-!cn.json"

# 纯聚合条目（可省略 bases 与 input）
[combined]
depends = ["geolocation-!cn", "microsoft@cn"]
output = "out/combined.json"

# 使用不同的本地数据源（不继承全局 url）
[ai]
input = "geosite.dat"
bases = ["anthropic", "xai"]
```

### 字段继承与校验规则

1. **数据源（`url` 与 `input`）解析规则**：
   - 条目未设置 `url` 和 `input`：同时继承 `[__config__]` 的 `url` 与 `input`。
   - 条目仅设置 `input`（未设置 `url`）：**不会继承全局 `url`**，直接读取该本地文件、不触发下载（避免用全局 `url` 覆盖另一个本地源）。
   - 条目仅设置 `url`（未设置 `input`）：继承全局 `input` 作为保存/读取路径并启用下载。
   - 条目同时设置 `url` 和 `input`：完全使用条目自身配置并启用下载。
   - 省略 `[__config__]` 时，各条目可独立配置各自的 `input`（和可选 `url`）。
   - 若同一次运行中不同条目为同一个 `input` 路径配置了不同的 `url`，程序会直接报错防止互相覆盖。

2. **`bases`、`depends` 与 `attr_filters` 校验**：
   - 每个条目至少需要配置 `bases` 或 `depends` 之一。
   - 纯聚合条目（只配置 `depends`、省略 `bases`）不需要 `input`，也不会触发下载或读取 `geosite.dat`。
   - `attr_filters` 仅作用于当前条目的 `bases`，不会再次过滤来自 `depends` 的规则；因此未配置 `bases` 时不可配置 `attr_filters`。
   - `bases` 匹配分组名时大小写不敏感。

3. **`output` 与 `internal` 校验**：
   - `internal = true` 与 `output` 不能同时指定。
   - 非 `internal` 条目省略 `output` 时，默认输出到当前工作目录下的 `<entry>.json`。
   - 输出路径的父目录若不存在会自动创建，写入采用同目录临时文件 + 原子重命名，避免写入中断导致规则文件损坏。

4. **`version` 取值范围**：
   - `version` 须在 `1`–`5` 之间，未设置时默认 `2`。

---

## 二、依赖链与执行顺序

- `depends` 支持多个上游条目（数组形式），自动去重并保持首次出现顺序。
- 执行前会对依赖图做拓扑排序，确保所有上游条目先于下游执行。
- 若存在缺失依赖、自环或循环依赖，程序会在执行前报错并打印完整环路径（如 `Circular dependency detected: a -> b -> c -> a`）。
- 合并结果会通过 `domi` 去重并清理已被更宽泛 `domain_suffix` 覆盖的冗余子域规则，输出到单个 sing-box headless rule 中。

### `--entry` 选择性执行行为

使用 `--entry`（可重复多次）指定部分条目时：

```bash
domi-cli --config config.toml --entry "another-!cn"
domi-cli --config config.toml --entry private --entry ai
```

- 程序会自动递归拉取指定条目的全部传递依赖并按拓扑顺序计算。
- **只有命令行显式请求的非 `internal` 条目才会写入输出文件**；被自动拉取的上游依赖仅在内存中参与合并，不会意外覆写无关的 JSON 文件。

---

## 三、属性过滤语法

`attr_filters` 中的每一项均为 `<type>:<attr>` 格式，多条规则之间为**逻辑与（AND）**关系：

- `has:<attr>`：域名必须带有指定属性标签（例如 `has:cn`）。
- `lacks:<attr>`：域名不能带有指定属性标签（例如 `lacks:ads`）。

可配合 `list-attrs` 子命令查看 `geosite.dat` 中包含哪些可用属性标签。

---

## 四、CLI 参数与下载策略

### 主命令参数

```text
domi-cli [OPTIONS] [COMMAND]
```

| 参数 | 说明 |
| :--- | :--- |
| `--config <PATH>` | 指定 TOML 配置文件路径 |
| `--entry <NAME>` | 仅运行指定条目，可重复传入多次 |
| `--download <POLICY>` | 控制已配置 `url` 的下载策略：`always`（默认）、`missing`、`never` |
| `--no-download` | 跳过所有下载，仅读取本地文件（`--download never` 的快捷方式，与 `--download` 互斥） |
| `--dry-run` | 完整校验配置并计算规则统计摘要，但不写入任何输出 JSON 文件 |
| `-q, --quiet` | 静默输出，不打印构建摘要 |
| `-h, --help` | 显示帮助信息 |
| `-V, --version` | 显示版本号 |

### 下载策略与单次运行缓存

- **`--download always`（默认）**：已配置 `url` 的源在单次运行内下载一次。
- **`--download missing`**：仅当本地 `input` 文件不存在时才下载；若本地已存在则直接复用。
- **`--download never` / `--no-download`**：完全跳过网络请求，直接读取本地 `input`。
- **进程内缓存**：同一次运行中，多个条目共享相同 `(url, input)` 时仅下载一次、共享相同 `input` 时仅解码一次 protobuf。
- HTTP 下载内置 60 秒超时，并采用临时文件 + 原子重命名落盘。

### 构建摘要输出

默认情况下，每个生成的规则集会打印一行规则计数摘要：

```text
[ok] another-!cn -> geolocation-!cn.json (total: 22438 (suffix: 22004, domain: 280, keyword: 0, regex: 154))
```

启用 `--dry-run` 时前缀变为 `[dry-run]`，且不写文件；启用 `-q` / `--quiet` 可完全关闭摘要输出。

---

## 五、辅助子命令

### `list-attrs`：查看属性标签

列出 `geosite.dat` 中去重并排序后的所有属性标签：

```bash
domi-cli list-attrs path/to/geosite.dat
```

### `list-bases`：查看分组名称

列出 `geosite.dat` 中所有可用的分组（base）名称：

```bash
# 列出全部分组
domi-cli list-bases path/to/geosite.dat

# 按子串模糊筛选（不区分大小写）并附带域名数量（制表符分隔）
domi-cli list-bases path/to/geosite.dat --filter geolocation --count
```
