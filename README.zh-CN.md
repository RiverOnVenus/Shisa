<div align="center">

<img src="data/icons/shisa.svg" width="96" height="96" alt="Shisa 图标">

# Shisa

### KDE Plasma 6（Wayland）上的应用锁

借出已解锁的桌面前，收起受保护窗口，恢复窗口或启动受保护应用时要求输入单独的应用锁密码。可选扩展提供文件夹保护、最近文件控制和剪贴板清理。

[![Test](https://github.com/RiverOnVenus/Shisa/actions/workflows/test.yml/badge.svg)](https://github.com/RiverOnVenus/Shisa/actions/workflows/test.yml)
[![Release](https://img.shields.io/github/v/release/RiverOnVenus/Shisa?label=release&color=111111)](https://github.com/RiverOnVenus/Shisa/releases)
[![License](https://img.shields.io/badge/license-GPL--3.0--or--later-111111)](LICENSE)

[English](README.md) · 简体中文

<br>

<img src="docs/images/settings-zh.png" width="900" alt="Shisa 设置：受保护应用列表和认证开关">

</div>

## 适合谁

Shisa 适合把已解锁的桌面短时间借给小孩、家人或朋友。它只挡住顺手翻看，挡不住存心绕过的人。它不是屏幕锁，也不是用户隔离工具。离开电脑时请用屏幕锁，需要隔离数据时请用不同的系统账号。

## 快速开始

**安装。** 从 [GitHub Releases](https://github.com/RiverOnVenus/Shisa/releases) 下载对应发行版的包，在 Arch Linux 上从 AUR 安装 `shisa`，或在本地[构建测试包](docs/packaging.md#build-a-local-test-package)。

```sh
# Arch Linux（AUR）
paru -S shisa

# Arch Linux（发行包）
sudo pacman -U ./shisa-<version>-1-x86_64.pkg.tar.zst

# Fedora
sudo dnf install ./shisa-<version>-1.x86_64.rpm

# Debian 或 Ubuntu
sudo apt install ./shisa_<version>-1_amd64.deb
```

**设置应用锁密码并启动服务。** `shisad.service` 会自动启动 `shisa-folders.service`。

```sh
sudo passwd shisa-lock
sudo systemctl enable --now shisad.service
systemctl --user daemon-reload
systemctl --user enable --now shisa-agent.service
```

<sub>应用锁密码属于 `shisa-lock` 账号，和登录密码分开。升级后重启 `shisad.service` 和用户服务 `shisa-agent.service`，再重新打开 Shisa 设置。在终端运行 `shisa doctor` 可以检查守护进程、会话代理、密码和配置。Fedora 和 Debian 包由 CI 构建，暂无真机 KDE 验收。</sub>

**保护应用。** 打开 **Shisa 设置**，给每个需要保护的应用开启「启动时要求认证」。

**可选扩展。** 在 **Shisa 设置 → 扩展** 中，还可以保护文件夹、停止记录最近文件和最近位置，以及锁定时清理剪贴板。

**借出桌面前**，右键点击托盘图标，选择「锁定受保护应用」，使用文件夹保护时菜单显示「锁定应用和文件夹」。Shisa 会收起受保护的窗口、撤销启动凭证，并锁定已登记的文件夹。如果所有受保护应用都未开启通知隐藏，确认通知可能建议用勿扰减少弹窗。如果只有部分应用开启，提示会说明这些应用在勿扰期间收到的新通知仍会出现在通知历史中。

**拿回桌面后**，如果受保护应用的托盘图标能打开它的窗口，直接点应用自己的图标即可。出现提示时输入应用锁密码，窗口就会切到前台。也可以从 Shisa 托盘图标打开「恢复窗口」并选择应用。窗口会带着原来的状态和未保存的内容一起回来。

## 功能

### 启动保护

从应用菜单、终端、文件关联或 D-Bus 激活启动受保护应用时，会要求输入应用锁密码。Flatpak 和 Portable 应用会按沙盒实际启动的程序解析，规则会跟着应用走。认证通过后，应用按原来的参数、环境和终端继续启动。

### 锁定与恢复

「锁定受保护应用」会收起所有受保护窗口，进程继续运行，同时撤销启动凭证。可在终端运行 `shisa lock`，或在 **KDE 系统设置 → 快捷键** 中直接搜索 **Shisa**，为「锁定受保护应用」绑定快捷键（安装包已在 `/usr/share/kglobalaccel/` 预注册该动作且不预设默认键位，首次安装后若未立即出现可重新登录会话）。恢复时会保留未保存的内容。恢复面板会把一个窗口切到前台，必要时取消一个主窗口的最小化。

受保护应用关掉最后一个窗口后会失去窗口权限。免密时长内重新打开会沿用现有凭证。凭证过期或手动锁定后，从应用自己的托盘图标或恢复面板打开窗口时会要求输入应用锁密码。

### 失焦后隐藏

默认关闭。开启「失焦后隐藏」后，受保护窗口在失去焦点时收起，但保留启动凭证，所以在免密时长内可以免密恢复。免密时长默认 5 分钟。

### 隐藏通知

默认关闭。每个应用的「隐藏通知」有三档：不隐藏、随窗口、始终。随窗口会在窗口被隐藏时隐藏该应用的通知弹窗、通知历史和任务管理器图标上的未读角标，窗口恢复后再显示。始终会在窗口可见时也保持隐藏。这个功能使用 Plasma 的按应用通知设置，Arch 上需要可选的 `kconfig` 包（Fedora 为 `kf6-kconfig`，Debian 为 `libkf6config-bin`），只对 Plasma 能识别出来源应用的通知生效。

### 播放静音

默认开启。受保护应用的窗口被锁定时，会话代理会在 PipeWire（含 `pipewire-pulse`）上静音该应用的播放流，窗口恢复后还原原有静音状态。原生 PulseAudio 下会回退到 `pactl`，但加载了 `module-stream-restore` 时跳过。启动代理前设置环境变量 `SHISA_PAUSE_MEDIA=1` 还可同时暂停匹配的 MPRIS 播放器（恢复窗口后保持暂停）。匹配规则和状态细节见[播放静音说明](docs/subsystems/window-management.md#hiding-playback)。

### 托盘状态

托盘图标是圆环包着锁孔，圆环表示状态：

|                                   图标                                    | 颜色     | 状态                                           |
| :-----------------------------------------------------------------------: | -------- | ---------------------------------------------- |
|   <img src="docs/images/tray-ready.svg" width="24" height="24" alt="">    | 绿色     | 没有隐藏窗口，也没有免密时长内的应用           |
|   <img src="docs/images/tray-locked.svg" width="24" height="24" alt="">   | 蓝色     | 有隐藏窗口，且没有免密时长内的应用             |
| <img src="docs/images/tray-restorable.svg" width="24" height="24" alt=""> | 琥珀色   | 至少有一个受保护应用可免密启动或还原           |
|   <img src="docs/images/tray-mixed.svg" width="24" height="24" alt="">    | 蓝加琥珀 | 两种情况同时存在，两段弧长按各自应用数的比例分 |
|  <img src="docs/images/tray-offline.svg" width="24" height="24" alt="">   | 红色     | shisad 离线                                    |

## 扩展

以下可选功能位于 **Shisa 设置 → 扩展**。

### 文件夹保护

文件夹保护需要包含 `shisa-folders` 的版本。每个账号最多可登记 64 个互不包含的文件夹，支持 ext4、Btrfs、XFS 和 F2FS。请选择自己主目录 `/home/<用户名>` 下或自有挂载点内的子目录。从主目录或挂载点到目标文件夹的各级目录都必须归自己所有，路径中不能有符号链接，也不能跨越挂载点。主目录本身、挂载点根目录和挂载点无法登记。

```sh
shisa folder protect "$HOME/Videos/Private"
shisa folder list
shisa folder unlock "$HOME/Videos/Private"
shisa folder lock "$HOME/Videos/Private"
shisa folder unprotect "$HOME/Videos/Private"
```

添加后立即锁定。添加、解锁和取消保护每次都需要应用锁密码。锁定尚未保护的文件夹会先用同样的认证完成添加。解锁会保留登记，取消保护会移除登记并保留原文件。除右键「Shisa」菜单（锁定文件夹、解锁文件夹、取消文件夹保护）、设置窗口和命令行外，在 Dolphin 中直接打开（如双击）已锁定的文件夹也会弹出认证框，认证通过后自动刷新显示内容。`shisa lock` 会锁定全部已登记的文件夹。开启「锁屏时收回认证」后，锁屏也会锁定这些文件夹。应用的免密时长对文件夹无效。

Shisa 通过绑定挂载覆盖原路径，锁定时无需读取或加密文件。已打开的文件和缓存的预览仍可能可见，使用独立私有挂载命名空间的应用也可能保留访问权限。托盘圆环只显示应用和窗口状态。借出桌面前，可在「文件夹保护」或 `shisa folder list` 中检查锁定状态。路径不可用时，恢复原目录后重试锁定。若要保护替换后的目录，先取消原登记，再重新添加。

### 最近文件和最近位置

开启「最近文件和最近位置」后，KDE 和 GTK 应用不再记录最近打开的文件和位置。已有记录和应用自己的列表不受影响。关闭开关会恢复相关配置字段，保留之后的用户修改和其他设置。Shisa 在 `$XDG_STATE_HOME/shisa/recent-files` 中保留首次改动前的配置文件快照用于手动恢复。修改 KDE 设置时会重启 `plasma-kactivitymanagerd.service`。

### 锁定时清理剪贴板

默认关闭。开启后，全局锁定会通过 `org.kde.klipper` 清空当前剪贴板和 Klipper 历史，避免刚复制的验证码或链接还留在粘贴菜单里。它只在 Plasma 的 Klipper 运行时生效。锁定单个应用不会清理剪贴板。

### 文件改动

修改用户配置的功能，包括隐藏通知和最近文件和最近位置，会列在「文件改动」中。「撤销改动」会关闭这些功能，并恢复 Shisa 仍管理的配置字段，保留之后的无关修改。

## 命令行用法

运行 `shisa -h` 查看命令列表：

```text
用法：
  shisa status             查看受保护的应用和认证状态
  shisa doctor             检查服务、密码和配置，并给出修复命令
  shisa report [-o <path>]  收集脱敏后的诊断信息、日志和最近启动记录
  shisa lock [<app-id>]    收回全部或一个应用的认证
  shisa unlock <app-id>    现在认证一个应用，免密时长内启动不再询问
  shisa protect <app-id>   保护一个应用（需要应用锁密码）
  shisa unprotect <app-id> 取消保护
  shisa resolve <app-id>   查看 desktop 文件解析出的启动入口
  shisa folder list        查看文件夹保护状态
  shisa folder protect|lock|unlock|unprotect <路径>  保护、锁定、解锁或取消保护，锁定未登记的文件夹会先保护

app-id 是 desktop 文件名去掉 .desktop，例如 org.kde.dolphin。
用 shisa status 或设置窗口查看受保护的应用。
```

## 保护范围

Shisa 不修改桌面入口、应用二进制、进程和应用数据。它的边界：

- 复制出来的二进制、直接调用沙盒运行时，或解析器读不到的配置，可以绕过启动保护。
- 应用数据不加密。同一账号下的程序仍可读取这些数据，也可能干扰窗口隐藏。
- 剪贴板清理只覆盖 Klipper，其他剪贴板管理器不会处理。
- 「最近文件和最近位置」只停止 KDE 和 GTK 记录新的最近项。已有记录、应用私有列表和同账号修改配置文件不在覆盖范围内。
- 应用的「隐藏通知」为不隐藏时，通知照常弹出，通知历史也照常能打开。设为随窗口或始终后，勿扰期间收到的通知仍会进入通知历史。
- 播放静音在匹配到音频流后生效，短促提示音可能先响一下。原生 PulseAudio 加载了 `module-stream-restore` 或缺少 `pw-dump`、`pw-cli`、`pactl` 工具时不会改动播放流。Plasma 音量面板仍可能显示被静音的流名称。

完整清单见[威胁模型](docs/architecture.md#threat-model)。

## 卸载

停止服务前，先在 **Shisa 设置 → 扩展 → 文件夹保护** 中逐个选择「取消保护」，再到 **扩展 → 文件改动** 点击「撤销改动」，恢复 Shisa 修改的通知和最近文件设置。服务正常停止时会卸载覆盖目录。若 `/var/lib/shisa-folders` 中仍有登记，服务下次启动时会再次尝试锁定这些路径。

先停服务，再用包管理器卸载：

```sh
systemctl --user disable --now shisa-agent.service
sudo systemctl disable --now shisad.service

# Arch Linux
sudo pacman -Rns shisa

# Fedora
sudo dnf remove shisa

# Debian 或 Ubuntu
sudo apt purge shisa
```

包会留下 `/etc/shisa`、`/var/lib/shisa-folders`、`shisa-lock` 账号和用户状态。请仅在停止服务且确认已无覆盖挂载后删除 `/var/lib/shisa-folders`（异常停止后仍有残留挂载时，见[手动恢复](docs/subsystems/folder-protection.md#manual-recovery)）：

```sh
sudo rm -rf /etc/shisa
sudo rm -rf /var/lib/shisa-folders
sudo userdel shisa-lock
rm -rf ~/.config/shisa
rm -rf ~/.local/state/shisa
```

`/etc/shisa` 是 shisad 的 root 策略目录，`/var/lib/shisa-folders` 存放文件夹保护登记和覆盖目录，`shisa-lock` 是 polkit 认证账号。三者都在运行期创建，不归包管理器管，所以卸载后仍然存在。

## 开发

运行 `cargo test --workspace --locked` 检查 Rust 工作区，其中包含 GPUI 设置程序。在仓库根目录运行 `cargo build --release --locked -p shisa-settings` 构建设置程序，生成的可执行文件为 `target/release/shisa-settings`。

## 文档

|                                               |                          |
| :-------------------------------------------- | :----------------------- |
| [开发文档](docs/README.md)                    | 架构、开发规范和测试     |
| [打包指南](docs/packaging.md)                 | 各发行版的构建与升级验证 |
| [威胁模型](docs/architecture.md#threat-model) | Shisa 覆盖和不覆盖的情况 |

## 许可证

Copyright (C) 2026 RiverOnVenus。

[GPL-3.0-or-later](LICENSE)
