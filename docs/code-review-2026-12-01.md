# 代码检查记录：2026-12-01

> 后续修复已实施。以下正文保留检查时的基线与原始行号，当前状态及验收范围见 [修复记录](fixes-2026-12-01.md)。

检查基线：`69a3c6b`，项目版本 `1.5.3`。本次检查覆盖全部业务源码、配置、锁文件和发布工作流，没有修改业务代码或依赖。

结论：前端能够构建，Rust 现有测试通过，但存在原生接口字符串边界、多进程音频控制、异步状态覆盖、错误反馈和窗口交互方面的问题。建议先修复正确性与稳定性，再拆分模块和优化资源占用。

## 项目结构

| 模块 | 职责 | 当前情况 |
| --- | --- | --- |
| `src/routes/+page.svelte`，1408 行 | 主面板、托盘菜单、IPC、轮询、交互和样式 | 两个窗口的页面逻辑集中在同一个组件 |
| `src-tauri/src/lib.rs`，1248 行 | IPC、窗口与托盘、主题、注册表设置 | 原生菜单与 WebView 菜单并存，状态和操作逻辑重复 |
| `src-tauri/src/audio.rs`，786 行 | COM 工作线程、音频会话、图标、设备切换 | 读操作有结果通道，写操作普遍不返回执行结果 |
| `src-tauri/src/display.rs`，401 行 | 显示器识别、DDC、缓存、亮度串行化 | 有输入校验、物理句柄 RAII 和纯逻辑测试 |
| `src-tauri/src/display/wmi.rs`，254 行 | WMI 名称和亮度读写 | COM/VARIANT 有 RAII，枚举有单次超时 |
| `src-tauri/src/input.rs` | 鼠标速度 | Windows API 错误被忽略 |
| `.github/workflows/release.yml` | Windows 打包发布 | 仅发布流程，没有 PR 检查流程 |

亮度模块已有的资源释放、写入合并、异步读取防覆盖措施可以作为音频模块重构的参考。

## 检查结果

| 检查 | 结果 |
| --- | --- |
| `npm run check` | 通过：0 errors、6 warnings，均为点击元素的无障碍问题 |
| `npm run build` | 通过，有相同的无障碍警告 |
| `cargo test --locked --manifest-path src-tauri/Cargo.toml` | 2 passed、0 failed、1 ignored；忽略项是硬件亮度测试 |
| `cargo clippy --locked --all-targets --manifest-path src-tauri/Cargo.toml -- -D warnings` | 失败：5 项 lint，不是常规编译失败 |
| `cargo fmt --manifest-path src-tauri/Cargo.toml -- --check` | 失败：格式差异 |
| `npm audit --json` | 11 个受影响包：8 high、2 moderate、1 low |
| 原页面脚本 + Node VM + 模拟 IPC | 复现旧请求覆盖新交互、不同应用写入被共享防抖取消、关闭全部控件后仍轮询 |
| 长路径缓冲区边界检查 | 确认 260 个 UTF-16 单元被填满后不含结尾 NUL |

环境：Node `24.12.0`，Rust `1.92.0`。Cargo 不在当前 PATH，使用本机已有的 `C:/Users/YGHF/.cargo/bin/cargo.exe` 执行。CI 使用 Node 22，建议本地与 CI 统一受支持版本。

没有进行托盘 GUI 实机操作、混合 DPI 多屏测试或真实音量/亮度写入，也没有构建安装包。没有安装或运行 cargo-audit，因此不将本次 npm 审计解释为全栈依赖安全审计。脚本复现检验的是实际页面逻辑和可控时序，不能代替 WebView/驱动集成测试。

## 问题清单

P1 表示优先处理的原生稳定性或核心控制正确性问题；P2 表示有明确影响但通常需要特定场景触发的问题。静态证据与已执行的复现分别标注。

### F01 · P1：长路径传入 Win32 时缺少 NUL 终止符

- 位置：`src-tauri/src/audio.rs:663–668`，`get_icon_as_base64`。
- `path_v16` 原本包含 NUL，但复制长度使用 `min(260)`。当路径长度达到 260 个 UTF-16 单元时，固定缓冲区全部被路径占用。
- 当前 windows-rs 绑定直接把该数组指针交给 `PrivateExtractIconsW`，不会补终止符。该函数需要以 NUL 结尾的文件名，因此存在越界读取、提取失败或崩溃风险。
- 验证：构造长路径按原逻辑复制，确认目标数组没有任何 NUL；核对了本地 windows-rs 0.52.0 绑定。没有故意调用未终止字符串触发原生越界读取。
- 建议：超长路径跳过这个固定长度入口，使用可接受完整字符串的回退路径；保留固定缓冲区时至少预留终止符。为边界值 258/259/260 及含非 BMP 字符的路径补测试。

