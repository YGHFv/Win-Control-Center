# Win Control Center

一个极致精美、仿 Windows 11 系统风格的任务栏快速控制中心。

## ✨ 特性

- **即时访问**：点击托盘图标，自动识别左、右、上、下任务栏，在所在屏幕工作区内弹出控制面板；支持不同 DPI 和长列表滚动。
- **极致美学**：完美复刻 Windows 11 “亚克力”透明效果与设计语言。
- **全方位控制**：
  - **屏幕亮度**：每台显示器独立调节，图标编号对应 Windows 显示器编号，悬停查看名称。支持 DDC/CI 外接屏与原生 WMI 内置屏，拖动即时更新，亮度读数统一只显示数字；自动更新连接状态，不支持调节的屏幕显示“不可调”。
  - **系统音量**：主音量与麦克风音量实时控制。
  - **应用混音器**：独立调整每个应用程序的音量。
  - **快速静音**：点击应用图标即可瞬间静音。
  - **鼠标灵敏度**：快速调整系统鼠标移动速度。
- **生产力优化**：
  - **DPI 自适应**：在高 DPI 屏幕上自动保持物理尺寸对齐，绝无模糊与重影。
  - **开机自启**：支持配置开机自动启动。
  - **单实例运行**：同一 Windows 会话内重复打开会立即退出新进程，不会重复创建托盘图标；正常退出或异常结束后可再次启动。
  - **可选快捷键**：右键托盘 → 快捷键，可选择组合并手动勾选启用。默认 `Ctrl+X` 且禁用，保存组合不会自动启用。`Ctrl+X` 通常用于剪切，可改用 `Ctrl+Alt+X`；取消勾选即释放快捷键。
  - **极其轻量**：基于 Rust (Tauri) 开发，内存占用极低。

## 🚀 快速下载

请前往 [Releases](https://github.com/YGHFv/Win-Control-Center/releases) 页面下载最新的 `.exe` 或 `.msi` 安装包。

## 🛠️ 技术栈

- **后端**: Rust (Tauri v2)
- **前端**: Svelte 5 + Vanilla CSS
- **底层**: Windows COM API (windows-rs), Winreg

## 🏗️ 开发者编译

需要 Node.js 22.17+（CI 使用 Node 22）、Rust stable 和 Windows MSVC 构建工具。

```bash
# 安装依赖
npm ci

# 运行开发预览
npm run tauri dev

# 构建生产包
npm run tauri build
```

提交前运行 `npm run check`、`npm test`、`npm run build`，以及 `cargo test --locked --manifest-path src-tauri/Cargo.toml`。Windows CI 同时检查 Clippy 与 Rust 格式，发布依赖检查通过。

`.svelte-kit/` 和 `build/` 是生成目录，不提交到 Git。通过 Tauri CLI 构建以确保前端产物与 Rust 命令一致。SvelteKit 配置现位于 `vite.config.js`。

任务栏位置在每次打开面板/菜单时重新读取，无需手动选择方向。使用第三方任务栏修改工具、自动隐藏、多显示器混合缩放时，建议验证弹窗是否完整位于对应屏幕；工作区高度不足时面板可滚动。
