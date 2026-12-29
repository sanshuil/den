# den

给 AI agent（Claude Code、Codex、Kiro、aider……）用的 **session 临时目录 + 删除守卫**。介绍页：<https://sanshuil.github.io/den/>

和 rtk 的路子一样：一个 Rust 单文件二进制，装进 agent 自己的 hook 或它启动的 shell，agent 本身一行都不用改。

解决三件事：

1. **临时文件乱**：每个 session 一个独立文件夹，`TMPDIR` 指过去。结束时报告这次在项目里新建了哪些文件，按 session 查看、清理、过期回收。
2. **删除要有强提示**：session 里的 `rm` / `rmdir` / `unlink` / `git clean` 都会先判断删的是什么，再按配置放行、进回收站、弹 macOS 系统对话框确认，或者直接拒绝。
3. **覆盖也能救回来**：session 开始时，给 git 救不回来的文件（未提交的改动、未跟踪文件、`.env` 这类被忽略的小文件）留一份快照。`mv`、`> file`、`sed -i` 这些不经过删除守卫的覆盖，用 `den restore --snapshot` 找回。

## 安装

```bash
curl -fsSL https://raw.githubusercontent.com/sanshuil/den/master/install.sh | sh
```

就这一条。它会下载 den、自动配置本机的 agent，最后打印一份检查结果，全是 `ok` 就装好了。新开的 agent session 立刻受保护，不用重启。

- **升级**：再跑一遍同一条命令。
- **卸载**：`den init --uninstall`，然后删掉 `den` 这个文件（`which den` 看位置）。
- **出问题**：`den doctor` 看哪一项是 `!!`，`den init` 修复。

