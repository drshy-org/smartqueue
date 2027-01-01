<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/logo-dark.svg">
    <img src="docs/images/logo-light.svg" width="104" alt="SmartQueue 标志">
  </picture>
</p>

<h1 align="center">SmartQueue</h1>

<p align="center">
  <b>吃内存的任务，Mac 装得下几个就同时跑几个，其余的排队。</b><br>
  一个小巧的任务队列：你和脚本用命令行提交，AI agent 通过 MCP 直接提交。
</p>

<p align="center">
  <a href="#试一下">试一下</a> ·
  <a href="#给-ai-agent-用mcp">给 AI agent 用（MCP）</a> ·
  <a href="#它怎么工作">它怎么工作</a> ·
  <a href="#自己定排队策略">排队策略</a> ·
  <a href="#设置">设置</a> ·
  <a href="#功能">功能</a> ·
  <a href="#实测数据">实测数据</a> ·
  <a href="docs/guide.md">使用说明（英文）</a> ·
  <a href="README.md">English</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/hero-dark.zh-CN.svg">
  <img src="docs/images/hero-light.zh-CN.svg" width="100%" alt="左边：四个吃内存的任务同时开跑，加上系统和其他应用，比 Mac 的内存多要 9 GB。右边用 SmartQueue：两个在跑，两个排队，内存一够就自动开始。同时显示 CPU 和 GPU 的实时负载。">
</picture>

<p align="center">
  12 个测试任务，一个一个跑要 100 秒，用 SmartQueue 只要 <b>30 秒</b>。我们故意把 SmartQueue 强行结束 78 次，<b>2,783 个任务一个没丢</b>。<br>
  <a href="#实测数据">怎么测的</a>
</p>

## 试一下

在吃内存的命令前面加上 `smartqueue submit`，并说明三件事：最高会用到多少内存（`--mem`，单位 GB）、能不能中途停掉再从头重跑（`--can-stop`）、用不用 GPU（`--gpu`）。

```console
$ smartqueue submit --mem 6  --can-stop yes --gpu no -- ./build.sh
…
$ smartqueue submit --mem 30 --can-stop yes --gpu no -- ./test.sh
…
$ smartqueue list
job 2: running
  has run for 4 s, uses 705 MB of 6.0 GB
  command: ./build.sh
job 3: queued (waiting to start: 3.1 GB of memory are missing)
  has waited for 4 s
  command: ./test.sh
…
```

程序的输出是英文。上面的意思是：任务 2 正在跑；任务 3 在排队，还差 3.1 GB 内存。`submit` 会立刻返回；`smartqueue wait 2` 等任务 2 跑完，并返回它的退出码；`smartqueue logs 2` 看输出的最后几行，以及完整输出在哪里。

