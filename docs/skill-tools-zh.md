# Skill 依赖工具

在「Skills → 依赖工具」添加 Skill 使用的命令行工具。工具是可添加、编辑、移除的本机记录，不需要给每个工具改代码。

记录可以关联一个或多个已安装的 Skill，也可以独立使用。Skill 的「检查更新」更新指令文件；「依赖工具」管理实际执行的程序，两者分别更新。

## 支持的更新方式

| 安装方式   | 最新版本来源                                  | 安装 / 更新                                         |
| ---------- | --------------------------------------------- | --------------------------------------------------- |
| npm        | npm 的 `latest`                               | npm 全局安装；已有安装锁定到所属 prefix，保留原路径 |
| Homebrew   | `brew info --json=v2`                         | Formula 的 `brew install` / `brew upgrade`          |
| pipx       | PyPI                                          | `pipx install --force`                              |
| uv         | PyPI                                          | `uv tool install --upgrade`                         |
| 自更新命令 | 可选 GitHub `owner/repository` 的最新 Release | 执行用户配置的程序和参数                            |

例如 agent-desktop、agent-browser 等通过 npm 分发原生二进制的工具，都可以填写自己的 npm 包名管理。Python 工具可选 pipx 或 uv。独立二进制需要工具本身提供自更新命令；本功能不推断下载地址、不替换任意归档文件，也不负责操作系统运行库和驱动。Homebrew Cask、pip 虚拟环境、WSL 工具不在这些安装方式内。

## agent-desktop 示例

- 显示名称：`agent-desktop`
- 命令名：`agent-desktop`，多份安装时使用正在调用的绝对路径
- 安装 / 更新方式：npm
- 软件包：`agent-desktop`
- 版本参数：`--version`
- 关联 Skill：勾选 `agent-desktop`

需要执行安装脚本的 npm 包会放行该包自己的脚本；依赖包还需要运行安装脚本时，可填写额外的 npm 包名。agent-desktop 的安装脚本负责准备平台二进制及辅助程序，更新后会实际运行版本命令验证。

参数每行一个，带空格的参数直接写在一行，无需 shell 引号。包管理器路径选填；本机有多套 Node、Python 或包管理器时，可填写需要使用的完整路径。

## 生命周期

保存、列出记录不会运行工具或执行安装。点击「检查版本」才运行版本命令；安装 / 更新前显示确认，完成后重新检查可执行文件。命令失败、超时、二进制无法运行或仍落后于已查到的最新版，都会显示错误。

「移除管理」只删除工具记录，二进制和 Skill 都保留。以后需要时可重新添加。

「卸载软件」会先显示目标路径、实际卸载命令和关联 Skill。确认后核对安装来源，调用包管理器并验证所选安装已移除；保留工具记录和 Skill 文件，之后可重新安装。npm 使用原安装 prefix，pipx / uv 校验其环境凭据，Homebrew 校验 Formula 所属路径；来源不匹配时会报错。独立工具需在编辑窗口填写卸载程序和参数。共用该二进制的 Skill / MCP 将无法调用这份安装。

本机记录存放在 CC Switch 数据目录的 `skill-tools.json`，不随 Skill 仓库导入，也不从 Skill 文本自动执行命令。