macOS 直接下载编译好的通用二进制（Apple 芯片和 Intel 都能用），校验 sha256 后放到 `~/.local/bin`；其他系统需要先装 [Rust](https://rustup.rs)，脚本会用 cargo 现场编译。Linux 没有验证过：删除确认框只有 macOS 的实现，其他系统上需要确认的删除一律拒绝。

<details>
<summary>安装脚本改了本机哪些地方</summary>

脚本装好二进制后运行 `den init`。它先看本机有什么，再决定装哪些部分；要改的文件会先备份成 `.den-bak`。每一步都可以重复执行。

| 部分 | 改了哪里 | 什么时候装 |
|---|---|---|
| config | `~/.config/den/config.toml`：已有就保留 | 总是 |
| shims | `~/.den/shims/{rm,rmdir,unlink,git,mktemp}`，只在 den session 里生效 | 总是 |
| `claude` | `~/.claude/settings.json` 加三个 hook，已有的 hook 不动 | 装了 Claude Code |
| `shell` | `~/.zshenv`、`~/.zprofile` 末尾各加一行；不走 hook 的 agent（Alma、Antigravity CLI）靠它接入 | 有 zsh |
| `skill` | 给 agent 看的 `SKILL.md`：magpie 已接管时更新 magpie Library 里那份，否则写到 `~/.agents/skills/den`（没装 magpie 时再写一份到 `~/.claude/skills/den`） | 总是 |

</details>

<details>
<summary>其他装法和选项</summary>

```bash
# 安装脚本的选项
curl -fsSL https://raw.githubusercontent.com/sanshuil/den/master/install.sh | DEN_INSTALL_DIR=~/bin sh   # 换安装目录
curl -fsSL https://raw.githubusercontent.com/sanshuil/den/master/install.sh | DEN_NO_INIT=1 sh           # 只装二进制，不配置
curl -fsSL https://raw.githubusercontent.com/sanshuil/den/master/install.sh | DEN_VERSION=v0.1.0 sh      # 指定版本

# 从源码装
cargo install --git https://github.com/sanshuil/den && den init

# 只配置一部分
den init claude shell          # claude、shell、skill 任选
den init claude --project      # hook 只装到当前项目的 .claude/settings.local.json
den config --edit              # 用 $EDITOR 改配置，保存时校验
```

</details>

### Claude Code：hook

装好后照常敲 `claude`，每个 Claude Code session 会自动得到自己的 den 文件夹。den 用到三个 hook：

| hook | den 做什么 |
|---|---|
| SessionStart | 按 Claude 的 session_id 建好（或在 resume 时复用）session 文件夹并做快照，tmp 目录不在了就重建（重启后 `/tmp` 会被清空），通过 `CLAUDE_ENV_FILE` 把 `TMPDIR` 和 shim 的 PATH 注入给 Bash 工具，并在上下文里提醒模型临时文件放到 `$TMPDIR` |
| UserPromptSubmit | 记下新一轮回答开始，让弹窗里选的“本次回答内不再问”到此失效 |
| PreToolUse(Bash) | 记一次心跳（gc 据此判断 session 闲置了多久）；把 `/bin/rm`、`/usr/bin/git` 这类绝对路径改写成 `rm`/`git`，让 shim 能拦到；shim 看不到的删除（`find -delete`、`sudo rm`、`python os.remove`、`rsync --delete`、`git reset --hard`、`git checkout .`、`git restore`、`git stash drop`）交给 Claude Code 自己的确认框（`hook.opaque = "ask"`，也可以设成 deny） |
| SessionEnd | 统计这次在项目里新建的文件，关闭 session，打印总结，清掉过期的 session |

hook 内部出错时不会挡住 agent，真正的拦截靠 shim 来兜底，shim 一律按拒绝处理。

**环境没注入的 session**：装 hook 时已经在跑的 session 没经过 SessionStart，或者宿主不认 `CLAUDE_ENV_FILE`，这时 Bash 工具的 shell 里没有 shim。PreToolUse 发现 session 目录里没有 `env.injected` 标记，就在每条命令前加上 `. <session>/env.sh;`，shim 和 `TMPDIR` 按命令生效。

**和 rtk 一起用**：两个 PreToolUse hook 各自独立。两边同时改写一条命令时只有一个改写生效：rtk 会改写的命令（`git status`、`git checkout`、`find` 等）在上面这种 session 里拿不到 den 的环境前缀。拦截不受影响：rtk 不改写 `rm` 和 `git clean`，其余有破坏性的 git 命令由 hook 直接给出 ask，`rtk git checkout -- .` 这种写法也会被识别。受影响的只有这些命令里的 `$TMPDIR`。

**和 magpie 一起用**：magpie 的 Library 会把技能分发给它接管的每个 agent。`den init` 写的 skill（源文件在 `integrations/skill/den/`）告诉 agent 删除被拦了该怎么办、临时文件放哪、怎么恢复。交给 magpie 分发：

```bash
magpie library skill take-over den
magpie library skill agents den claude,codex,opencode    # 想给哪些 agent
```

接管之后，`den init` 会直接更新 magpie Library 里那份。

经 magpie 网关走的 Claude Code（终端、Orca）照常读 `~/.claude/settings.json`，hook 正常生效。magpie 自带的对话窗口用 `--setting-sources ""` 启动 Claude，不读用户的 hook，Bash 也是 magpie 自己的 MCP 工具，这类 session den 管不到。

### 统一入口：任何 agent，靠它启动的 shell 接入

den 的 session 由 `(agent, agent 自己的会话 id)` 确定。知道这两样的入口都会落到同一个 session：

| 入口 | 怎么拿到这两样 | 适用 |
|---|---|---|
| `den hook claude` | hook 的 JSON | Claude Code |
| `den attach`（shell 片段调用） | agent 给它的 shell 带的环境变量 | 不走 hook 的 agent：Alma 内置的 Bash、Antigravity CLI（`agy`）等 |
| `den run -- <agent>` | den 自己启动 agent | 其余 |

```bash
den init shell                 # 写 ~/.den/shell-init.sh，并在 ~/.zshenv、~/.zprofile 各加一行（den init 已包含）
den init shell --uninstall
```

片段只做几次 `[ -n "$VAR" ]`，认出 agent 才调用 den（实测每个 shell 多约 4ms），普通终端不受影响。认出之后这个 shell 拿到 session 的 `TMPDIR` 和 shim；它要执行的命令（`$ZSH_EXECUTION_STRING`）也会过一遍和 hook 相同的分析，shim 看不到的删除由 den 自己弹确认框，拒绝或超时则命令不执行（退出码 126）。

内置认识 `claude`（`$CLAUDE_CODE_SESSION_ID`，它的命令分析交给 hook，不重复问）、`alma`（`$ALMA_THREAD_ID`，一个对话一个 session）和 `agy`（Antigravity CLI，`$ANTIGRAVITY_ROOT_CONVERSATION_ID`，子 agent 和主对话共用一个 session）。加一个 agent 只要配置（`den config --edit` 保存后自动生效；手改的话重跑 `den init shell`）：

```toml
[agents.myagent]
key_env = "MYAGENT_SESSION_ID"   # 带着 agent 会话 id 的环境变量
pid_env = ""                     # agent 一个会话一个进程时，带它 pid 的变量
analyze = true                   # 是否分析命令
```

不知道 agent 进程的 session（Alma、`agy`）没有"结束"这一刻，`den ls` 里显示 active / idle，只按闲置时间回收。

**其他 agent**（Codex、aider、Kiro CLI……）如果它启动的 shell 里没有可识别的变量，用包装的方式：

```bash
den run -- codex
```

**手动把一个 shell 放进 session**：

```bash
eval "$(den env --name alma)"    # 当前 shell 进入一个新 session
den end <id>                     # 结束并出总结
```

## 日常命令

```bash
den ls                       # 所有 session：来源、状态、tmp 大小、新建文件数、回收数、拦截数
den show last                # 某个 session 的详情（id、id 前缀/后缀、last），末尾一行 git 摘要
den show last --git          # 这个 session 在 git 里做了什么：改动的文件、reflog、新 worktree、被拦的 git 命令
den restore path/to/file     # 从回收站恢复（找最近的那次）
den restore --session <id> --all
den restore --snapshot path/to/file [--force]   # 恢复成 session 开始时的样子
den clean <id> | --older 3d | --ended
den clean <id> | --older 3d | --ended  --blocked [--refused] [--dry-run]   # 补删当时被 den 拦下的文件
den gc
den check-delete <paths…>    # 只判断不删，输出 JSON
den forget last              # 清掉弹窗里记住的选择，重新开始问
den explain "<command>"      # 看 hook 会怎么处理一条命令
den claude-tmp [--dry-run|--clean] [--older 12h]   # Claude Code 自己的 /tmp/claude-<uid>
den worktree [--dry-run|--clean] [--older 2d] [--any] [--branches] [--repo P]   # agent 留下的 git worktree
den branch [--dry-run|--clean] [--older 3d] [--repo P] [--restore NAME]   # agent 留下的本地分支
```

## Claude Code 自己的临时目录

Claude Code 会往 `/tmp/claude-<uid>/<项目>/<session_id>/` 写后台任务输出，但从来不清理，GitHub 上有人因此把磁盘写满。den 会：

- 在 `den show` 和 SessionEnd 的总结里，列出这个 session 对应的 Claude 临时目录和占用大小
- 在 `den gc` 里删掉闲置超过 `claude_tmp.expire`（默认 3 天）的 session 子目录。是否闲置看里面最新文件的修改时间；还在运行的 session 永远不删
- 根目录下每个 Claude session 一份的 `cache-break-state-<session_id>.json`：session 没在运行、文件也闲置超过同一期限的，一起删掉
- 已经空了、并且闲置超过期限的项目目录（`-Users-…/`）一起删掉
- 根目录下其他散落的文件（agent 随手写的 `*.md` 等），以及 Claude 的其他内部文件（`bash-edit-diff/`、`bundled-skills/`、`fswatch-probe-*`），只在报告里列出来，不删
- 目录不存在，或者属主不是当前用户，就什么都不做

关掉：`[claude_tmp] clean = false`

## 一个 session 在 git 里做了什么

`den show <id> --git` 不靠记录命令，而是从 git 自己的记录里还原：

- **改动的文件**：和 session 开始时的 HEAD 比（开始时记下；更早的 session 从 reflog 推出来），列出状态和增删行数。开始前就有未提交改动的文件会标出来，它们开始时的样子在快照里
- **git 操作**：仓库 reflog 里落在 session 运行期间的条目：commit、checkout、reset、rebase、merge、amend、建分支、stash、push（远端跟踪分支的 `update by push`）、fetch。每条都带操作前后的提交，误操作了用左边那个 hash `git branch rescue <hash>` 就能找回
- **新建的 worktree**，以及被 den 拦下的 git 命令

reflog 不记录是谁做的：同一时间你自己或别的 agent 在同一仓库里的操作也会出现。同期有别的 den session 在这个仓库里时会提示。

## Agent 留下的 git worktree

并行跑的 agent 常常各开一个 `git worktree add`（Claude Code 的 `.claude/worktrees/` 也是），用完不删，目录和分支越积越多。`den worktree` 列出 den session 跑过的仓库里所有附加 worktree，`--clean` 只删同时满足下面几条的：

- **是 agent 建的**：建立时间落在这个仓库里某个 den session 的运行期间，或者路径在 `.claude/worktrees/`、`.codex/worktrees/`、`.cursor/worktrees/` 下。自己手建的不动，除非加 `--any`
- **闲置够久**：git 活动（HEAD、index、reflog）和目录修改时间都早于 `worktree.expire`（默认 7 天）
- **删了不丢东西**：没有未提交或未跟踪的改动；没有被忽略的*文件*（`.env` 之类，被忽略的目录如 `target/` 当构建产物不算）；HEAD 在某个分支、tag 或远端上；没有被 `git worktree lock`；没有还在运行的 den session 在里面

删除用普通的 `git worktree remove`，从不加 `--force`。分支默认保留，`--branches` 时用 `git branch -d`，没合并的分支 git 会拒绝。目录已经不在的 worktree 记录会被 prune。`den gc` 也会按同样条件清理（和 Claude 临时目录共用每小时一次的频率限制）。

关掉：`[worktree] clean = false`

## Agent 留下的本地分支

agent 喜欢一个任务开一个分支，改代码前再建个 `backup/…` 备份，用完很少删。`den branch` 列出 den session 跑过的仓库里的本地分支，`--clean` 只删同时满足下面几条的：

- **是 agent 建的**：分支 reflog 的第一条就是它的创建，且时间落在这个仓库某个 den session 运行期间。clone 下来的、session 之外建的都不动，没有 `--any`
- **删了不丢提交**：上面每个提交都已经在某个远端分支或默认分支（`origin/HEAD`，没有就本地 main/master）上。squash/rebase 合并后 hash 变了，认不出来，这种分支会保留
- **闲置够久**：最后一次 reflog 和提交时间都早于 `branch.expire`（默认 14 天）；没有在任何 worktree 里检出；不是默认分支

删之前确认分支还指向检查时的提交（`git update-ref -d <ref> <sha>`），并把分支名、提交、上游记进 `~/.den/branches.jsonl`，`den branch --restore <名字>` 可以原样建回来。

分支名对人有意义，所以 `den gc` 默认**不**清分支，要自动清理就打开 `[branch] clean = true`。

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
      snapshot/        session 开始时的快照：index（清单）、info.json、files/<相对路径>
      seen             心跳文件，修改时间 = 最后一次活动
  shims/               rm rmdir unlink git mktemp → den
```

## 快照：覆盖和改写的后悔药

删除守卫只看得到删除。`mv a b`、`> file`、`cp` 覆盖、`sed -i`、agent 自己的写文件工具同样会丢数据，而且规则永远补不全。所以 den 不去拦这些，而是在 session 开始时把**没有别的副本**的文件留一份：

| 留 | 不留 |
|---|---|
| 已跟踪但有未提交改动的文件 | 干净的已跟踪文件（git 里有） |
| 未跟踪文件 | 被忽略的目录（`node_modules`、`target` 这类构建产物） |
| 被忽略的单个文件，1M 以内（`.env`、本地配置） | 嵌套的 git 仓库 |

- 在 APFS 上是 clone（`clonefile`），不复制数据，文件被改之前不占空间；2000 个文件实测约半秒。不能 clone 的文件系统上做真实拷贝，总量不超过 `snapshot.copy_limit`。
- 文件数超过 `snapshot.max_files` 时先保未提交的改动，再保被忽略的小文件，最后才是未跟踪文件；`den show` 会标 partial。
- session 结束的总结和 `den show` 会列出快照里哪些文件被改了、哪些被删了。
- `den restore --snapshot <path>` 把文件恢复成 session 开始时的样子（默认取最近一个有这份文件的 session，`--session` 指定）。目标已存在时要加 `--force`，现有文件会留成 `<path>.den-replaced`。
- 快照目录权限是 0700，跟着 session 一起过期。
- 项目是 `$HOME` 或它的上级目录时不做快照。

快照的清单同时用来判断“这个文件是不是 session 之前就有的”，见下一节。

## 删除怎么判定

| 类别 | 含义 | 默认 |
|---|---|---|
| `own_tmp` | 本 session 的 tmp 目录里 | `allow` 真删 |
| `created` | 本 session 新建的（创建时间晚于 session 开始，且不在快照清单里） | `trash` 进回收站 |
| `existing` | session 开始前就有：被 git 跟踪、在快照清单里，或创建时间更早 | `confirm` 弹窗 |
| `outside` | 项目外、早就存在的文件 | `deny` 拒绝 |
| 保护路径 | `/`、`~`、项目根及其上级、任何 `.git`、den 自己的数据、`protected` 列表 | 永远拒绝 |

- 删目录（`-r`）按里面**最严格**的那个文件算。
- 一条命令影响超过 `bulk_threshold` 个文件，就升一级（allow→trash→confirm）。
- 弹窗默认按钮是 Block，超时也算 Block。点了 Allow，文件也是进回收站，不会直接删掉。
- 弹窗可以记住选择。如果删的全是本 session 新建的文件，只是因为数量超过 `bulk_threshold` 才弹窗，就会多一个 Remember... 按钮，点了再选多久：
  - This reply：到你发下一条消息为止（要有 UserPromptSubmit hook，目前只有 Claude Code；其他 agent 这里是 Just once）
  - 30 minutes
  - Whole session：到 session 结束

  期限内，直接位于同一目录下的新建文件再批量删就不问了，照样进回收站。换目录会重新问，session 之前就有的文件永远会问。`den show` 列出记住的目录，`den forget <id>` 清掉。
- 被拒绝时 agent 会收到一条提示：让用户自己删，或者把临时文件放到 `$TMPDIR`。
- 被拦下的删除可以事后补做：`den clean <id> --blocked`（也支持 `--older 3d`、`--ended`），session 本身保留。
  - 每次都弹窗确认，agent 自己运行也绕不过去；`--dry-run` 只列出来。
  - 跳过：受保护的路径、任何 session 的项目目录、拦下之后又有改动的。弹窗问过而没批准的要加 `--refused`。
  - 文件进一条新 session 记录的回收站，保留期从补删时重新算，用输出里的 `den restore --session … --all` 找回。
  - 只能找到还没过期的 session：记录闲置超过 `session.expire`（默认 7 天）就被 gc 删了，想查更早的要调大它。
- den 内部出任何错，一律按拒绝处理，绝不会退回去直接执行真的 `rm`。
- 不在 session 里时，shim 完全透明。

## 配置

全局：`~/.config/den/config.toml`（可以用 `DEN_CONFIG` 改路径），项目里的 `.den.toml` 只能把 `[delete]` 和 `[hook]` 调得更严（动作只升不降：allow < trash < confirm < deny，`bulk_threshold` 取小的，`protected` 合并）；放宽的项和其它段都被忽略。这个文件在 agent 能写的目录里，所以不能拿它关掉守卫。

```toml
[tmp]
root = "/tmp/den"     # "" = 放在 session 文件夹里
expire = "3d"         # 闲置这么久，删掉 session 的 tmp 目录

[session]
expire = "7d"         # 闲置这么久，删掉整个 session（回收站、快照、日志）

[snapshot]
enabled = true
max_files = 2000
copy_limit = "200M"   # 不能 clone 时真实拷贝的总量上限

[delete]
own_tmp  = "allow"     # allow | trash | confirm | deny
created  = "trash"
existing = "confirm"
outside  = "deny"
bulk_threshold = 20
confirm_timeout = "60s"
protected = ["~", "/", "~/Desktop", "~/Documents", "~/Downloads", "~/project", "~/Project", "~/.ssh", "~/.config"]
```

环境变量：`DEN_HOME`（默认 `~/.den`），`DEN_CONFIRM=no`（不弹窗，直接拒绝，给无界面的机器用）。

## 过期回收

`den gc`（session 开始和结束时也会自动跑）分两段，都按**最后一次活动**算闲置时间，而不是按开始时间：

1. 闲置超过 `tmp.expire`：只删 tmp 目录。回收站、快照、日志还在，`den restore` 照常可用。
2. 闲置超过 `session.expire`：删掉整个 session。

还在运行的 session 永远不动。“在运行”要求记录的 pid 还活着，并且进程启动时间和记录的一致（防 pid 被别的进程复用）。就算 pid 判断错了，只要 agent 还在调用工具，心跳就会让它保持不过期。被清掉 tmp 的 session 再 resume 时，tmp 目录会重建。

## 代码结构

四层，上层只能用下层（`tests/layers.rs` 检查）：

| 层 | 目录 | 负责 |
|---|---|---|
| Session Manager | `src/session/` | session 记录、临时目录、生命周期、gc、并发 session 查询 |
| File Recovery | `src/recovery/` | 快照、回收站、`den restore` |
| File Guard | `src/guard/` | 删除分级、shim、命令静态分析、删除日志 |
| 接入与命令 | `src/agent/` | `den run`/`env`、Claude Code hook、shell 接入、`den init`/`doctor`、`ls`/`show` |

`config.rs`、`util.rs` 在最底下，谁都能用。

## 局限

- shim 只拦得到通过 PATH 调用的删除命令。装了 hook 的 agent 会补上绝对路径和常见的脚本删除写法，但用正则识别总会有漏网的，比如把 base64 编码过的脚本交给解释器去跑。
- den 防的是失手，不是存心绕过。装了 hook 时，改 `DEN_*` 变量的命令（`DEN_SESSION= rm …`、`env -u DEN_SESSION …`、`unset DEN_…`）会先问你；但单独一句 `export PATH=…` 把 shim 挪走不会被拦，没装 hook 的 agent 也没有这层检查。
- `created` 靠文件的创建时间（birthtime）加快照清单判断。session 期间你自己手动新建的文件也会被算成本 session 产生的（进回收站，可恢复）。同一项目里另有 den session 在跑时，那段时间新建的文件分不清是谁的，按“原本就有”处理，删除先问你。
- 快照只在 session 开始时做一次，救回来的是那一刻的内容；复制时文件还在被写的，会重试，一直在变的不保存（`den show` 里会列出数量）；session 期间新建又被覆盖的文件不在里面。快照清单被 `max_files` 截断时，清单外的文件退回只按创建时间判断。
- `git clean -i`（交互模式）在 session 里直接拒绝。
- macOS 自带的 `mktemp` 不读 `TMPDIR`，所以 den 也接管了 `mktemp`，自动补上 `-p $TMPDIR`。

## 后续

- 更多 agent 的 hook 适配：Codex、Kiro、Cursor、Gemini CLI
- 确认交给 agent 自己的权限提示（现在是 macOS 弹窗，SSH/远程环境下只能超时拒绝）
- `--strict`：底层套 nono / sandbox-runtime，让已有文件在系统层面就不可删