### F02 · P1：混音器合并多个 PID，却只控制一个 PID

- 位置：`src-tauri/src/audio.rs:268–302`、`:310–347`。
- 读取时按可执行文件名称合并，保留音量最高的 PID；设置音量和静音时只匹配这个 PID。
- 场景：同名应用的两个进程都在播放，一个 80%、一个 60%。界面只显示一行。将其调到 20% 后，只修改原来的 80% 进程；下一次读取会改为显示另一个进程的 60%。静音也可能只静音一部分声音。
- 名称来自 `szExeFile`，不同目录下同名程序还可能被误合并。相同音量时保留哪个 PID 受 HashMap 遍历顺序影响，控制对象不稳定。
- 证据：读写两条路径的身份标识不一致；未进行多进程音频实机测试。
- 建议：明确 UI 一行代表一个会话、进程还是应用。若按应用分组，应保存成员并统一控制所有对应会话，使用完整路径或更可靠的应用身份，定义混合静音状态。

### F03 · P2：轮询中的旧结果会覆盖用户新操作

- 位置：`src/routes/+page.svelte:298–347`。
- `loadState` 只在请求开始前检查 `lastInteraction`，响应回来时只检查 `isDragging`。如果用户已完成拖动、点击静音或使用键盘，旧结果仍会覆盖新状态。
- 验证：运行原页面脚本，延迟模拟 IPC；轮询读取 30% 后用户设为 80% 并结束拖动，再返回旧结果，界面变量实际回到 30%。
- 建议：使用交互版本号或请求序号，在应用响应前重新校验；最好按控件隔离。亮度的 `loadMonitors` 已有交互快照检查，可复用设计。

### F04 · P2：切换设备会阻塞唯一音频工作线程，没有超时

- 位置：`src-tauri/src/audio.rs:136–206`、`:433–445`；`src-tauri/src/lib.rs:229–267`。
- 音频读写共用一个工作线程。切换设备在此线程上同步执行 PowerShell `.output()`，等待子进程退出，没有 deadline 或取消机制。
- 如果 PowerShell、Add-Type 或 COM 操作卡住，后续主音量、麦克风、混音器和设备列表请求都无法处理。前端 `loadState` 等待 `Promise.allSettled`，对应轮询锁也一直不释放。
- 证据：队列与阻塞调用链；未人为挂起用户音频服务或切换进程。
- 建议：设备切换使用独立、可终止的进程任务，设置总超时，回收子进程；音频请求增加超时和执行结果。仅给前端 Promise 加超时不能解救被阻塞的工作线程。

### F05 · P2：写操作失败被当作成功，录音设备校验方向错误

- 位置：`src-tauri/src/audio.rs:389–403`、`:420–470`、`:473–489`、`:167–206`；`src-tauri/src/lib.rs:199–225`、`:544–557`；`src-tauri/src/input.rs:22–31`。
- PowerShell 内的 C# 方法使用 `PreserveSig` 却不检查 HRESULT，返回整数只是打印到 stdout，没有设置 PowerShell 退出码。Rust 层即使创建脚本失败、启动失败、退出失败或验证失败，也最终返回 `Ok(())`。
- `verify_default_device` 始终枚举 `eRender`，对录音设备应使用 `eCapture`；录音切换成功也会被错误记录为验证失败。
- 普通音量/静音 setter 只确认消息发送，底层错误被忽略；鼠标 setter 忽略 `SystemParametersInfoA` 的错误后返回成功。UI 的 catch 无法得知这些实际失败。
- 建议：每个写请求携带结果通道，传递真实错误；设备操作明确携带方向，检查角色切换结果、明确退出码，显示失败与重试状态。

### F06 · P2：PID 缓存不会失效，长期运行后可能错误标识应用

- 位置：`src-tauri/src/audio.rs:88–96`、`:547–557`、`:651–657`。
- 缓存按 PID 保存名称和 Base64 图标，命中后不验证进程身份，也不删除退出进程。
- Windows 会复用 PID。新进程拿到旧 PID 后可继续显示旧应用名称/图标；与按名称合并结合时，还可能被分入错误应用行。缓存也随历史 PID 增长。
- 证据：缓存全生命周期只有插入，没有清理或身份核验；没有执行长时间 PID 复用实机测试。
- 建议：以 PID + 进程创建时间验证身份，定期淘汰无会话进程；图标单独按程序路径和文件版本缓存。

### F07 · P2：托盘点击同时处理按下、松开

