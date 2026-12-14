# den

给 AI agent（Claude Code、Codex、Kiro、aider……）用的 **session 临时目录 + 删除守卫**。

和 rtk 的路子一样：一个 Rust 单文件二进制，通过 `den init --agent claude` 装进 agent 自己的 hook，agent 本身一行都不用改。没有 hook 的 agent 用 `den run -- <agent>` 包一层。

解决两件事：

1. **临时文件乱**：每个 session 一个独立文件夹，`TMPDIR` 指过去。结束时报告这次在项目里新建了哪些文件，按 session 查看、清理、过期回收。
2. **删除要有强提示**：session 里的 `rm` / `rmdir` / `unlink` / `git clean` 都会先判断删的是什么，再按配置放行、进回收站、弹 macOS 系统对话框确认，或者直接拒绝。

## 接入方式（和 rtk 一样，装进 agent 的 hook）

```bash
cargo install --path .
den init --agent claude        # 写进 ~/.claude/settings.json（会先备份），--project 只装到当前项目
```

装好后照常敲 `claude`，每个 Claude Code session 会自动得到自己的 den 文件夹。den 用到三个 hook：

| hook | den 做什么 |
|---|---|
| SessionStart | 按 Claude 的 session_id 建好（或在 resume 时复用）session 文件夹，通过 `CLAUDE_ENV_FILE` 把 `TMPDIR` 和 shim 的 PATH 注入给 Bash 工具，并在上下文里提醒模型临时文件放到 `$TMPDIR` |
| PreToolUse(Bash) | 把 `/bin/rm`、`/usr/bin/git` 这类绝对路径改写成 `rm`/`git`，让 shim 能拦到；shim 看不到的删除（`find -delete`、`sudo rm`、`python os.remove`、`rsync --delete`、`git reset --hard`、`git checkout .`、`git restore`、`git stash drop`）交给 Claude Code 自己的确认框（`hook.opaque = "ask"`，也可以设成 deny） |
| SessionEnd | 统计这次在项目里新建的文件，关闭 session，打印总结，清掉过期的 session |

hook 内部出错时不会挡住 agent，真正的拦截靠 shim 来兜底，shim 一律按拒绝处理。和 rtk 一起用也没问题，两个 PreToolUse hook 各自独立。

卸载：`den init --agent claude --uninstall`

**其他 agent**（Codex、aider、Kiro CLI……）暂时没有 hook 适配，先用包装的方式：

```bash
den run -- codex
```

**由别的程序启动的 agent**（比如 Alma 内置的 coder）：

```bash
eval "$(den env --name alma)"    # 当前 shell 进入一个新 session
den end <id>                     # 结束并出总结
```

## 日常命令

```bash
den ls                       # 所有 session：来源、状态、tmp 大小、新建文件数、回收数、拦截数
den show last                # 某个 session 的详情（id、id 前缀/后缀、last）
den restore path/to/file     # 从回收站恢复（找最近的那次）
den restore --session <id> --all
den clean <id> | --older 3d | --ended
den gc
den check-delete <paths…>    # 只判断不删，输出 JSON
den explain "<command>"      # 看 hook 会怎么处理一条命令
den claude-tmp [--dry-run|--clean] [--older 12h]   # Claude Code 自己的 /tmp/claude-<uid>
```

## Claude Code 自己的临时目录

Claude Code 会往 `/tmp/claude-<uid>/<项目>/<session_id>/` 写后台任务输出，但从来不清理，GitHub 上有人因此把磁盘写满。den 会：

- 在 `den show` 和 SessionEnd 的总结里，列出这个 session 对应的 Claude 临时目录和占用大小
- 在 `den gc` 里删掉闲置超过 `claude_tmp.expire`（默认 3 天）的 session 子目录。是否闲置看里面最新文件的修改时间；还在运行的 session 永远不删
- 根目录下散落的文件，以及 Claude 自己的内部文件（`bash-edit-diff/`、`cache-break-state-*`、`fswatch-probe-*`），只在报告里列出来，不删
- 目录不存在，或者属主不是当前用户，就什么都不做

关掉：`[claude_tmp] clean = false`

## 命令解析（参考 dcg）

PreToolUse 不是对整条命令跑正则，而是先把命令解析一遍，只检查真正会被执行的部分：

1. **快速过滤**：命令里没有 rm、git、find、python、`<<`、`$(` 这类关键字，就直接放行，耗时约 2ms
2. **词法分析**：识别引号、转义、注释、`; && || | &`、重定向、heredoc / here-string、`$(…)` 和反引号
3. **剥掉包装层**：去掉环境变量赋值和 `env`、`command`、`nohup`、`time`、`nice`、`timeout`、`sudo`/`doas` 这些前缀，再看真正执行的是什么命令；同时记下是否用了 sudo、是否改了 PATH（这两种情况下 shim 拦不到）
4. **规则先查白名单再查黑名单**：比如 `git checkout -b` 放行，`git checkout -- .` 才拦；`git restore --staged` 放行，加了 `--worktree` 就拦；`git push --force-with-lease` 放行
5. **递归**：进入 `bash -c`、`eval`、`$(…)`、反引号、喂给 shell 的 heredoc、`xargs <cmd>`，最多 4 层
6. **内联脚本**：`python -c`、`node -e`、`perl -e`、`ruby -e`、`php -r`、`osascript -e`，以及 `python3 - <<PY` 这种 heredoc，只查原生删除 API（`shutil.rmtree`、`os.remove`、`fs.rmSync`、`FileUtils.rm_rf` 等），先去掉注释再查。用 `os.system("rm …")` 或 `subprocess` 调 rm 的会走 PATH，交给 shim 处理
7. **兜底**：遇到没闭合的引号或 heredoc，或者命令超过 64KB，就退回粗粒度正则

所以 `echo "git reset --hard"`、`git commit -m '…find -delete…'`、写进文件的 heredoc 都不会误报。

和 dcg 的区别：`rm`、`git clean` 这些走 PATH 的删除 den 不在 hook 里拦，而是交给 shim，因为 shim 知道这个文件是不是本 session 创建的。hook 只管 shim 看不到的那部分，所以规则集比 dcg 小得多。想要更全的（数据库、k8s、云资源这些包），可以和 dcg 一起装。

## 每个 session 一个文件夹

```
~/.den/
  sessions/
    20261215-000941-claude-5c4d/
      meta.json        命令、项目、开始/结束时间、退出码
      tmp -> /tmp/den/<id>   这个 session 的 TMPDIR（软链，实际在 /tmp 下，tmp.root 可改）
      trash/abs/...    被"删掉"的文件，保留原始绝对路径结构
      trash.jsonl      回收记录
      deletes.log      每一次删除判定（jsonl）
      created.txt      session 期间项目里新建的文件
      env.sh           进入这个 session 的 export 语句（hook 用）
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
root = "/tmp/den"     # "" = 放在 session 文件夹里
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

- shim 只拦得到通过 PATH 调用的删除命令。装了 hook 的 agent 会补上绝对路径和常见的脚本删除写法，但用正则识别总会有漏网的，比如把 base64 编码过的脚本交给解释器去跑。
- `created` 靠文件的创建时间（birthtime）判断。session 期间你自己手动新建的文件，也会被算成 session 产生的。
- macOS 自带的 `mktemp` 不读 `TMPDIR`，所以 den 也接管了 `mktemp`，自动补上 `-p $TMPDIR`。

## 后续

- 更多 agent 的 hook 适配：Codex、Kiro、Cursor、Gemini CLI
- `--strict`：底层套 nono / sandbox-runtime，让已有文件在系统层面就不可删
