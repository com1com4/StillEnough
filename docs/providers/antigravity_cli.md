# Antigravity · agy CLI

更新：2026-12-09。实验性；通过用户显式授权的官方 `agy` CLI（`agy usage --json`）只读查询当前登录账号各模型分组的 5 小时与周剩余额度。

## 连接与发现

先在本机安装并登录 Antigravity 及官方 `agy` CLI，在 PowerShell 运行 `agy usage --json` 确认可用。在应用内添加 `Antigravity · agy CLI` → 授权调用官方 `agy` CLI → 测试读取 → 核对额度后启用保存。本应用不读取、复制或改写 Antigravity 登录文件，不要求输入任何 Token。

可执行文件发现顺序：

1. 读取进程 `PATH` 以及 Windows 用户/系统注册表 `Path`（排除开发工作区与本应用自身目录）。
2. 补充检查 Windows 默认官方安装目录 `%LOCALAPPDATA%\agy\bin`。
3. 仅执行原生可执行文件 `agy.exe`，不执行 shell shim。

授权后查询直接执行 `agy usage --json`（30 秒超时、纯 `CREATE_NO_WINDOW` 隐藏控制台窗口、传入 `AGY_CLI_DISABLE_AUTO_UPDATE=true` 禁止查询期间触发后台自动更新子进程、输出上限 128 KiB）并缓存已验证路径；仅在查询失败且疑似同名不兼容程序时才按需回退执行 `agy usage --help`（单次 3 秒超时）鉴别兼容性。原始 stderr 与非白名单错误文本不透传前端、日志或导出包。

## 查询与字段映射

- 命令：`agy usage --json`
- 校验 `status == "SUCCESS"` 与 `command.name == "usage"`，读取 `command.data.groups[].buckets[]`。
- `remaining_fraction` 为 0–1 之间的**剩余比例**，换算为 `remainingPercent = remaining_fraction * 100`。缺失、非数字、负数或大于 1 均视为 `schema_changed`，不补零或补满额。
- `reset_time` 为可选 RFC3339 时间；缺失、为 `null` 或为空字符串时保持无重置时间，不推测；格式非法时报 `schema_changed`。
- `groups` 或全部 `buckets` 为空时报 `agy_quota_unavailable`，不作为读取成功。
- 常见分组名称缩短为 `Gemini`（`Gemini Models`）与 `Claude / GPT`（`Claude and GPT models`），未知分组保留原名；窗口按 `5h` / `weekly` / `monthly` / `<N>h` 映射并优先将短周期窗口排在前面。

CLI 沿用自身网络与登录环境，不支持应用显式直连或自定义代理覆盖（账号网络设置使用跟随系统）。默认登录来源不具备多账号隔离，切换登录后请重新测试。

## 合成 Fixture 与验证

- 合成脱敏 fixture：`fixtures/providers/antigravity-cli.json`（仅用于自动化测试）。
- 本机实测范围（2026-12-09）：Windows 本机已安装 `agy.exe` 1.5.27，真实只读命令 `agy usage --json` 返回 `Gemini Models`（weekly / 5h）与 `Claude and GPT models`（weekly / 5h）共 4 个窗口。
- 未验证项：不同订阅等级、额度耗尽（0%）与限流时的真实 CLI 输出、未登录状态下的真实退出码与错误文本、Windows 主窗口/浮窗完整添加与定时刷新交互。
