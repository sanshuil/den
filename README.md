# den

给 AI agent（Claude Code、Codex、Kiro、aider……）用的 **session 临时目录 + 删除守卫**。

和 rtk 的路子一样：一个 Rust 单文件二进制，包在 agent 外面跑，agent 本身一行都不用改。

解决两件事：

1. **临时文件乱**：每个 session 一个独立文件夹，`TMPDIR` 指过去。结束时报告这次在项目里新建了哪些文件，按 session 查看、清理、过期回收。
2. **删除要有强提示**：session 里的 `rm` / `rmdir` / `unlink` / `git clean` 都会先判断删的是什么，再按配置放行、进回收站、弹 macOS 系统对话框确认，或者直接拒绝。

## 安装

```bash
cargo install --path .
den init        # 写默认配置 ~/.config/den/config.toml，装 shim 到 ~/.den/shims
```

## 用法

```bash
den run -- claude            # 任何命令都行：codex / kiro-cli chat / aider …
den ls                       # 所有 session：状态、tmp 大小、新建文件数、回收、拦截
den show last                # 某个 session 的详情（id、id 前缀/后缀、last）
den restore path/to/file     # 从回收站恢复（找最近一次）
den restore --session <id> --all
den clean <id> | --older 3d | --ended
den gc                       # 清掉过期的 session（每次 den run 也会顺手跑）
den check-delete <paths…>    # 只判断不删，输出 JSON；给 agent hook 用，exit 0=放行 2=不放行
```

session 结束时会打印：

```
den: session 20261215-000941-claude-5c4d ended (12m) · tmp 3.2M · 4 new file(s) in project · 1 trashed · 2 blocked
  + notes_v2.md
  + test_tmp.py
den: details: den show 20261215-000941-claude-5c4d
```

## 每个 session 一个文件夹

```
~/.den/
  sessions/
    20261215-000941-claude-5c4d/
      meta.json        命令、项目、开始/结束时间、退出码
      tmp/             这个 session 的 TMPDIR / TMP / TEMP
      trash/abs/...    被"删掉"的文件，保留原始绝对路径结构
      trash.jsonl      回收记录
      deletes.log      每一次删除判定（jsonl）
      created.txt      session 期间项目里新建的文件
  shims/               rm rmdir unlink git mktemp → den
```

## 删除怎么判定

| 类别 | 含义 | 默认 |
|---|---|---|
| `own_tmp` | 本 session 的 tmp 目录里 | `allow` 真删 |
| `created` | 本 session 新建的（看文件创建时间） | `trash` 进回收站 |
| `existing` | session 开始前就有，或被 git 跟踪 | `confirm` 弹窗 |
| `outside` | 项目外、早就存在的文件 | `deny` 拒绝 |
| 保护路径 | `/`、`~`、项目根及其上级、任何 `.git`、den 自己的数据、`protected` 列表 | 永远拒绝 |

- 删目录（`-r`）按里面**最严格**的那个文件算。
- 一条命令影响超过 `bulk_threshold` 个文件，就升一级（allow→trash→confirm）。
- 弹窗默认按钮是 Block，超时也算 Block。点了 Allow，文件也是进回收站，不会直接删掉。
- 被拒绝时 agent 会收到一条提示：让用户自己删，或者把临时文件放到 `$TMPDIR`。
- den 内部出任何错，一律按拒绝处理，绝不会退回去直接执行真的 `rm`。
- 不在 session 里时，shim 完全透明。

## 配置

全局：`~/.config/den/config.toml`（可以用 `DEN_CONFIG` 改路径），项目里的 `.den.toml` 覆盖同名项。

```toml
[tmp]
expire = "3d"

[delete]
own_tmp  = "allow"     # allow | trash | confirm | deny
created  = "trash"
existing = "confirm"
outside  = "deny"
bulk_threshold = 20
confirm_timeout = "60s"
protected = ["~", "/", "~/Desktop", "~/Documents", "~/Downloads", "~/project", "~/Project", "~/.ssh", "~/.config"]
```

环境变量：`DEN_HOME`（默认 `~/.den`），`DEN_CONFIRM=yes|no`（跳过弹窗，用于 CI/测试）。

## 局限

- 只拦截通过 PATH 调用的 shell 删除命令。写绝对路径的 `/bin/rm`、Python 的 `os.remove`、agent 自带的删除工具都会绕过它。
- `created` 靠文件的创建时间（birthtime）判断。session 期间你自己手动新建的文件，也会被算成 session 产生的。
- macOS 自带的 `mktemp` 不读 `TMPDIR`，所以 den 也接管了 `mktemp`，自动补上 `-p $TMPDIR`。

## 后续

- agent hook 适配：在 Claude Code / Kiro 的 PreToolUse 里调用 `den check-delete`，规则和 shim 共用一份。
- `--strict`：底层套 nono / sandbox-runtime，让已有文件在系统层面就不可删。
