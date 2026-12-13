# domi-cli

将 `geosite.dat` 域名规则转换为 sing-box JSON 规则集的命令行工具。

## 构建

需要 Rust 1.88+ 与 `protoc`：

```bash
cargo build --release
```

## 快速开始

```bash
# 运行配置中的所有 entry
domi-cli --config config.toml

# 仅运行指定 entry（自动解析其传递依赖）
domi-cli --config config.toml --entry cn

# 预览规则统计，不写入输出文件
domi-cli --config config.toml --dry-run

# 跳过下载，仅使用本地文件
domi-cli --config config.toml --no-download

# 查看 geosite 文件中的可用分组与属性标签
domi-cli list-bases geosite.dat --filter geo --count
domi-cli list-attrs geosite.dat
```

## 配置项说明

所有规则转换均通过 TOML 配置文件定义，完整示例见 [config.example.toml](config.example.toml)。

### `[__config__]`（全局默认配置，可选）

| 选项 | 类型 | 作用与意义 |
| :--- | :--- | :--- |
| `version` | `u8` | 输出的 sing-box 规则集源码格式版本，取值 `1`–`5`，默认 `2` |
| `url` | `string` | 默认的 `geosite.dat` 下载地址 |
| `input` | `string` | 默认的本地 `geosite.dat` 文件路径 |

### `[<entry>]`（规则条目配置）

每个非 `[__config__]` 的表即为一个独立任务，表名为条目名称：

| 选项 | 类型 | 作用与意义 |
| :--- | :--- | :--- |
| `bases` | `string[]` | 要从 `geosite.dat` 中提取的分组名列表（若已配置 `depends` 则可省略） |
| `depends` | `string[]` | 依赖的其他条目名称列表，先合并它们的规则再并入当前条目 |
| `attr_filters` | `string[]` | 属性过滤条件，支持 `has:<tag>`（必须包含）与 `lacks:<tag>`（必须排除） |
| `output` | `string` | 输出的 JSON 文件路径，默认 `<entry>.json`（与 `internal = true` 互斥） |
| `internal` | `bool` | 标记为内部中间条目，不生成输出文件，仅供其他条目通过 `depends` 引用，默认 `false` |
| `url` | `string` | 为当前条目单独指定下载源，覆盖全局 `url` |
| `input` | `string` | 为当前条目单独指定本地文件路径，覆盖全局 `input` |

## 完整文档

关于配置继承与校验规则、依赖链与聚合写法、下载策略（`--download`）、缓存机制以及全部 CLI 参数的详细说明，请参阅 [docs/USAGE.md](docs/USAGE.md)。

## 致谢

灵感与核心规则处理来自 [chise0713/domi](https://github.com/chise0713/domi)。
