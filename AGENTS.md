# 仓库工作约定

## 项目目标

开发 Windows 优先的多 AI 套餐/额度管理器。阅读 README.md、docs/PRODUCT.md、docs/ARCHITECTURE.md、docs/PROVIDERS.md、TASKS.md 后开始工作。默认用简体中文沟通与编写文档；代码标识符使用英文。

## 工作方式

- 按 TASKS.md 阶段推进，每阶段做出可运行结果；任务状态记录实际证据，不把计划写成完成。
- 已明确的技术选择直接执行，普通实现细节自行决定；不得自行增加云服务、付费依赖、自动续费、自动模型路由或浏览器凭据提取。
- 保护已有文件和未提交改动。禁止为了初始化而覆盖现有工程；非空目录先检查现状。
- 缺少平台账号或接口证据时记录 blocker，继续完成不依赖账号的工程任务；只向用户索取确实必要的信息，不索取聊天中的完整 Token。
- 使用 PowerShell 兼容的 Windows 命令，不能要求用户依赖 bash 才能启动。
- 初始化时确定并记录 Node、pnpm、Rust 版本，提交 pnpm-lock.yaml、Cargo.lock；不要复制未经验证的“最新版本号”。

## 架构与质量

- TypeScript strict；UI 不直连厂商接口、不读凭据、不直接访问 SQLite。
- Rust 统一处理 Provider、凭据、网络、调度、持久化；主窗口和浮窗共享一个后台状态。
- Provider 通过统一接口注册，禁止业务页面散落 provider_id 分支。
- 使用 SQLite 迁移；UI 不依赖原始厂商 JSON。
- 禁止把缺失额度显示为 0%、100% 或不限量。未知、过期、无权限、接口变化必须有明确状态。
- 订阅额度、API 钱包余额、本地 token 统计属于不同指标，禁止互相冒充。
- 不从本地 Token 数推算“官方剩余额度”，除非厂商公开了可验证的换算规则，并明确标为估算。
- 应用仅提供账号连接与查询结果，不提供演示模式或示例账号；不得回退到模拟值。解析测试中的脱敏或合成 fixture 仅用于自动化测试，不进入应用数据。
- 凭据不得进入日志、fixture、截图、SQLite、前端状态、Git 或导出包；本地 CLI 凭据读取由用户在 UI 启用。
- 不改写其他 CLI 的认证文件，不抢占其 OAuth refresh token；失效时引导重新登录。
- 新适配器必须具备来源说明、脱敏 fixture、解析测试、真实账号验证记录；未实测标“实验性/待验证”。

## 验证与交付

优先测试额度语义、重置边界、限流、过期状态、告警去重、迁移与凭据泄露风险。UI 样式微调不要求堆砌测试。

每阶段报告：已实现内容、运行方法、实际执行的检查、未验证部分和下一步。不能把前端浏览器预览通过说成 Windows 桌面测试通过。无法运行 Windows 时提交待实测清单。

预期工程建立后提供：pnpm dev、pnpm tauri dev、pnpm build、pnpm test、pnpm lint、pnpm typecheck，以及 cargo fmt/check/clippy/test 对应验证方式。初始化前这些命令尚不存在。

发布 GitHub Release 时，本机未安装 `gh` CLI，不要提示用户手动到网页创建；直接通过 PowerShell 调用 `git credential fill` 获取 GitHub 凭据（仅在进程内存中使用，严禁打印或落盘）并调用 GitHub REST API 创建对应 tag 的 Release（正文取 `docs/releases/v<version>.md`），同时上传 `output/release/v<version>/StillEnough-v<version>-windows-x64.zip` 与 `output/release/v<version>/SHA256SUMS.txt`。