- 位置：`src-tauri/src/lib.rs:860–920`、`:931–950`。
- `TrayIconEvent::Click` 忽略 `button_state`。本项目锁定的 tray-icon Windows 实现对 `WM_LBUTTONDOWN`、`WM_LBUTTONUP` 都发 Click，右键同理。
- 隐藏状态下按下左键会打开面板；停留超过 500ms 再松开，松开事件又满足关闭条件。关闭后的较慢松开也可能越过 250ms 保护再次打开。右键按下与松开会重复重置菜单尺寸和焦点。
- 证据：核对了依赖实现与应用分支，未进行原生托盘点击复现。
- 建议：统一只响应 `MouseButtonState::Up`，单独定义双击行为；交互时间间隔改用单调时钟，避免系统校时影响。

### F08 · P2：窗口没有完整的屏幕边界约束

- 位置：`src-tauri/src/lib.rs:867–894`、`:955–985`、`:647–674`；`src/routes/+page.svelte:941`、`:1353–1357`。
- 主面板始终以托盘中心水平居中，向上展开，没有 clamp 到托盘所在显示器工作区。在右边缘托盘、较小分辨率或高缩放下，部分面板可超出屏幕。
- 应用列表没有最大高度和滚动，窗口随内容增高；应用多时，上部控件可离开可见区域。全局 `overflow: hidden` 使用户不能通过页面滚动找回它们。
- 菜单边界和 DPI 取自移动前窗口的 `current_monitor` / `scale_factor`；托盘迁移到不同 DPI 显示器时，这些数据可能属于旧屏幕。
- 证据：布局和定位公式；具体混合 DPI 表现待实机验证。
- 建议：从托盘矩形确定目标 monitor 与工作区，按目标 DPI 计算位置；面板设置最大可用高度、内部滚动，并处理任务栏位置和缩放变更。

### F09 · P2：面板收起或控件关闭后仍持续扫描

- 位置：`src/routes/+page.svelte:486–492`；`src-tauri/src/lib.rs:937–945`；`src-tauri/src/display.rs:19`、`:313–328`。
- 前端固定每 2.5 秒请求 5 类状态，不检查控件显示设置，也不接收主面板显示/收起状态。
- 主窗口以移到屏幕外和 alpha=0 的方式收起，并未暂停轮询。实际定时频率可能受 WebView2 节流影响，但应用自身没有控制策略。
- 验证：加载原页面脚本，令所有控制选项为 false，触发轮询后仍产生全部 5 个 getter 请求。亮度缓存只把硬件读取限制到约 5 秒量级。
- 建议：后端发送可见性事件，面板打开时立即刷新，收起时暂停或显著降频；按启用控件查询。音频设备/会话与显示器拓扑优先使用系统通知，保留低频校准。

### F10 · P2：不同应用共享一个防抖定时器

- 位置：`src/routes/+page.svelte:114–120`、`:196–205`。
- `updateAppVol` 对所有 PID 使用同一个 timeout，后一个应用的修改会取消前一个应用尚未发出的最终值。
- 验证：直接调用原函数 `updateAppVol(111, 20)`、`updateAppVol(222, 80)`，50ms 后只有 PID 222 发出 IPC。鼠标常规逐行调节不一定容易触发，但快速键盘/辅助输入或多点输入可以触及此边界。
- 建议：按应用身份或 PID 分组防抖，销毁时清理定时器；也可采用亮度模块的逐目标 pending/running 合并队列。

### F11 · P2：静音按钮和子菜单缺少键盘操作入口

- 位置：`src/routes/+page.svelte:535–578`、`:672`、`:720`、`:860`。
- 三种静音入口使用可点击 div，不能通过 Tab 聚焦和 Enter/Space 激活。这正是 6 个 svelte-check 警告的来源。
- 四个父菜单仅绑定 `mouseenter`，即使 Tab 聚焦到 button，点击或按 Enter 也不会展开。
- 建议：静音入口使用 button，设置名称与 `aria-pressed`；父菜单补充 click/focus/键盘展开、Esc 关闭和焦点管理。除亮度外的 range 也应提供可访问名称。

### F12 · P2：已提交的构建产物与业务源码不一致

- 位置：`.gitignore`、`.svelte-kit/`、`build/`、`src-tauri/tauri.conf.json`。
- 仓库跟踪了 82 个生成文件。基线 `build/_app/immutable/nodes/2.*.js` 仍调用 `get_brightness` / `set_brightness`，没有当前的 `get_monitor_brightness` / `set_monitor_brightness` 或菜单状态命令。
- 标准 `tauri build` 有 `beforeBuildCommand`，会重建前端，因此不能据此断言正式发布必然错误。但直接运行旧 build 或绕过 Tauri CLI 的生产构建可能使用与 Rust 不匹配的前端；普通构建也会制造大量无关 Git 差异。
- 验证：读取 HEAD 中的已提交 bundle 并检索命令名；本次构建实际更新/移除了 43 个跟踪文件，并产生新的 hash 文件。
- 建议：从版本控制移除 `.svelte-kit/` 和 `build/`，加入 ignore，通过 CI artifact 保存发布产物，并保证所有受支持构建入口先重建前端。