**安装**需要 Apple 芯片的 Mac，macOS 14 或更新（在 macOS 15、26、27 上测过）。用 [Homebrew](https://brew.sh)：

```sh
brew install drshy-org/tap/smartqueue
smartqueue setup      # 现在就启动，以后每次登录也自动启动
```

或者用一条命令，它会先核对下载的文件，再放进 `~/.local/bin`：

```sh
curl -fsSL https://github.com/drshy-org/smartqueue/releases/latest/download/install.sh | sh
~/.local/bin/smartqueue setup
```

也可以用 Rust 1.89 或更新的版本自己编译：`cargo install smartqueue`，然后运行 `smartqueue setup`。

或者自己编译，需要 [Rust](https://rustup.rs) 1.89 或更新，以及 Xcode 命令行工具：

```sh
git clone https://github.com/drshy-org/smartqueue
cd smartqueue
cargo build --release
mkdir -p ~/.local/bin
install target/release/smartqueue ~/.local/bin/
~/.local/bin/smartqueue setup
```

如果终端找不到 `smartqueue`，就把 `~/.local/bin` 加进 `PATH`。任务第一次读“文稿”这类文件夹时，macOS 会问一次是否允许 smartqueue 访问，每次更新后会再问一次。

`smartqueue uninstall` 会先列出要删的东西，问过你再删，包括你的设置和任务的输出。详见[安装和卸载（英文）](docs/install.md)。

## 给 AI agent 用（MCP）

agent 可以自己提交吃内存的任务。SmartQueue 也是一个 MCP 服务器，凡是支持 MCP 的 agent 或应用，都能和你用同一个队列。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/agents-dark.zh-CN.svg">
  <img src="docs/images/agents-light.zh-CN.svg" width="100%" alt="AI agent 通过 MCP 提交一个任务，写明要 12 GB 内存。马上得到回答：任务 7 在排队，还差 7.8 GB。装得下了它就自动开始。agent 等任务 7 跑完，得知它成功了，并拿到输出的最后几行。">
</picture>

把下面这段加进 agent 的 MCP 设置，路径里换成你自己的用户名：

```json
{
  "mcpServers": {
    "smartqueue": {
      "command": "/Users/me/.smartqueue/smartqueue",
      "args": ["mcp"]
    }
  }
}
```

agent 会得到八个工具：`submit`、`wait`、`status`、`list`、`logs`、`cancel`、`retry` 和 `machine`。服务器还会告诉它哪些命令该排队、怎么用；带同一个 `request_id` 的请求发两遍，也只跑一次。

只连接你信任的程序：能提交任务的程序，就能以你的权限运行任何命令，不受它自己的沙盒限制。详见[设置和权限（英文）](docs/guide.md#programs-that-speak-mcp)。

## 它怎么工作

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/what-it-looks-at-dark.zh-CN.svg">
  <img src="docs/images/what-it-looks-at-light.zh-CN.svg" width="100%" alt="它看哪些数据。内存和 GPU 份额决定谁能开始。整台 Mac 的 CPU 和 GPU 负载会实时显示，并写进每个任务的记录。">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/how-it-works-dark.zh-CN.svg">
  <img src="docs/images/how-it-works-light.zh-CN.svg" width="100%" alt="装得下的任务马上跑，装不下的排队，等内存空出来再开始。如果内存还是用光了，才会从你允许停的任务里停掉最不重要的一个，之后再重跑。">
</picture>

被停掉的任务会从头重跑。用 GPU 的任务默认不会这样被停，除非你在设置里允许。详见[具体规则（英文）](docs/how-it-decides.md)。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/structure-dark.zh-CN.svg">
  <img src="docs/images/structure-light.zh-CN.svg" width="100%" alt="你、脚本和 AI agent 把任务交给同一个调度程序。它查看还空着多少内存，决定谁跑、谁等，每一步都先写进硬盘，并给每个任务配一个监控进程。">
</picture>

## 自己定排队策略

谁先跑，由你决定。在 `~/.smartqueue/config.toml` 里挑选或组合内置的规则就行，不用写代码。

任务有多重要，提交时用 `--level` 写明：`urgent`、`high`、`normal` 或 `low`，不写就是 `normal`。从同一个文件夹提交的任务，算同一个项目。同样五个任务，换三种策略：

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/strategy-dark.zh-CN.svg">
  <img src="docs/images/strategy-light.zh-CN.svg" width="100%" alt="同样五个在排队的任务，换三种策略。先看优先级，再让各个项目轮流：报告、网站 1、App、网站 2、网站 3。先看优先级，再先来先跑：报告、网站 1、网站 2、网站 3、App。各个项目轮流：网站 1、App、报告、网站 2、网站 3。">
</picture>

`order = []` 就是单纯的先来先跑。完整的例子：

```toml
# 重要的先跑，优先级相同的，各个项目轮流
order = ["level", "turns"]

# 大任务等满 10 分钟，或者有 3 个后来的任务插到它前面，就开始给它留位置
big_job_wait = "10m"
big_job_passes = 3

# 下面两段要放在文件最后

# 这个项目的任务，优先级都调高一级
[folder_level]
"/Users/me/website" = "raise"

# 你自己加的限制：带 `--share license=1` 的任务，最多同时跑两个
[shares]
license = 2
```

运行 `smartqueue reload` 就生效。只想调高任务 7 的优先级，就运行 `smartqueue level 7 high`。

不管用哪种策略，安全检查都一直开着：内存真的空出来，任务才会开始；提交时写了 `--can-stop no` 的任务，绝不会为了省内存被停掉。详见[全部规则（英文）](docs/how-it-decides.md#who-starts-and-when)。

## 设置

不改设置也能用。想改的话，编辑 `~/.smartqueue/config.toml`，每一项都有英文说明，改完运行 `smartqueue reload`。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/settings-dark.zh-CN.svg">
  <img src="docs/images/settings-light.zh-CN.svg" width="100%" alt="主要的设置，以及它们管哪一段。排队：big_job_wait 和 folder_level。内存：reserve 和 gpu_slots。跑完的任务：log_keep 和 keep_days。">
</picture>

```toml
# 给你平时用的应用多留一点内存
reserve = "25%"

# 跑完的任务，输出保留一周
log_keep = "7d"
```

`smartqueue settings` 会列出现在生效的每一项设置，并注明它是默认值，还是你在文件里写的。

还可以设置 GPU 任务合计最多用多少内存、一个任务被停几次以后就放弃，等等。如果写错了，`reload` 会指出是哪一行，并继续用原来的设置。详见[全部设置（英文）](docs/guide.md#settings)。

## 功能

<table>
  <tr>
    <td width="50%" valign="top"><b>给其他应用留出内存</b><br>浏览器和其他应用占用的内存也算在内。要能留出 15% 的空闲内存，新任务才会开始。</td>
    <td width="50%" valign="top"><b>告诉你任务为什么在等</b><br>它会写明还差多少内存，而不只是一句“排队中”。</td>
  </tr>
  <tr>
    <td valign="top"><b>GPU 任务可以一起跑</b><br>默认同时跑 2 个。如果每个任务都写明只占一小份 GPU，最多能同时跑 4 个。它们合计能用的内存也有上限。</td>
    <td valign="top"><b>大任务也轮得到</b><br>小任务可以先跑。但大任务等满 15 分钟，或者已经有 5 个后来的任务插到它前面，就开始给它留位置。优先级更高的任务还是可以先跑。</td>
  </tr>
  <tr>
    <td valign="top"><b>任务自己跑，不靠调度程序撑着</b><br>随时可以更新或重启调度程序，正在跑的任务不受影响，它会按记录接着管。</td>
    <td valign="top"><b>不碰别的程序</b><br>它只会停掉能确认是由它的任务启动的程序。<a href="bench/README.md#three-hours-of-small-jobs">怎么核对的（英文）</a></td>
  </tr>
  <tr>
    <td valign="top"><b>排队策略自己定</b><br>重要的先跑、各个项目轮流，或者先来先跑，<a href="#自己定排队策略">由你选</a>，不用写代码。</td>
    <td valign="top"><b>显示 Mac 有多忙</b><br>随时能看 CPU 和 GPU 的负载；每个任务的记录里，也有它跑的时候的负载。</td>
  </tr>
  <tr>
    <td valign="top"><b>人、脚本和 AI agent 都能用</b><br>人用命令行，脚本加 <code>--json</code>，AI agent 走 <a href="#给-ai-agent-用mcp">MCP</a>。</td>
    <td valign="top"><b>小巧</b><br>只有一个程序，空闲时约占 5 MB 内存，不改别的程序的设置。</td>
  </tr>
</table>

## 实测数据

| 测试 | 结果 |
|---|---|
| 三个真实的 GPU 任务，从一个一个跑，改成一起跑 | **173 秒 → 70 秒** |
| 另外两个真实的 GPU 任务，从一个一个跑，改成一起跑 | **49 秒 → 35 秒** |
| 12 个测试任务，从一个一个跑，改成一次全交给它 | **100 秒 → 30 秒** |
| 三小时内跑 2,783 个任务，期间故意把 SmartQueue 强行结束 78 次 | **一个没丢**，也没有误跑两遍的 |
| 空闲半小时 | 占 **4.9 MB** 内存，用掉 28 毫秒处理器时间 |
| 自动测试 | **703 条全部通过** |

2026 年 12 月在一台 64 GB 的 Mac 上测的，用的是发布前的版本。真实任务一起跑和单独跑，输出完全一样；它们“一个一个跑”的时间，是按单独跑的时间算出来的。12 个测试任务反映的是少等内存省下的时间：它们只占内存，不做计算，内存大小都缩小到十六分之一。[全部数据，以及怎么自己重测（英文）](bench/README.md)

## 文档（英文）

[使用说明](docs/guide.md) · [安装和卸载](docs/install.md) · [谁先跑、停掉谁、绝不碰什么](docs/how-it-decides.md) · [怎么测的](docs/testing.md)

由 [@skyve2012](https://github.com/skyve2012) 创建和维护。