## 依赖与检查流程

当前主要版本：Svelte `5.47.1`、SvelteKit `2.50.0`、Vite `6.4.1`、adapter-static `3.0.10`；Rust 锁文件包含 Tauri `2.9.5`、tauri-runtime-wry `2.9.3`、image `0.25.9`。

`npm audit` 报告的包：

| 严重度 | 包 |
| --- | --- |
| high | `@sveltejs/kit`、`devalue`、`nanoid`、`picomatch`、`postcss`、`rollup`、`source-map-js`、`vite` |
| moderate | `@sveltejs/adapter-static`、`svelte` |
| low | `cookie` |

应优先评估 Vite 开发服务器与 Windows 路径处理相关修复。审计给出的 Vite 修复版本为 `6.4.6`。参考公告：[Vite 开发服务器 WebSocket 任意文件读取](https://github.com/advisories/GHSA-p9ff-h696-f583)、[Windows alternate paths 文件访问限制绕过](https://github.com/advisories/GHSA-fx2h-pf6j-xcff)。这些问题影响开发环境或相应功能，不能直接等同于已打包客户端可被远程利用。

项目 `ssr = false` 且使用静态适配器，没有远程表单或 Node 服务端；不少 SvelteKit/SSR 公告的触发路径在当前产品中不存在。依赖升级仍有价值，但应逐项评估可达性、更新锁文件并验证，不建议直接 `npm audit fix --force`。

Clippy 的 5 项分别是重复 cfg 属性、无必要借用、可合并 if、HashMap contains+insert、Default 后字段赋值。它们适合维护性清理，优先级低于上述功能问题。

建议新增 Windows PR CI：`npm ci`、Svelte check、前端 build、Cargo locked tests、clippy、fmt。当前测试只覆盖两个显示器字符串/编号纯逻辑分支，未覆盖音频分组、请求时序、窗口定位或错误传播；这些才是优先补充的回归测试对象。

## 后续优化与待验证事项

1. **拆分职责**：将前端主面板、托盘菜单、音频状态和亮度状态分开；Rust 拆出窗口定位、设置存储、托盘控制。合并两套菜单里的设备/样式操作，清理未使用的 AppRow、Slider、Toggle 和 opener 依赖。
2. **检查锁与主线程调用的交叉依赖**：`resize_window` 在持有 `height_cache` Mutex 时调用窗口 getter；当前 Tauri 实现会等待主线程返回，而托盘回调也会读取此锁。可见性状态切换与事件交错是否能形成死锁尚未动态证明，但应缩短锁作用域，先复制数值再调用窗口 API。
3. **亮度 I/O 时延**：每次写入均重新枚举全部显示器并先尝试 WMI，读写又共用一个锁。慢屏幕/WMI 可拖延其他屏幕操作。可缓存后端能力和范围、按目标合并写入，在拓扑变化时失效；避免缓存裸句柄却漏掉热插拔生命周期。
4. **图标提取**：`GetDIBits` 前把源位图选入 DC，不符合其位图不应被选入 DC 的使用约束；单色图标的 AND/XOR mask 和无 alpha 图标也未单独处理。建议以 `DrawIconEx` 绘制到受控 DIB、统一 alpha，再封装 GDI 资源。图标实机显示问题需另行验证。
5. **安全配置与进程隔离**：当前 CSP 为 null，没有发现可直接利用的 HTML 注入路径；可配置匹配本地资源和 data 图标的 CSP。设备切换使用固定临时脚本名，建议独占临时文件并在结束后清理，避免多实例互相覆盖。程序可补单实例保护。
6. **错误与诊断**：把控制台 println/console.error 统一成结构化日志；没有设备、读取失败、正在扫描应是三种 UI 状态。当前混音器空列表始终显示 `Scanning sessions...`。
7. **主题与窗口一致性**：`reapply_effects` 固定设置窗口为 360×400，未同步内容高度；在可见面板上重应用效果时可能造成尺寸不一致。启动用 `SystemUsesLightTheme`、更新用窗口 `ThemeChanged`，对“系统深色、应用浅色”的组合应专项验证。

## 建议实施顺序

1. 修复 F01、F02、F03，补长路径边界、音频分组与旧响应丢弃的回归测试。
2. 修复 F04、F05、F06，让设备操作有超时、可追踪结果和可靠身份。
3. 修复托盘事件、工作区定位、逐目标防抖及键盘操作，再验证 100%/150%/200% 混合 DPI、多应用、多显示器和热插拔。
4. 控制后台轮询，清理生成文件与重复实现，升级依赖并接入 PR CI。

本次检查产生的 `.svelte-kit/`、`build/` 变更已恢复，新增内容只有本报告。
